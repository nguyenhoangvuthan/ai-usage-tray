use super::{Poll, process::Process};
use crate::{
    model::{Limits, Window, now, timestamp},
    paths::{Paths, atomic_json, executable, read_json},
};
use anyhow::{Result, ensure};
use serde_json::Value;
use std::{
    path::PathBuf,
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
const POLL_INTERVAL: f64 = 60.;
const POLL_TIMEOUT: Duration = Duration::from_secs(15);

fn fetch(command: &mut Command, deadline: Instant, observed: Option<f64>) -> Result<Limits> {
    let timeout = deadline.saturating_duration_since(Instant::now());
    ensure!(!timeout.is_zero(), "CLI timeout");
    let bytes = Process::spawn(command)?.output(timeout)?;
    normalize(
        &serde_json::from_slice(&bytes)?,
        observed.unwrap_or_else(now),
    )
}

pub struct GeminiClient {
    pub command: Command,
    pub state: Poll,
    isolated_command: Option<Command>,
    cache: PathBuf,
    pub next_poll: f64,
    failures: u32,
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
        let cache = paths.state.join("gemini-api-limits.json");
        let snapshot = read_json(&cache)
            .ok()
            .and_then(|v| serde_json::from_value::<Limits>(v).ok())
            .filter(Limits::valid);
        let next_poll = snapshot
            .as_ref()
            .map_or(0., |l| l.observed_at + POLL_INTERVAL);
        Self {
            command,
            state: Poll {
                snapshot,
                error: None,
            },
            isolated_command,
            cache,
            next_poll,
            failures: 0,
        }
    }
    fn due(&self, time: f64) -> bool {
        if time >= self.next_poll {
            return true;
        }
        if self.failures > 0 {
            return false;
        }
        let Some(limits) = &self.state.snapshot else {
            return true;
        };
        [&limits.primary, &limits.secondary]
            .into_iter()
            .flatten()
            .filter_map(|w| w.resets_at)
            .any(|r| r > limits.observed_at && r <= time)
    }
    pub fn poll(&mut self) -> Poll {
        self.poll_impl(now(), None)
    }
    pub fn poll_at(&mut self, time: f64) -> Poll {
        self.poll_impl(time, Some(time))
    }
    fn poll_impl(&mut self, time: f64, observed: Option<f64>) -> Poll {
        if !self.due(time) {
            return self.state.clone();
        }
        self.next_poll = time + POLL_INTERVAL;
        let deadline = Instant::now() + POLL_TIMEOUT;
        let isolated = self
            .isolated_command
            .as_mut()
            .and_then(|command| fetch(command, deadline, observed).ok());
        let result = match isolated {
            Some(limits) => Ok(limits),
            None => {
                let direct = fetch(&mut self.command, deadline, observed);
                // Nếu chỉ đường trực tiếp hoạt động, dùng lại nó cho các lần poll sau.
                if direct.is_ok() {
                    self.isolated_command = None;
                }
                direct
            }
        };
        match result {
            Ok(limits) => {
                self.failures = 0;
                self.next_poll = limits.observed_at + POLL_INTERVAL;
                self.state.error = None;
                if atomic_json(&self.cache, &limits).is_err() {
                    self.state.error =
                        Some("Gemini: đọc quota thành công nhưng không lưu được cache.".into());
                }
                self.state.snapshot = Some(limits);
            }
            Err(_) => {
                self.failures = self.failures.saturating_add(1);
                let delay = (5 * 2u32.pow(self.failures.min(3))).min(30) as f64;
                self.state.error = Some(format!(
                    "Gemini: chưa đọc được quota; kiểm tra Antigravity CLI (agy) và /usage bằng tài khoản Pro; thử lại sau {delay} giây."
                ));
                self.next_poll = time + delay;
            }
        }
        self.state.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tries_isolated_agy_first_keeps_it_on_outage_and_reuses_working_fallback() {
        let home = tempfile::tempdir().unwrap();
        let mut client = GeminiClient::new(&Paths::isolated(home.path()));
        let mut usage = Command::new("printf");
        usage.args([
            "%s",
            r#"{"command":{"name":"usage","data":{"groups":[{"buckets":[{"id":"gemini-5h","remaining_fraction":0.6}]}]}}}"#,
        ]);
        client.command = Command::new("false");
        client.isolated_command = Some(usage);
        let first = client.poll_at(100.);
        assert!(first.error.is_none());
        assert!(client.isolated_command.is_some());

        client.isolated_command = Some(Command::new("false"));
        let outage = client.poll_at(100. + POLL_INTERVAL);
        assert!(outage.error.is_some());
        assert!(client.isolated_command.is_some());

        let mut direct_usage = Command::new("printf");
        direct_usage.args([
            "%s",
            r#"{"command":{"name":"usage","data":{"groups":[{"buckets":[{"id":"gemini-5h","remaining_fraction":0.6}]}]}}}"#,
        ]);
        client.command = direct_usage;
        let retry = client.next_poll;
        let fallback = client.poll_at(retry);
        assert!(fallback.error.is_none());
        assert_eq!(
            fallback.snapshot.unwrap().primary.unwrap().used_percent,
            40.
        );
        assert!(client.isolated_command.is_none());
    }
}
