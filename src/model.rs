use chrono::{DateTime, Local, NaiveDateTime, TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const PROVIDERS: [&str; 3] = ["claude", "codex", "gemini"];
pub fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
pub fn timestamp(v: &Value) -> Option<f64> {
    let n = v.as_f64().or_else(|| {
        let s = v.as_str()?;
        DateTime::parse_from_rfc3339(s)
            .map(|d| d.timestamp() as f64 + d.timestamp_subsec_nanos() as f64 / 1e9)
            .ok()
            .or_else(|| {
                let d = NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f").ok()?;
                let d = Local.from_local_datetime(&d).earliest()?;
                Some(d.timestamp() as f64 + d.timestamp_subsec_nanos() as f64 / 1e9)
            })
    })?;
    local_time(n).map(|_| n)
}
pub fn local_time(n: f64) -> Option<DateTime<Local>> {
    if !n.is_finite() || n.abs() > 8_000_000_000_000. {
        return None;
    }
    DateTime::from_timestamp(n.floor() as i64, ((n - n.floor()) * 1e9) as u32)
        .map(|d| d.with_timezone(&Local))
}
pub fn number(v: &Value) -> u64 {
    v.as_f64()
        .filter(|n| n.is_finite() && *n > 0.)
        .unwrap_or(0.) as u64
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Tokens {
    pub input: u64,
    pub cache: u64,
    pub output: u64,
}
impl Tokens {
    pub fn add(&mut self, t: &Self) {
        self.input = self.input.saturating_add(t.input);
        self.cache = self.cache.saturating_add(t.cache);
        self.output = self.output.saturating_add(t.output);
    }
    pub fn delta(&self, old: &Self) -> Self {
        Self {
            input: self.input.saturating_sub(old.input),
            cache: self.cache.saturating_sub(old.cache),
            output: self.output.saturating_sub(old.output),
        }
    }
    pub fn merge_max(&mut self, t: &Self) {
        self.input = self.input.max(t.input);
        self.output = self.output.max(t.output);
        self.cache = self.cache.max(t.cache);
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Window {
    pub used_percent: f64,
    pub resets_at: Option<f64>,
}
impl Window {
    pub fn from_value(v: &Value, key: &str) -> Option<Self> {
        Some(Self {
            used_percent: v[key].as_f64()?.max(0.),
            resets_at: timestamp(&v["resets_at"]),
        })
    }
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Limits {
    pub observed_at: f64,
    pub source: String,
    pub primary: Option<Window>,
    pub secondary: Option<Window>,
    pub primary_minutes: Option<f64>,
    pub secondary_minutes: Option<f64>,
}
impl Limits {
    pub fn valid(&self) -> bool {
        local_time(self.observed_at).is_some()
            && [&self.primary, &self.secondary].iter().all(|w| {
                w.as_ref().is_none_or(|w| {
                    w.used_percent.is_finite()
                        && w.used_percent >= 0.
                        && w.resets_at.is_none_or(|n| local_time(n).is_some())
                })
            })
    }
    pub fn claude_snapshot(v: &Value) -> Option<Self> {
        let rate = v.get("rate_limits")?.as_object()?;
        Some(Self {
            observed_at: timestamp(&v["observed_at"])?,
            source: v["source"]
                .as_str()
                .unwrap_or("Claude Code · statusLine (snapshot của phiên)")
                .into(),
            primary: rate
                .get("five_hour")
                .and_then(|w| Window::from_value(w, "used_percentage")),
            secondary: rate
                .get("seven_day")
                .and_then(|w| Window::from_value(w, "used_percentage")),
            primary_minutes: Some(300.),
            secondary_minutes: Some(10080.),
        })
    }
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Details {
    pub tokens_today: Tokens,
    pub limits: Option<Limits>,
    pub quota_error: Option<String>,
    pub last_event: Option<f64>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Scan {
    pub scanned_at: f64,
    pub interval_seconds: u32,
    pub errors: Vec<String>,
    pub files: usize,
    pub providers: BTreeMap<String, Details>,
}
impl Default for Scan {
    fn default() -> Self {
        Self {
            scanned_at: now(),
            interval_seconds: 5,
            errors: vec![],
            files: 0,
            providers: PROVIDERS
                .into_iter()
                .map(|p| (p.into(), Details::default()))
                .collect(),
        }
    }
}
pub fn compact(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.2}M", n as f64 / 1e6)
    } else if n >= 1000 {
        format!("{:.1}K", n as f64 / 1e3)
    } else {
        n.to_string()
    }
}
pub fn reset_text(reset: Option<f64>, now: f64) -> String {
    let Some(reset) = reset else {
        return "Chưa có thời điểm reset".into();
    };
    if reset <= now {
        return "Đã đến giờ reset · chờ dữ liệu mới".into();
    }
    let seconds = (reset - now) as u64;
    let duration = if seconds >= 86400 {
        format!("{} ngày {} giờ", seconds / 86400, seconds % 86400 / 3600)
    } else {
        format!("{} giờ {:02} phút", seconds / 3600, seconds % 3600 / 60)
    };
    let date = local_time(reset)
        .map(|d| d.format("%d/%m %H:%M").to_string())
        .unwrap_or_default();
    format!("Reset sau {duration} · {date}")
}
