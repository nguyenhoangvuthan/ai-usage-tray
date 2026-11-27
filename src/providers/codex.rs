use super::{Poll, process::Process};
use crate::{
    model::{Limits, Window, now, timestamp},
    paths::{Paths, atomic_json, executable, read_json},
};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    process::Command,
    time::{Duration, Instant},
};
#[derive(Debug)]
pub struct RpcError {
    pub auth_required: bool,
    pub rate_limited: bool,
    pub retry_after: f64,
}
impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Codex app-server từ chối yêu cầu quota")
    }
}
impl std::error::Error for RpcError {}
impl RpcError {
    fn from_value(v: &Value) -> Self {
        let s = v["message"].as_str().unwrap_or("").to_lowercase();
        Self {
            auth_required: ["401", "403", "authentication", "unauthorized"]
                .iter()
                .any(|m| s.contains(m)),
            rate_limited: s.contains("429") || s.contains("too many requests"),
            retry_after: v["data"]["retryAfterSeconds"]
                .as_f64()
                .unwrap_or(0.)
                .max(0.),
        }
    }
}
pub struct AppServer {
    command: Command,
    process: Option<Process>,
    request_id: u64,
    pub timeout: Duration,
}
impl AppServer {
    pub fn new(paths: &Paths) -> Self {
        let mut cmd = Command::new(executable("codex", &paths.home));
        cmd.args(["app-server", "--listen", "stdio://"])
            .env("CODEX_HOME", &paths.codex)
            .current_dir(&paths.codex);
        Self::with_command(cmd, Duration::from_secs(4))
    }
    pub fn with_command(command: Command, timeout: Duration) -> Self {
        Self {
            command,
            process: None,
            request_id: 0,
            timeout,
        }
    }
    pub fn process_id(&self) -> Option<u32> {
        self.process.as_ref().map(Process::id)
    }
    fn request(&mut self, method: &str, params: Option<Value>) -> Result<Value> {
        self.request_id += 1;
        let id = self.request_id;
        let mut request = json!({"id": id, "method": method});
        if let Some(params) = params {
            request["params"] = params;
        }
        let p = self.process.as_mut().unwrap();
        p.send(&request)?;
        let deadline = Instant::now() + self.timeout;
        loop {
            let v: Value = serde_json::from_slice(&p.line(deadline)?)?;
            ensure!(v.is_object(), "RPC không hợp lệ");
            if v.get("method").is_some() {
                if let Some(id) = v.get("id") {
                    p.send(&json!({"id": id, "error": {"code": -32601, "message": "Usage monitor supports quota reads only"}}))?;
                }
                continue;
            }
            if v["id"] != id {
                continue;
            }
            if let Some(e) = v.get("error") {
                return Err(RpcError::from_value(e).into());
            }
            return v
                .get("result")
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("Thiếu RPC result"));
        }
    }
    fn read_inner(&mut self) -> Result<Value> {
        if self.process.as_mut().is_none_or(|p| !p.running()) {
            self.close();
            self.process = Some(Process::spawn(&mut self.command)?);
            self.request("initialize", Some(json!({"clientInfo": {"name": "ai_usage_tray", "version": env!("CARGO_PKG_VERSION")}, "capabilities": {"experimentalApi": false}})))?;
            self.process
                .as_mut()
                .unwrap()
                .send(&json!({"method": "initialized"}))?;
        }
        self.request("account/rateLimits/read", None)
    }
    pub fn read_limits(&mut self) -> Result<Value> {
        let result = self.read_inner();
        if result.is_err() {
            self.close();
        }
        result
    }
    pub fn close(&mut self) {
        self.process.take();
    }
}
pub fn normalize(data: &Value, observed: f64) -> Result<Limits> {
    let b = data["rateLimitsByLimitId"]
        .get("codex")
        .filter(|v| v.as_object().is_some_and(|v| !v.is_empty()))
        .unwrap_or(&data["rateLimits"]);
    ensure!(
        b.is_object() && (b["limitId"].is_null() || b["limitId"] == "codex"),
        "Thiếu bucket Codex"
    );
    ensure!(
        b.get("primary").is_some() || b.get("secondary").is_some(),
        "Thiếu cửa sổ quota"
    );
    let window = |key| -> Result<(Option<Window>, Option<f64>)> {
        let w = &b[key];
        if w.is_null() {
            return Ok((None, None));
        }
        let p = w["usedPercent"]
            .as_f64()
            .filter(|n| *n >= 0.)
            .ok_or_else(|| anyhow::anyhow!("Quota không hợp lệ"))?;
        let m = w["windowDurationMins"]
            .as_f64()
            .filter(|n| *n >= 0.)
            .ok_or_else(|| anyhow::anyhow!("Cửa sổ quota không hợp lệ"))?;
        let reset = timestamp(&w["resetsAt"]);
        ensure!(
            w["resetsAt"].is_null() || (w["resetsAt"].is_number() && reset.is_some()),
            "Mốc reset không hợp lệ"
        );
        Ok((
            Some(Window {
                used_percent: p,
                resets_at: reset,
            }),
            Some(m),
        ))
    };
    let (primary, primary_minutes) = window("primary")?;
    let (secondary, secondary_minutes) = window("secondary")?;
    Ok(Limits {
        observed_at: observed,
        source: "Codex · quota trực tiếp (app-server)".into(),
        primary,
        secondary,
        primary_minutes,
        secondary_minutes,
    })
}
pub struct CodexClient {
    pub transport: AppServer,
    cache: PathBuf,
    pub state: Poll,
    pub next_poll: f64,
    failures: u32,
}
impl CodexClient {
    pub fn new(paths: &Paths) -> Self {
        let cache = paths.state.join("codex-api-limits.json");
        let snapshot = read_json(&cache)
            .ok()
            .and_then(|v| serde_json::from_value::<Limits>(v).ok())
            .filter(Limits::valid);
        Self {
            transport: AppServer::new(paths),
            cache,
            state: Poll {
                snapshot,
                error: None,
            },
            next_poll: 0.,
            failures: 0,
        }
    }
    pub fn poll(&mut self) -> Poll {
        self.poll_at(now())
    }
    pub fn poll_at(&mut self, time: f64) -> Poll {
        if time < self.next_poll {
            return self.state.clone();
        }
        self.next_poll = time + 5.;
        match self
            .transport
            .read_limits()
            .and_then(|v| normalize(&v, now()))
        {
            Ok(snapshot) => {
                self.failures = 0;
                self.state.error = None;
                if atomic_json(&self.cache, &snapshot).is_err() {
                    self.state.error =
                        Some("Codex: đọc quota thành công nhưng không lưu được cache.".into());
                }
                self.state.snapshot = Some(snapshot);
            }
            Err(e) => {
                self.failures = self.failures.saturating_add(1);
                let mut delay = (5 * 2u32.pow(self.failures.min(3))).min(30) as f64;
                let auth = e
                    .downcast_ref::<RpcError>()
                    .is_some_and(|r| r.auth_required);
                if let Some(r) = e.downcast_ref::<RpcError>() {
                    if r.auth_required {
                        delay = 60.;
                    }
                    if r.rate_limited {
                        delay = delay.max(60.).max(r.retry_after);
                    }
                }
                self.state.error = Some(if auth {
                    "Codex: cần đăng nhập tài khoản ChatGPT qua Codex CLI.".into()
                } else {
                    format!(
                        "Codex: chưa cập nhật được quota; kiểm tra CLI/CODEX_HOME; thử lại sau {delay} giây."
                    )
                });
                self.next_poll = time + delay;
                self.transport.close();
            }
        }
        self.state.clone()
    }
}
