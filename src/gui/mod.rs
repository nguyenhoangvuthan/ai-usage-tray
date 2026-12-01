mod icons;
mod preferences;
mod tray;
use crate::{
    alarms::ResetAlarms,
    config::Config,
    model::{Details, PROVIDERS, Scan, compact, local_time, now, reset_text},
    paths::{Paths, private_dir},
    providers::Collector,
};
use anyhow::{Context, Result, ensure};
use gtk::{Orientation, gio, glib, prelude::*};
use ksni::blocking::TrayMethods;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
#[derive(Clone, Copy, Debug)]
pub(super) enum Action {
    Show,
    Refresh,
    Settings,
    TestAlarm,
    Quit,
}
struct Instance {
    _lock: File,
    listener: UnixListener,
    socket: PathBuf,
    inode: u64,
}
impl Instance {
    fn acquire(paths: &Paths, settings: bool) -> Result<Option<Self>> {
        private_dir(&paths.state)?;
        let socket = paths.state.join("window.sock");
        // Honor an already-running Python/Qt version during migration.
        if let Ok(old) = fs::read_to_string(paths.state.join("app.lock"))
            && let Some(pid) = old.lines().next().and_then(|s| s.parse::<u32>().ok())
            && PathBuf::from(format!("/proc/{pid}")).exists()
        {
            if let Ok(mut stream) = UnixStream::connect(&socket) {
                let _ = stream.write_all(b"show\n");
            }
            eprintln!("Bản Python đang chạy. Thoát từ menu khay trước khi chạy bản Rust.");
            return Ok(None);
        }
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(paths.state.join("rust-app.lock"))?;
        if let Err(e) = lock.try_lock() {
            if matches!(e, std::fs::TryLockError::WouldBlock) {
                // The first process may still be between acquiring the lock and bind().
                for _ in 0..20 {
                    if let Ok(mut stream) = UnixStream::connect(&socket) {
                        stream.write_all(if settings { b"settings\n" } else { b"show\n" })?;
                        return Ok(None);
                    }
                    thread::sleep(Duration::from_millis(50));
                }
                anyhow::bail!("Ứng dụng đang chạy nhưng chưa mở được cửa sổ hiện tại");
            }
            anyhow::bail!("Không khóa được instance: {e}");
        }
        match fs::remove_file(&socket) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
        let listener = UnixListener::bind(&socket)?;
        listener.set_nonblocking(true)?;
        let inode = fs::metadata(&socket)?.ino();
        Ok(Some(Self {
            _lock: lock,
            listener,
            socket,
            inode,
        }))
    }
}
impl Drop for Instance {
    fn drop(&mut self) {
        if fs::metadata(&self.socket).is_ok_and(|m| m.ino() == self.inode) {
            let _ = fs::remove_file(&self.socket);
        }
    }
}
fn name(provider: &str) -> &'static str {
    match provider {
        "claude" => "Claude",
        "codex" => "Codex",
        _ => "Gemini (Google AI Pro)",
    }
}
const WINDOW_WIDTH: i32 = 1060;
const COMPACT_HEIGHT: i32 = 484;
const ERROR_HEIGHT: i32 = 580;

fn line_label(value: &str, class: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(value));
    l.set_xalign(0.);
    l.set_wrap(false);
    l.set_ellipsize(gtk::pango::EllipsizeMode::End);
    // Cửa sổ khóa cỡ lấy chiều rộng tự nhiên: không cho câu dài nới rộng nó.
    l.set_max_width_chars(1);
    if !class.is_empty() {
        l.add_css_class(class);
    }
    l
}
fn wrap_label(value: &str, class: &str, lines: i32) -> gtk::Label {
    let l = gtk::Label::new(Some(value));
    l.set_xalign(0.);
    l.set_wrap(true);
    l.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    l.set_lines(lines);
    l.set_ellipsize(gtk::pango::EllipsizeMode::End);
    l.set_max_width_chars(1);
    if !class.is_empty() {
        l.add_css_class(class);
    }
    l
}
const MUTED: &str = "#8d96a5";
const WARN: &str = "#f0b35a";
const CRIT: &str = "#f2726b";
/// Ngưỡng tô màu phần trăm đã dùng.
const WARN_AT: f64 = 75.;
const CRIT_AT: f64 = 90.;
fn set_level(widget: &impl IsA<gtk::Widget>, used: Option<f64>) {
    widget.remove_css_class("warn");
    widget.remove_css_class("crit");
    match used {
        Some(p) if p >= CRIT_AT => widget.add_css_class("crit"),
        Some(p) if p >= WARN_AT => widget.add_css_class("warn"),
        _ => (),
    }
}
fn toggle_class(widget: &impl IsA<gtk::Widget>, class: &str, on: bool) {
    if on {
        widget.add_css_class(class);
    } else {
        widget.remove_css_class(class);
    }
}
/// Chữ phụ nhỏ, màu nhạt, nằm cùng dòng (cùng baseline) với số lớn.
fn small(text: &str) -> String {
    format!(
        "<span size=\"10240\" weight=\"normal\" foreground=\"{MUTED}\">{}</span>",
        glib::markup_escape_text(text)
    )
}
/// (đếm ngược, thời điểm cụ thể) của lần reset tiếp theo.
fn reset_parts(reset: Option<f64>, time: f64) -> (String, String) {
    use chrono::Datelike;
    let Some(reset) = reset else {
        return ("Chưa rõ giờ reset".into(), String::new());
    };
    if reset <= time {
        return ("Đã tới giờ reset".into(), "đang chờ số liệu mới".into());
    }
    let s = (reset - time) as u64;
    let countdown = if s >= 86400 {
        format!("Reset sau {} ngày {} giờ", s / 86400, s % 86400 / 3600)
    } else if s >= 3600 {
        format!("Reset sau {} giờ {} phút", s / 3600, s % 3600 / 60)
    } else {
        format!("Reset sau {} phút", (s / 60).max(1))
    };
    let at = match (local_time(reset), local_time(time)) {
        (Some(r), Some(n)) => {
            let clock = r.format("%H:%M");
            match (r.date_naive() - n.date_naive()).num_days() {
                0 => format!("{clock} hôm nay"),
                1 => format!("{clock} ngày mai"),
                _ => {
                    const DAYS: [&str; 7] = ["T2", "T3", "T4", "T5", "T6", "T7", "CN"];
                    let day = DAYS[r.weekday().num_days_from_monday() as usize];
                    format!("{clock}, {day} {}", r.format("%d/%m"))
                }
            }
        }
        _ => String::new(),
    };
    (countdown, at)
}
fn ago(seconds: u64) -> String {
    match seconds {
        0..10 => "vừa xong".into(),
        10..60 => format!("{seconds} giây trước"),
        60..3600 => format!("{} phút trước", seconds / 60),
        3600..86400 => format!("{} giờ trước", seconds / 3600),
        _ => format!("{} ngày trước", seconds / 86400),
    }
}
struct WindowRow {
    heading: gtk::Label,
    percent: gtk::Label,
    bar: gtk::ProgressBar,
    countdown: gtk::Label,
    at: gtk::Label,
}
struct Card {
    primary: WindowRow,
    secondary: WindowRow,
    tokens: gtk::Label,
    tokens_detail: gtk::Label,
    age: gtk::Label,
    error: gtk::Label,
}
impl Card {
    fn new(provider: &str) -> (gtk::Box, Self) {
        let col = gtk::Box::new(Orientation::Vertical, 0);
        col.add_css_class("col");
        col.add_css_class(provider);
        col.set_hexpand(true);
        col.append(&line_label(name(provider), "provider"));
        let tokens = line_label("—", "tokens");
        tokens.set_use_markup(true);
        let tokens_detail = line_label("Đang đọc log…", "muted");
        col.append(&tokens);
        col.append(&tokens_detail);
        let row = |title: &str| {
            // Đọc từ trên xuống: cửa sổ → đã dùng bao nhiêu → thanh → khi nào reset.
            let heading = line_label(title, "muted");
            let percent = line_label("—", "percent");
            percent.set_use_markup(true);
            let bar = gtk::ProgressBar::new();
            let countdown = line_label("Đang chờ quota", "countdown");
            countdown.set_hexpand(true);
            let at = gtk::Label::new(Some(""));
            at.add_css_class("muted");
            at.set_wrap(false);
            at.set_xalign(1.);
            at.set_valign(gtk::Align::Center);
            let reset = gtk::Box::new(Orientation::Horizontal, 12);
            reset.append(&countdown);
            reset.append(&at);
            let block = gtk::Box::new(Orientation::Vertical, 0);
            block.add_css_class("window");
            block.append(&heading);
            block.append(&percent);
            block.append(&bar);
            block.append(&reset);
            col.append(&block);
            WindowRow {
                heading,
                percent,
                bar,
                countdown,
                at,
            }
        };
        let primary = row("5 giờ");
        let secondary = row("7 ngày");
        let age = line_label("Đang lấy quota…", "muted");
        age.add_css_class("age");
        col.append(&age);
        let error = wrap_label("", "error", 3);
        error.set_visible(false);
        col.append(&error);
        (
            col,
            Self {
                primary,
                secondary,
                tokens,
                tokens_detail,
                age,
                error,
            },
        )
    }
    fn update(&self, provider: &str, d: &Details, time: f64) -> String {
        let l = d.limits.as_ref();
        let mut tooltip = vec![name(provider).into()];
        for (row, window, minutes, default) in [
            (
                &self.primary,
                l.and_then(|l| l.primary.as_ref()),
                l.and_then(|l| l.primary_minutes),
                "5 giờ",
            ),
            (
                &self.secondary,
                l.and_then(|l| l.secondary.as_ref()),
                l.and_then(|l| l.secondary_minutes),
                "7 ngày",
            ),
        ] {
            let title = minutes
                .filter(|m| *m > 0.)
                .map(|m| {
                    if m == 10080. {
                        "7 ngày".into()
                    } else {
                        format!("{} giờ", m / 60.)
                    }
                })
                .unwrap_or(default.into());
            row.heading.set_text(&title);
            let used = window.map(|w| w.used_percent);
            set_level(&row.percent, used);
            set_level(&row.bar, used);
            if let Some(w) = window {
                row.percent
                    .set_markup(&format!("{}%{}", w.used_percent, small(" đã dùng")));
                row.bar.set_fraction((w.used_percent / 100.).clamp(0., 1.));
                let (countdown, at) = reset_parts(w.resets_at, time);
                row.countdown.set_text(&countdown);
                row.at.set_text(&at);
                toggle_class(
                    &row.countdown,
                    "past",
                    w.resets_at.is_none_or(|r| r <= time),
                );
                tooltip.push(format!(
                    "{title}: {}% đã dùng\n{}",
                    w.used_percent,
                    reset_text(w.resets_at, time)
                ));
            } else {
                row.percent.set_markup("—");
                row.bar.set_fraction(0.);
                row.countdown.set_text("Đang chờ quota");
                row.at.set_text("");
                toggle_class(&row.countdown, "past", true);
                tooltip.push(format!("{title}: chưa có dữ liệu"));
            }
        }
        let t = &d.tokens_today;
        let what = if provider == "gemini" {
            " token hôm nay (agy + Gemini CLI)"
        } else {
            " token hôm nay"
        };
        self.tokens.set_markup(&format!(
            "{}{}",
            compact(t.input.saturating_add(t.output)),
            small(what)
        ));
        let detail = if provider == "claude" {
            format!(
                "Input mới {}, cache đọc {}, output {}",
                compact(t.input.saturating_sub(t.cache)),
                compact(t.cache),
                compact(t.output)
            )
        } else {
            format!(
                "Input {}, output {}, cache {}",
                compact(t.input),
                compact(t.output),
                compact(t.cache)
            )
        };
        self.tokens_detail.set_text(&detail);
        if let Some(l) = l {
            let age = (time - l.observed_at).max(0.) as u64;
            let stamp = local_time(l.observed_at)
                .map(|d| d.format("%H:%M:%S %d/%m").to_string())
                .unwrap_or_default();
            let stale = age > 120;
            self.age.set_text(&if stale {
                format!("Số liệu cũ, cập nhật {}", ago(age))
            } else {
                format!("Cập nhật {}", ago(age))
            });
            toggle_class(&self.age, "stale", stale);
            self.age
                .set_tooltip_text(Some(&format!("Nguồn: {}\nNhận lúc {stamp}", l.source)));
            tooltip.push(format!("{}\nSnapshot: {stamp}", l.source));
        } else {
            self.age.set_text("Chưa nhận được quota");
            toggle_class(&self.age, "stale", false);
        }
        self.error.set_text(d.quota_error.as_deref().unwrap_or(""));
        self.error.set_tooltip_text(d.quota_error.as_deref());
        self.error.set_visible(d.quota_error.is_some());
        if let Some(error) = &d.quota_error {
            tooltip.push(error.clone());
        }
        tooltip.join("\n")
    }
}
fn css(provider: &gtk::CssProvider, config: &Config) {
    let mut s = format!(
        "window {{ background: #16191f; color: #e9ecf1; font-family: \"Adwaita Sans\", \"Noto Sans\", sans-serif; }}
        .root {{ padding: 16px; }}
        .panel {{ background: #1e222a; border-radius: 12px; }}
        .col {{ padding: 18px 24px 20px; border-top: 3px solid transparent; }}
        .col.divided {{ border-left: 1px solid #2c323d; }}
        .window progressbar {{ margin: 6px 0 8px; }}
        .provider {{ font-size: 15px; font-weight: 600; }}
        .muted {{ color: {MUTED}; font-size: 12px; }}
        .tokens {{ margin-top: 14px; font-size: 24px; font-weight: 600; font-feature-settings: \"tnum\"; }}
        .window {{ margin-top: 22px; }}
        .percent {{ font-size: 38px; font-weight: 300; font-feature-settings: \"tnum\"; }}
        .percent.warn {{ color: {WARN}; }}
        .percent.crit {{ color: {CRIT}; }}
        .countdown {{ font-size: 14px; font-weight: 600; }}
        .countdown.past {{ color: {MUTED}; font-weight: 400; }}
        .age {{ margin-top: 22px; }}
        .age.stale {{ color: {WARN}; }}
        .error {{ margin-top: 6px; color: {CRIT}; font-size: 12px; }}
        progressbar trough {{ min-height: 6px; background: #2a2f39; border: none; border-radius: 3px; }}
        progressbar progress {{ margin: 0; min-width: 0; min-height: 6px; border: none; border-radius: 3px; }}
        .footer {{ margin-top: 12px; }}
        .footer button {{ padding: 6px 14px; }}
        "
    );
    for p in PROVIDERS {
        let c = config.colors.get(p);
        s.push_str(&format!(
            ".col.{p} {{ border-top-color: {c}; }} .col.{p} .provider {{ color: {c}; }} .col.{p} progressbar progress {{ background: {c}; }}\n"
        ));
    }
    // Sau màu provider để cùng độ ưu tiên mà vẫn thắng.
    s.push_str(&format!(
        ".col progressbar.warn progress {{ background: {WARN}; }} .col progressbar.crit progress {{ background: {CRIT}; }}"
    ));
    provider.load_from_data(&s);
}
struct Ui {
    config: Config,
    paths: Paths,
    window: gtk::ApplicationWindow,
    root: gtk::Box,
    app: gtk::Application,
    cards: BTreeMap<String, Card>,
    trays: Vec<ksni::blocking::Handle<tray::Tray>>,
    css: gtk::CssProvider,
    status: gtk::Label,
    scan: Option<Scan>,
    alarms: ResetAlarms,
    config_error: Option<String>,
    tray_error: Option<String>,
    alarm_error: Option<String>,
    expanded: Option<bool>,
    preferences: Option<glib::WeakRef<gtk::Window>>,
}
impl Ui {
    fn sync_window_size(&mut self, expanded: bool) {
        if self.expanded == Some(expanded) {
            return;
        }
        self.expanded = Some(expanded);
        let height = if expanded {
            ERROR_HEIGHT
        } else {
            COMPACT_HEIGHT
        };
        self.root.set_size_request(WINDOW_WIDTH, height);
        self.window.set_default_size(-1, -1);
    }
    fn render(&mut self, tray_update: bool) {
        let Some(scan) = self.scan.as_ref() else {
            return;
        };
        let time = now();
        for (p, d) in &scan.providers {
            let tooltip = self.cards[p].update(p, d, time);
            if tray_update
                && let Some(index) = PROVIDERS.iter().position(|v| v == p)
                && let Some(handle) = self.trays.get(index)
            {
                let icons =
                    icons::pixmap(p, &self.config, self.config.tray_value(d.limits.as_ref()));
                let mode = if self.config.percentage_mode == crate::config::PercentageMode::Used {
                    "đã dùng"
                } else {
                    "còn lại"
                };
                let period = if self.config.period == crate::config::Period::Primary {
                    "ngắn hạn"
                } else {
                    "dài hạn"
                };
                let tooltip = format!("{tooltip}\nBiểu tượng: % {mode} · {period}");
                handle.update(move |t| {
                    t.icons = icons;
                    t.tooltip = tooltip;
                });
            }
        }
        let stamp = local_time(scan.scanned_at)
            .map(|d| d.format("%H:%M:%S").to_string())
            .unwrap_or_default();
        let mut errors = scan.errors.clone();
        errors.extend(self.config_error.iter().cloned());
        errors.extend(self.tray_error.iter().cloned());
        errors.extend(self.alarm_error.iter().cloned());
        let has_card_error = scan.providers.values().any(|d| d.quota_error.is_some());
        let status_text = format!(
            "Cập nhật lúc {stamp}{}",
            if errors.is_empty() {
                String::new()
            } else {
                format!("\n{}", errors.join("; "))
            }
        );
        self.status.set_text(&status_text);
        self.status
            .set_tooltip_text((!errors.is_empty()).then_some(status_text.as_str()));
        self.sync_window_size(has_card_error || !errors.is_empty());
    }
    fn check_alarms(&mut self) {
        if let Some(scan) = &self.scan {
            match self.alarms.evaluate(
                &scan.providers,
                now(),
                self.config.alarm_enabled,
                self.config.alarm_on_schedule,
            ) {
                Ok(events) => {
                    self.alarm_error = None;
                    for e in events {
                        self.notify(&e.provider, e.kind);
                    }
                }
                Err(_) => {
                    self.alarm_error = Some(
                        "Không lưu được trạng thái alarm; kiểm tra quyền thư mục state.".into(),
                    )
                }
            }
        }
    }
    fn notify(&self, provider: &str, kind: &str) {
        let title = format!(
            "{} · {}",
            name(provider),
            if kind == "confirmed" {
                "Hạn mức 5 giờ đã reset"
            } else if kind == "test" {
                "Thử thông báo reset"
            } else {
                "Đến giờ reset dự kiến"
            }
        );
        let n = gio::Notification::new(&title);
        n.set_body(Some(if kind == "confirmed" {
            "Snapshot mới xác nhận quota đã về 0%. Token hôm nay vẫn được giữ nguyên."
        } else if kind == "test" {
            "Thông báo thử của AI Usage Tray."
        } else {
            "Đã đến giờ dự kiến; chưa có dữ liệu mới xác nhận quota về 0%."
        }));
        self.app
            .send_notification(Some(&format!("reset-{provider}-{kind}")), &n);
        if self.config.alarm_sound {
            thread::spawn(|| {
                let played = std::process::Command::new("canberra-gtk-play")
                    .args(["-i", "complete"])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success());
                if !played {
                    for path in [
                        "/usr/share/sounds/freedesktop/stereo/complete.oga",
                        "/usr/share/sounds/freedesktop/stereo/bell.oga",
                        "/usr/share/sounds/Ocean/stereo/message-new-instant.oga",
                    ] {
                        if Path::new(path).is_file() {
                            let _ = std::process::Command::new("paplay")
                                .arg(path)
                                .stdout(std::process::Stdio::null())
                                .stderr(std::process::Stdio::null())
                                .status();
                            break;
                        }
                    }
                }
            });
        }
    }
}
fn open_preferences(ui: &Rc<RefCell<Ui>>) {
    if let Some(dialog) = ui
        .borrow()
        .preferences
        .as_ref()
        .and_then(glib::WeakRef::upgrade)
    {
        dialog.present();
        return;
    }
    let (window, config, path) = {
        let u = ui.borrow();
        (u.window.clone(), u.config.clone(), u.paths.config_file())
    };
    let state = ui.clone();
    let dialog = preferences::open(&window, config, path, move |config| {
        let mut u = state.borrow_mut();
        u.config = config;
        u.config_error = None;
        css(&u.css, &u.config);
        u.render(true);
    });
    ui.borrow_mut().preferences = Some(dialog.downgrade());
}
fn screenshot(window: &gtk::Window, path: &Path) -> Result<()> {
    let paintable = gtk::WidgetPaintable::new(Some(window));
    let snapshot = gtk::Snapshot::new();
    paintable.snapshot(&snapshot, window.width() as f64, window.height() as f64);
    let node = snapshot.to_node().context("Chưa có nội dung để chụp")?;
    let renderer = window.renderer().context("Chưa có renderer")?;
    let texture = renderer.render_texture(&node, None);
    texture.save_to_png(path)?;
    Ok(())
}
pub fn run(
    paths: Paths,
    show: bool,
    settings: bool,
    offline: bool,
    screenshot_path: Option<PathBuf>,
    quit_after: Option<f64>,
) -> Result<()> {
    if let Some(n) = quit_after {
        ensure!(
            n.is_finite() && n > 0. && n <= 86400.,
            "--quit-after phải trong khoảng (0, 86400]"
        );
    }
    let Some(instance) = Instance::acquire(&paths, settings)? else {
        return Ok(());
    };
    let instance = Rc::new(instance);
    gtk::init().context("Không mở được desktop. Dùng --once trên máy headless")?;
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_theme_name(Some("Adwaita"));
        // GTK 4.20+ warns on the old property; query it dynamically to keep GTK 4.0 compatibility.
        if let Some(property) = settings.find_property("gtk-interface-color-scheme")
            && let Some(class) = glib::EnumClass::with_type(property.value_type())
            && let Some(dark) = class.to_value_by_nick("dark")
        {
            settings.set_property_from_value("gtk-interface-color-scheme", &dark);
        } else {
            settings.set_gtk_application_prefer_dark_theme(true);
        }
    }
    let app = gtk::Application::builder()
        .application_id("io.github.ai_usage_tray")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>)?;
    let _hold = app.hold();
    let (actions_tx, actions_rx) = mpsc::channel();
    let (refresh_tx, refresh_rx) = mpsc::sync_channel::<()>(1);
    let (result_tx, result_rx) = mpsc::channel::<std::result::Result<Scan, String>>();
    let stop = Arc::new(AtomicBool::new(false));
    let busy = Arc::new(AtomicBool::new(true));
    signal_hook::flag::register(signal_hook::consts::SIGTERM, stop.clone())?;
    signal_hook::flag::register(signal_hook::consts::SIGINT, stop.clone())?;
    let worker = {
        let paths = paths.clone();
        let stop = stop.clone();
        let busy = busy.clone();
        thread::spawn(move || {
            let mut collector = match Collector::new(paths, !offline) {
                Ok(c) => c,
                Err(_) => {
                    let _ = result_tx.send(Err("Không khởi tạo được bộ thu thập quota.".into()));
                    busy.store(false, Ordering::Release);
                    return;
                }
            };
            while !stop.load(Ordering::Acquire) {
                busy.store(true, Ordering::Release);
                let start = Instant::now();
                let scan = collector.scan();
                busy.store(false, Ordering::Release);
                if result_tx.send(Ok(scan)).is_err() {
                    break;
                }
                let wait = Duration::from_secs(5)
                    .saturating_sub(start.elapsed())
                    .max(Duration::from_millis(100));
                if matches!(
                    refresh_rx.recv_timeout(wait),
                    Err(mpsc::RecvTimeoutError::Disconnected)
                ) {
                    break;
                }
            }
        })
    };
    let (config, mut config_error) = Config::load(&paths.config_file());
    if !paths.config_file().exists() && config.save(&paths.config_file()).is_err() {
        config_error = Some("Không lưu được cấu hình mặc định.".into());
    }
    let window = gtk::ApplicationWindow::builder()
        .application(&app)
        .title("AI Usage Tray")
        .resizable(false)
        .build();
    window.connect_close_request(|w| {
        w.set_visible(false);
        glib::Propagation::Stop
    });
    let root = gtk::Box::new(Orientation::Vertical, 0);
    root.add_css_class("root");
    // Một panel chia ba cột bằng đường kẻ dọc, thay cho ba card rời.
    let panel = gtk::Box::new(Orientation::Horizontal, 0);
    panel.add_css_class("panel");
    panel.set_homogeneous(true);
    panel.set_vexpand(true);
    panel.set_overflow(gtk::Overflow::Hidden);
    let mut cards = BTreeMap::new();
    for (i, provider) in PROVIDERS.into_iter().enumerate() {
        let (widget, card) = Card::new(provider);
        if i > 0 {
            widget.add_css_class("divided");
        }
        panel.append(&widget);
        cards.insert(provider.into(), card);
    }
    root.append(&panel);
    let footer = gtk::Box::new(Orientation::Horizontal, 8);
    footer.add_css_class("footer");
    footer.set_valign(gtk::Align::End);
    let status = wrap_label("Đang đọc log và quota…", "muted", 4);
    status.set_hexpand(true);
    status.set_valign(gtk::Align::Center);
    footer.append(&status);
    for (text, action) in [
        ("Làm mới", Action::Refresh),
        ("Cấu hình", Action::Settings),
        // "Thoát" chỉ có trong menu khay: đặt cạnh "Ẩn" thì quá dễ bấm nhầm.
        ("Ẩn", Action::Show),
    ] {
        let button = gtk::Button::with_label(text);
        button.set_valign(gtk::Align::Center);
        if text == "Ẩn" {
            let window = window.clone();
            button.connect_clicked(move |_| window.set_visible(false));
        } else {
            let tx = actions_tx.clone();
            button.connect_clicked(move |_| {
                if matches!(action, Action::Quit) {
                    eprintln!("Thoát: bấm nút Thoát trong cửa sổ");
                }
                let _ = tx.send(action);
            });
        }
        footer.append(&button);
    }
    root.append(&footer);
    window.set_child(Some(&root));
    let provider = gtk::CssProvider::new();
    css(&provider, &config);
    gtk::style_context_add_provider_for_display(
        &gtk::gdk::Display::default().unwrap(),
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    let mut trays = Vec::new();
    let mut tray_error = None;
    for p in PROVIDERS {
        let tray = tray::Tray {
            provider: p.into(),
            title: name(p).into(),
            tooltip: "Đang đọc quota…".into(),
            icons: icons::pixmap(p, &config, None),
            sender: actions_tx.clone(),
        };
        match tray.spawn() {
            Ok(h) => trays.push(h),
            Err(_) => {
                tray_error =
                    Some("Chưa có system tray/StatusNotifier. Bảng chi tiết vẫn hoạt động.".into());
                break;
            }
        }
    }
    let ui = Rc::new(RefCell::new(Ui {
        config,
        paths: paths.clone(),
        window: window.clone(),
        root,
        app: app.clone(),
        cards,
        trays,
        css: provider,
        status,
        scan: None,
        alarms: ResetAlarms::new(paths.state.join("reset-alarms.json")),
        config_error,
        tray_error,
        alarm_error: None,
        expanded: None,
        preferences: None,
    }));
    {
        let mut u = ui.borrow_mut();
        let expanded = u.config_error.is_some() || u.tray_error.is_some();
        u.sync_window_size(expanded);
    }
    if show || screenshot_path.is_some() || ui.borrow().tray_error.is_some() {
        window.present();
    }
    if settings {
        open_preferences(&ui);
    }
    let started = Instant::now();
    let mut last_tick = Instant::now();
    let mut screenshot_path = screenshot_path;
    let mut connections: Vec<(UnixStream, Instant)> = Vec::new();
    let tick = {
        let instance = instance.clone();
        let app = app.clone();
        let ui = ui.clone();
        let stop = stop.clone();
        let busy = busy.clone();
        glib::timeout_add_local(Duration::from_millis(100), move || {
            if stop.load(Ordering::Acquire)
                || quit_after.is_some_and(|n| started.elapsed().as_secs_f64() >= n)
            {
                if stop.load(Ordering::Acquire) {
                    eprintln!("Thoát: nhận SIGTERM/SIGINT");
                }
                app.quit();
                return glib::ControlFlow::Continue;
            }
            for stream in instance.listener.incoming() {
                match stream {
                    Ok(s) => {
                        let _ = s.set_nonblocking(true);
                        connections.push((s, Instant::now()));
                    }
                    Err(_) => break,
                }
            }
            connections.retain_mut(|(stream, at)| {
                let mut bytes = [0u8; 64];
                match stream.read(&mut bytes) {
                    Ok(n) if n > 0 => {
                        let action = if bytes[..n].starts_with(b"settings") {
                            Action::Settings
                        } else {
                            Action::Show
                        };
                        let _ = actions_tx.send(action);
                        false
                    }
                    Ok(_) => false,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        at.elapsed() < Duration::from_secs(1)
                    }
                    Err(_) => false,
                }
            });
            while let Ok(action) = actions_rx.try_recv() {
                match action {
                    Action::Show => ui.borrow().window.present(),
                    Action::Settings => open_preferences(&ui),
                    Action::Refresh => {
                        if !busy.swap(true, Ordering::AcqRel) {
                            let _ = refresh_tx.try_send(());
                        }
                    }
                    Action::TestAlarm => ui.borrow().notify("claude", "test"),
                    Action::Quit => app.quit(),
                }
            }
            while let Ok(result) = result_rx.try_recv() {
                match result {
                    Ok(scan) => {
                        let mut ui = ui.borrow_mut();
                        ui.scan = Some(scan);
                        ui.check_alarms();
                        ui.render(true);
                    }
                    Err(e) => {
                        let mut ui = ui.borrow_mut();
                        ui.status.set_text(&e);
                        ui.status.set_tooltip_text(Some(&e));
                        ui.sync_window_size(true);
                    }
                }
            }
            if last_tick.elapsed() >= Duration::from_secs(1) {
                let mut ui = ui.borrow_mut();
                ui.check_alarms();
                ui.render(false);
                last_tick = Instant::now();
            }
            if started.elapsed() >= Duration::from_millis(3500)
                && let Some(path) = screenshot_path.take()
            {
                let u = ui.borrow();
                let target = u
                    .preferences
                    .as_ref()
                    .and_then(glib::WeakRef::upgrade)
                    .unwrap_or_else(|| u.window.clone().upcast());
                if let Err(e) = screenshot(&target, &path) {
                    eprintln!("Không chụp được giao diện: {e}");
                }
            }
            glib::ControlFlow::Continue
        })
    };
    app.connect_activate(|_| {});
    let code = app.run_with_args::<&str>(&[]);
    stop.store(true, Ordering::Release);
    tick.remove(); // Drops the refresh sender and wakes the worker; keep the instance lock until cleanup.
    let _ = worker.join();
    for tray in &ui.borrow().trays {
        tray.shutdown().wait();
    }
    ensure!(code == glib::ExitCode::SUCCESS, "Ứng dụng kết thúc với lỗi");
    Ok(())
}
