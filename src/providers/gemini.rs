use super::{Poll, process::Process};
use crate::{
    model::{Limits, Window, now, timestamp},
    paths::{Paths, executable},
};
use anyhow::{Result, ensure};
use serde_json::Value;
use std::{
    process::Command,
    time::{Duration, Instant},
};
pub fn normalize(v: &Value, observed: f64) -> Result<Limits> {
    ensure!(v["command"]["name"] == "usage", "Thiếu kết quả /usage");
    let groups = v["command"]["data"]["groups"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("Thiếu nhóm quota"))?;
    let mut l = Limits {
        observed_at: observed,
        source: "Antigravity CLI · /usage · Gemini Models".into(),
        primary_minutes: Some(300.),
        secondary_minutes: Some(10080.),
        ..Limits::default()
    };
    for g in groups {
        for b in g["buckets"].as_array().into_iter().flatten() {
            if b["disabled"].as_bool().unwrap_or(false) {
                continue;
            }
            let Some(f) = b["remaining_fraction"]
                .as_f64()
                .filter(|f| (0. ..=1.).contains(f))
            else {
                continue;
            };
            let w = Some(Window {
                used_percent: ((1. - f) * 100.).round(),
                resets_at: b["reset_time"]
                    .as_str()
                    .and_then(|_| timestamp(&b["reset_time"]))
                    .filter(|t| *t > 0.),
            });
            match b["id"].as_str() {
                Some("gemini-5h") => l.primary = w,
                Some("gemini-weekly") => l.secondary = w,
                _ => (),
            }
        }
    }
    ensure!(
        l.primary.is_some() || l.secondary.is_some(),
        "Thiếu hạn mức nhóm Gemini"
    );
    Ok(l)
}
// Chỉ poll khi quota có thể đã đổi vì /usage vẫn phải khởi động agy.
const ACTIVE_GAP: f64 = 60.;
const IDLE_INTERVAL: f64 = 900.;
const RETRY_INTERVAL: f64 = 300.;
const POLL_TIMEOUT: Duration = Duration::from_secs(15);

fn fetch(command: &mut Command, deadline: Instant) -> Result<Limits> {
    let timeout = deadline.saturating_duration_since(Instant::now());
    ensure!(!timeout.is_zero(), "CLI timeout");
    let bytes = Process::spawn(command)?.output(timeout)?;
    normalize(&serde_json::from_slice(&bytes)?, now())
}

pub struct GeminiClient {
    pub command: Command,
    pub state: Poll,
    isolated_command: Option<Command>,
    last_poll: Option<f64>,
}
impl GeminiClient {
    pub fn new(paths: &Paths) -> Self {
        let mut command = Command::new(executable("agy", &paths.home));
        command
            .args([
                "-p",
                "/usage",
                "--output-format",
                "json",
                "--log-file",
                "/dev/null",
            ])
            .current_dir("/");
        let config = paths.home.join(".gemini/config");
        let bwrap = executable("bwrap", &paths.home);
        let isolated_command = (config.is_dir() && bwrap.is_file()).then(|| {
            // Giữ đăng nhập của agy, che cấu hình plugin/MCP trong tiến trình poll.
            let mut isolated = Command::new(bwrap);
            isolated
                .args([
                    "--die-with-parent",
                    "--bind",
                    "/",
                    "/",
                    "--dev",
                    "/dev",
                    "--tmpfs",
                ])
                .arg(config)
                .args(["--chdir", "/", "--"])
                .arg(command.get_program())
                .args(command.get_args());
            isolated
        });
        Self {
            command,
            state: Poll::default(),
            isolated_command,
            last_poll: None,
        }
    }
    /// `activity`: thời điểm gần nhất có bước model agy/Gemini trong log cục bộ.
    fn due(&self, time: f64, activity: Option<f64>) -> bool {
        let Some(last) = self.last_poll else {
            return true;
        };
        let since = time - last;
        if self.state.error.is_some() {
            return since >= RETRY_INTERVAL;
        }
        let reset_passed = self
            .state
            .snapshot
            .iter()
            .flat_map(|l| [&l.primary, &l.secondary])
            .flatten()
            .filter_map(|w| w.resets_at)
            .any(|r| r > last && r <= time);
        let used_since = activity.is_some_and(|a| a > last);
        reset_passed || (used_since && since >= ACTIVE_GAP) || since >= IDLE_INTERVAL
    }
    pub fn poll(&mut self, time: f64, activity: Option<f64>) -> Poll {
        if !self.due(time, activity) {
            return self.state.clone();
        }
        let deadline = Instant::now() + POLL_TIMEOUT;
        let isolated = self
            .isolated_command
            .as_mut()
            .and_then(|command| fetch(command, deadline).ok());
        let result = match isolated {
            Some(limits) => Ok(limits),
            None => {
                let direct = fetch(&mut self.command, deadline);
                // Nếu chỉ đường trực tiếp hoạt động, dùng lại nó cho các lần poll sau.
                if direct.is_ok() || Instant::now() >= deadline {
                    self.isolated_command = None;
                }
                direct
            }
        };
        match result {
            Ok(limits) => {
                self.state.snapshot = Some(limits);
                self.state.error = None;
            }
            Err(_) => {
                self.state.error = Some(
                    "Chưa đọc được quota Gemini. Kiểm tra Antigravity CLI (agy) và /usage bằng tài khoản Pro."
                        .into(),
                );
            }
        }
        self.last_poll = Some(time);
        self.state.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tries_isolated_agy_first_and_reuses_working_fallback() {
        let home = tempfile::tempdir().unwrap();
        let mut client = GeminiClient::new(&Paths::isolated(home.path()));
        let mut usage = Command::new("printf");
        usage.args([
            "%s",
            r#"{"command":{"name":"usage","data":{"groups":[{"buckets":[{"id":"gemini-5h","remaining_fraction":0.6}]}]}}}"#,
        ]);
        client.command = Command::new("false");
        client.isolated_command = Some(usage);
        let first = client.poll(0., None);
        assert!(first.error.is_none());
        assert!(client.isolated_command.is_some());

        client.command = client.isolated_command.take().unwrap();
        client.isolated_command = Some(Command::new("false"));
        let fallback = client.poll(IDLE_INTERVAL, None);
        assert!(fallback.error.is_none());
        assert_eq!(
            fallback.snapshot.unwrap().primary.unwrap().used_percent,
            40.
        );
        assert!(client.isolated_command.is_none());
    }
}
