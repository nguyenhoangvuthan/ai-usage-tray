use crate::paths::{Paths, atomic_json, atomic_write, private_dir, read_json};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    env, fs,
    os::unix::{fs::symlink, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
pub const SERVICE: &str = "ai-usage-tray.service";
const SAVED_ENV: [&str; 7] = [
    "PATH",
    "CODEX_HOME",
    "CLAUDE_CONFIG_DIR",
    "GEMINI_CLI_HOME",
    "XDG_STATE_HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
];
pub fn unit_quote(s: &str, exec: bool) -> String {
    let mut s = s
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t")
        .replace('%', "%%");
    if exec {
        s = s.replace('$', "$$");
    }
    format!("\"{s}\"")
}
pub fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&b))
    {
        s.into()
    } else {
        format!("'{}'", s.replace('\'', "'\"'\"'"))
    }
}
pub fn service_unit(binary: &Path, environment: &[(String, String)]) -> String {
    let mut env_lines = String::new();
    for (key, value) in environment {
        if SAVED_ENV.contains(&key.as_str()) {
            env_lines.push_str(&format!(
                "Environment={}\n",
                unit_quote(&format!("{key}={value}"), false)
            ));
        }
    }
    format!(
        "[Unit]\nDescription=AI Usage Tray (Rust · Claude, Codex and Gemini)\nPartOf=graphical-session.target\nAfter=graphical-session-pre.target\nStartLimitIntervalSec=0\n\n[Service]\nType=simple\nExecStart={}\n{env_lines}Restart=on-failure\nRestartSec=10\nTimeoutStopSec=60\nUMask=0077\nStandardOutput=journal\nStandardError=journal\n\n[Install]\nWantedBy=graphical-session.target\n",
        unit_quote(&binary.to_string_lossy(), true)
    )
}
pub fn desktop_entry(binary: &Path, service: bool) -> String {
    // Exec is parsed twice: Desktop Entry string escaping, then Exec argument escaping.
    let arg = binary
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('`', "\\`")
        .replace('$', "\\$")
        .replace('%', "%%");
    let exec = if service {
        format!("systemctl --user start {SERVICE}")
    } else {
        format!("\"{arg}\"").replace('\\', "\\\\")
    };
    format!(
        "[Desktop Entry]\nType=Application\nName=AI Usage Tray\nComment=Usage Claude Code, Codex và Gemini\nExec={exec}\nIcon=utilities-system-monitor\nTerminal=false\nCategories=Utility;Monitor;\nX-GNOME-Autostart-enabled=true\n"
    )
}
fn systemctl(args: &[&str]) -> Result<()> {
    ensure!(
        Command::new("systemctl")
            .arg("--user")
            .args(args)
            .status()?
            .success(),
        "systemctl --user thất bại"
    );
    Ok(())
}
fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}
fn settings(paths: &Paths) -> Result<Value> {
    let p = paths.claude.join("settings.json");
    let v = if p.exists() {
        read_json(&p).context("Không đọc được Claude settings; chưa thay đổi cài đặt")?
    } else {
        json!({})
    };
    ensure!(v.is_object(), "Claude settings phải là JSON object");
    Ok(v)
}
#[derive(Debug)]
pub struct InstallPlan {
    pub files: Vec<(PathBuf, Vec<u8>, u32)>,
    pub binary: PathBuf,
    pub bridge: PathBuf,
    pub unit: PathBuf,
    pub autostart: PathBuf,
    pub use_service: bool,
}
pub fn prepare(paths: &Paths, service: bool) -> Result<InstallPlan> {
    let binary = paths.home.join(".local/bin/ai-usage-tray");
    let bridge = paths.home.join(".local/bin/ai-usage-claude-bridge");
    let unit = paths.config.join("systemd/user").join(SERVICE);
    let autostart = paths.config.join("autostart/ai-usage-tray.desktop");
    let use_service = service || unit.exists();
    let mut values = settings(paths)?;
    let mut files = vec![(
        paths.data.join("applications/ai-usage-tray.desktop"),
        desktop_entry(&binary, use_service).into_bytes(),
        0o644,
    )];
    if use_service {
        let environment: Vec<_> = SAVED_ENV
            .iter()
            .filter_map(|key| env::var(key).ok().map(|value| (key.to_string(), value)))
            .collect();
        files.push((
            unit.clone(),
            service_unit(&binary, &environment).into_bytes(),
            0o600,
        ));
    } else {
        files.push((
            autostart.clone(),
            desktop_entry(&binary, false).into_bytes(),
            0o644,
        ));
    }
    if values.get("statusLine").is_none() {
        let settings_path = paths.claude.join("settings.json");
        let backup = paths.state.join("claude-settings.before-tray.json");
        if settings_path.exists() && !backup.exists() {
            files.push((backup, fs::read(&settings_path)?, 0o600));
        }
        values["statusLine"] = json!({"type": "command", "command": shell_quote(&bridge.to_string_lossy()), "refreshInterval": 5});
        files.push((settings_path, serde_json::to_vec_pretty(&values)?, 0o600));
    }
    Ok(InstallPlan {
        files,
        binary,
        bridge,
        unit,
        autostart,
        use_service,
    })
}
pub fn install(paths: &Paths, service: bool, start: bool, dry_run: bool) -> Result<()> {
    let plan = prepare(paths, service)?;
    if dry_run {
        println!(
            "Binary: {}\nBridge: {}",
            plan.binary.display(),
            plan.bridge.display()
        );
        for (path, _, _) in plan.files {
            println!("Ghi: {}", path.display());
        }
        if plan.use_service {
            println!("Bật {SERVICE}; gỡ XDG autostart cũ.");
        }
        return Ok(());
    }
    if plan.use_service {
        ensure!(
            Command::new("systemctl")
                .args(["--user", "show-environment"])
                .stdout(Stdio::null())
                .status()?
                .success(),
            "Không kết nối được systemd user manager"
        );
    }
    let source = env::current_exe()?.canonicalize()?;
    // Atomic replacement also permits upgrading a running executable.
    atomic_write(&plan.binary, &fs::read(source)?, 0o755)?;
    let tmp = tempfile::tempdir_in(plan.binary.parent().unwrap())?;
    symlink(&plan.binary, tmp.path().join("bridge"))?;
    fs::rename(tmp.path().join("bridge"), &plan.bridge)?;
    for (path, content, mode) in plan.files {
        atomic_write(&path, &content, mode)?;
    }
    if plan.use_service {
        systemctl(&["daemon-reload"])?;
        systemctl(&["enable", SERVICE])?;
        remove(&plan.autostart)?;
        if start {
            let mut args = vec!["import-environment"];
            args.extend(
                [
                    "DISPLAY",
                    "WAYLAND_DISPLAY",
                    "XAUTHORITY",
                    "XDG_CURRENT_DESKTOP",
                ]
                .into_iter()
                .filter(|k| env::var_os(k).is_some()),
            );
            if args.len() > 1 {
                systemctl(&args)?;
            }
            systemctl(&["restart", SERVICE])?;
        }
    } else if start {
        private_dir(&paths.state)?;
        let log_path = paths.state.join("app.log");
        atomic_write(&log_path, b"", 0o600)?;
        let log = fs::OpenOptions::new().append(true).open(&log_path)?;
        Command::new(&plan.binary)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .process_group(0)
            .spawn()?;
    }
    println!(
        "Đã cài {}. Cấu hình và cache cũ được giữ lại.",
        plan.binary.display()
    );
    Ok(())
}
pub fn uninstall(paths: &Paths, dry_run: bool) -> Result<()> {
    let binary = paths.home.join(".local/bin/ai-usage-tray");
    let bridge = paths.home.join(".local/bin/ai-usage-claude-bridge");
    let unit = paths.config.join("systemd/user").join(SERVICE);
    let mut values = settings(paths)?;
    let command = shell_quote(&bridge.to_string_lossy());
    let owns_status = values["statusLine"]["command"].as_str() == Some(&command);
    let paths_to_remove = [
        binary,
        bridge,
        paths.config.join("autostart/ai-usage-tray.desktop"),
        paths.data.join("applications/ai-usage-tray.desktop"),
    ];
    if dry_run {
        for p in paths_to_remove {
            println!("Gỡ: {}", p.display());
        }
        if unit.exists() {
            println!("Dừng và gỡ: {}", unit.display());
        }
        return Ok(());
    }
    if unit.exists() {
        systemctl(&["disable", "--now", SERVICE])?;
        remove(&unit)?;
        systemctl(&["daemon-reload"])?;
    }
    for p in paths_to_remove {
        remove(&p)?;
    }
    if owns_status {
        values.as_object_mut().unwrap().remove("statusLine");
        atomic_json(&paths.claude.join("settings.json"), &values)?;
    }
    println!("Đã gỡ launcher/service/autostart/bridge. Giữ nguyên dữ liệu và cấu hình.");
    Ok(())
}
