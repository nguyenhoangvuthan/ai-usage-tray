use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Stdio},
};
fn command(root: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_ai-usage-tray"));
    c.env("HOME", root)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("CLAUDE_CONFIG_DIR", root.join("claude"))
        .env("CODEX_HOME", root.join("codex"))
        .env("GEMINI_CLI_HOME", root.join("gemini-base"));
    c
}
#[test]
fn offline_once_is_headless_json_and_respects_environment_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let logs = root.join("gemini-base/.gemini/tmp/project/chats");
    fs::create_dir_all(&logs).unwrap();
    fs::write(logs.join("session-x.json"),json!({"messages":[{"id":"one","type":"gemini","timestamp":chrono::Local::now().to_rfc3339(),"tokens":{"input":20,"output":5}}]}).to_string()).unwrap();
    let out = command(root)
        .args(["--once", "--offline"])
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["providers"]["gemini"]["tokens_today"]["input"], 20);
    assert_eq!(v["providers"]["claude"]["limits"], Value::Null);
    assert_eq!(v["interval_seconds"], 5);
}
#[test]
fn install_and_uninstall_native_binary_bridge_and_settings_round_trip() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("claude")).unwrap();
    let original = json!({"customSetting":true});
    fs::write(root.join("claude/settings.json"), original.to_string()).unwrap();
    let output = command(root).args(["install"]).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bin = root.join(".local/bin/ai-usage-tray");
    assert!(bin.exists());
    assert_eq!(
        fs::metadata(&bin).unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert_eq!(&fs::read(&bin).unwrap()[..4], b"\x7fELF");
    let bridge = root.join(".local/bin/ai-usage-claude-bridge");
    assert_eq!(fs::read_link(&bridge).unwrap(), bin);
    assert!(root.join("config/autostart/ai-usage-tray.desktop").exists());
    let output = command(root).args(["install"]).output().unwrap();
    assert!(output.status.success()); // Idempotent reinstall.
    let mut child = Command::new(&bridge)
        .env("HOME", root)
        .env("XDG_STATE_HOME", root.join("state"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(
            br#"{"prompt":"do-not-store","rate_limits":{"five_hour":{"used_percentage":25}}}"#,
        )
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("25%"));
    assert!(
        !fs::read_to_string(root.join("state/ai-usage-tray/claude-limits.json"))
            .unwrap()
            .contains("do-not-store")
    );
    let output = command(root).arg("uninstall").output().unwrap();
    assert!(output.status.success());
    assert!(!bin.exists());
    assert!(!bridge.exists());
    let settings: Value =
        serde_json::from_slice(&fs::read(root.join("claude/settings.json")).unwrap()).unwrap();
    assert_eq!(settings, original);
    assert!(
        root.join("state/ai-usage-tray/claude-settings.before-tray.json")
            .exists()
    );
    assert!(root.join("state/ai-usage-tray/claude-limits.json").exists());
}
#[test]
fn invalid_settings_abort_install_before_writing_binary_and_dry_run_has_no_side_effects() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let output = command(root)
        .args(["install", "--service", "--dry-run"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(fs::read_dir(root).unwrap().count(), 0);
    fs::create_dir(root.join("claude")).unwrap();
    fs::write(root.join("claude/settings.json"), "{broken").unwrap();
    let output = command(root).arg("install").output().unwrap();
    assert!(!output.status.success());
    assert!(!root.join(".local/bin/ai-usage-tray").exists());
}
