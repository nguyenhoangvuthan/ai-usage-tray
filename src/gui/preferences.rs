use crate::{
    config::{Colors, Config, PercentageMode, Period},
    model::PROVIDERS,
};
use gtk::{Orientation, prelude::*};
use std::{cell::RefCell, path::PathBuf, rc::Rc};
#[derive(Clone)]
struct Controls {
    percent: gtk::CheckButton,
    label: gtk::CheckButton,
    mode: gtk::DropDown,
    period: gtk::DropDown,
    colors: Vec<gtk::Entry>,
    alarm: gtk::CheckButton,
    sound: gtk::CheckButton,
    schedule: gtk::CheckButton,
}
impl Controls {
    fn values(&self) -> Config {
        Config {
            show_percent: self.percent.is_active(),
            show_label: self.label.is_active(),
            percentage_mode: if self.mode.selected() == 0 {
                PercentageMode::Used
            } else {
                PercentageMode::Remaining
            },
            period: if self.period.selected() == 0 {
                Period::Primary
            } else {
                Period::Secondary
            },
            colors: Colors {
                claude: self.colors[0].text().into(),
                codex: self.colors[1].text().into(),
                gemini: self.colors[2].text().into(),
            },
            background_color: self.colors[3].text().into(),
            alarm_enabled: self.alarm.is_active(),
            alarm_sound: self.sound.is_active(),
            alarm_on_schedule: self.schedule.is_active(),
        }
    }
    fn set(&self, c: &Config) {
        self.percent.set_active(c.show_percent);
        self.label.set_active(c.show_label);
        self.mode
            .set_selected(u32::from(c.percentage_mode == PercentageMode::Remaining));
        self.period
            .set_selected(u32::from(c.period == Period::Secondary));
        for (entry, value) in self.colors.iter().zip([
            &c.colors.claude,
            &c.colors.codex,
            &c.colors.gemini,
            &c.background_color,
        ]) {
            entry.set_text(value);
        }
        self.alarm.set_active(c.alarm_enabled);
        self.sound.set_active(c.alarm_sound);
        self.schedule.set_active(c.alarm_on_schedule);
    }
}
pub fn open(
    parent: &gtk::ApplicationWindow,
    config: Config,
    path: PathBuf,
    apply: impl Fn(Config) + 'static,
) -> gtk::Window {
    let window = gtk::Window::builder()
        .title("Cấu hình · AI Usage Tray")
        .transient_for(parent)
        .modal(true)
        .resizable(false)
        .build();
    let content = gtk::Box::new(Orientation::Vertical, 12);
    for side in [
        gtk::PositionType::Top,
        gtk::PositionType::Bottom,
        gtk::PositionType::Left,
        gtk::PositionType::Right,
    ] {
        match side {
            gtk::PositionType::Top => content.set_margin_top(24),
            gtk::PositionType::Bottom => content.set_margin_bottom(24),
            gtk::PositionType::Left => content.set_margin_start(24),
            _ => content.set_margin_end(24),
        }
    }
    // 560 trừ lề 24 mỗi bên.
    content.set_size_request(512, -1);
    let c = Controls {
        percent: gtk::CheckButton::with_label("Hiện % trên biểu tượng khay hệ thống"),
        label: gtk::CheckButton::with_label("Hiện CL / CX / GM phía trên %"),
        mode: gtk::DropDown::from_strings(&["Phần trăm đã dùng", "Phần trăm còn lại"]),
        period: gtk::DropDown::from_strings(&["Hạn mức ngắn hạn", "Hạn mức dài hạn"]),
        colors: (0..4).map(|_| gtk::Entry::new()).collect(),
        alarm: gtk::CheckButton::with_label("Alarm khi hạn mức 5 giờ được xác nhận về 0%"),
        sound: gtk::CheckButton::with_label("Phát âm thanh khi báo reset"),
        schedule: gtk::CheckButton::with_label("Nhắc thêm khi đến giờ reset, chưa có xác nhận"),
    };
    c.set(&config);
    content.append(&c.percent);
    content.append(&c.label);
    content.append(&c.mode);
    content.append(&c.period);
    for (name, entry) in [
        "Màu Claude",
        "Màu Codex",
        "Màu Gemini",
        "Màu nền biểu tượng",
    ]
    .iter()
    .zip(&c.colors)
    {
        let row = gtk::Box::new(Orientation::Horizontal, 12);
        let label = gtk::Label::new(Some(name));
        label.set_hexpand(true);
        label.set_xalign(0.);
        row.append(&label);
        entry.set_width_chars(10);
        entry.set_max_length(7);
        row.append(entry);
        let choose = gtk::Button::with_label("Chọn…");
        row.append(&choose);
        let parent = window.downgrade();
        let entry = entry.clone();
        choose.connect_clicked(move |_| {
            let Some(parent) = parent.upgrade() else {
                return;
            };
            #[allow(deprecated)]
            let chooser = gtk::ColorChooserDialog::new(Some("Chọn màu"), Some(&parent));
            if let Ok(color) = gtk::gdk::RGBA::parse(entry.text()) {
                chooser.set_rgba(&color);
            }
            chooser.set_use_alpha(false);
            let entry = entry.clone();
            chooser.connect_response(move |dialog, response| {
                if response == gtk::ResponseType::Ok {
                    let v = dialog.rgba();
                    entry.set_text(&format!(
                        "#{:02x}{:02x}{:02x}",
                        (v.red() * 255.).round() as u8,
                        (v.green() * 255.).round() as u8,
                        (v.blue() * 255.).round() as u8
                    ));
                }
                dialog.close();
            });
            chooser.present();
        });
        content.append(&row);
    }
    for widget in [&c.alarm, &c.sound, &c.schedule] {
        content.append(widget);
    }
    let previews = gtk::Box::new(Orientation::Horizontal, 16);
    previews.append(&gtk::Label::new(Some("Xem trước:")));
    let draft = Rc::new(RefCell::new(config));
    let mut areas = Vec::new();
    for (provider, used) in PROVIDERS.into_iter().zip([42., 68., 25.]) {
        let area = gtk::DrawingArea::builder()
            .content_width(64)
            .content_height(64)
            .build();
        let draft = draft.clone();
        area.set_draw_func(move |_, ctx, _, _| {
            let config = draft.borrow();
            let percent = if config.percentage_mode == PercentageMode::Remaining {
                100. - used
            } else {
                used
            };
            if let Ok(s) = super::icons::surface(provider, &config, Some(percent)) {
                let _ = ctx.set_source_surface(&s, 0., 0.);
                let _ = ctx.paint();
            }
        });
        previews.append(&area);
        areas.push(area);
    }
    content.append(&previews);
    let error = gtk::Label::new(None);
    error.set_wrap(true);
    error.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    error.set_lines(1);
    error.set_ellipsize(gtk::pango::EllipsizeMode::End);
    error.set_max_width_chars(1);
    error.add_css_class("error");
    content.append(&error);
    let filename = gtk::Label::new(Some(&path.to_string_lossy()));
    filename.set_wrap(true);
    filename.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    filename.set_lines(2);
    filename.set_ellipsize(gtk::pango::EllipsizeMode::End);
    filename.set_max_width_chars(1);
    filename.add_css_class("muted");
    content.append(&filename);
    let update: Rc<dyn Fn()> = Rc::new({
        let c = c.clone();
        let error = error.clone();
        move || {
            let config = c.values();
            c.label.set_sensitive(config.show_percent);
            c.mode.set_sensitive(config.show_percent);
            c.period.set_sensitive(config.show_percent);
            c.sound.set_sensitive(config.alarm_enabled);
            c.schedule.set_sensitive(config.alarm_enabled);
            match config.validate() {
                Ok(()) => {
                    *draft.borrow_mut() = config;
                    error.set_text("");
                    for a in &areas {
                        a.queue_draw();
                    }
                }
                Err(e) => error.set_text(&e.to_string()),
            }
        }
    });
    for checkbox in [&c.percent, &c.label, &c.alarm, &c.sound, &c.schedule] {
        let update = Rc::downgrade(&update);
        checkbox.connect_toggled(move |_| {
            if let Some(update) = update.upgrade() {
                update();
            }
        });
    }
    for dropdown in [&c.mode, &c.period] {
        let update = Rc::downgrade(&update);
        dropdown.connect_selected_notify(move |_| {
            if let Some(update) = update.upgrade() {
                update();
            }
        });
    }
    for entry in &c.colors {
        let update = Rc::downgrade(&update);
        entry.connect_changed(move |_| {
            if let Some(update) = update.upgrade() {
                update();
            }
        });
    }
    let buttons = gtk::Box::new(Orientation::Horizontal, 10);
    let defaults = gtk::Button::with_label("Mặc định");
    let cancel = gtk::Button::with_label("Hủy");
    let save = gtk::Button::with_label("Lưu và áp dụng");
    save.add_css_class("suggested-action");
    save.set_hexpand(true);
    buttons.append(&defaults);
    buttons.append(&cancel);
    buttons.append(&save);
    content.append(&buttons);
    let controls = c.clone();
    defaults.connect_clicked(move |_| controls.set(&Config::default()));
    let dialog = window.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(dialog) = dialog.upgrade() {
            dialog.close();
        }
    });
    let dialog = window.downgrade();
    save.connect_clicked(move |_| {
        let value = c.values();
        match value.save(&path) {
            Ok(()) => {
                apply(value);
                if let Some(dialog) = dialog.upgrade() {
                    dialog.close();
                }
            }
            Err(e) => error.set_text(&format!("Không lưu được: {e}")),
        }
    });
    update();
    // Keep preview callbacks alive for the dialog, without widget/signal cycles.
    window.connect_destroy(move |_| {
        let _ = &update;
    });
    window.set_child(Some(&content));
    window.present();
    window
}
