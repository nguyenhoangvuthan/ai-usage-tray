use crate::{model::now, paths::atomic_json};
use anyhow::Result;
use serde_json::{Value, json};
use std::path::Path;
pub fn capture(data: &Value, state: &Path) -> Result<String> {
    let rate = &data["rate_limits"];
    if rate.as_object().is_some_and(|r| !r.is_empty()) {
        atomic_json(
            &state.join("claude-limits.json"),
            &json!({"observed_at": now(), "rate_limits": rate}),
        )?;
    }
    let mut pieces = vec!["AI Usage Tray".to_string()];
    for (key, label) in [("five_hour", "5h"), ("seven_day", "7d")] {
        if let Some(n) = rate[key]["used_percentage"].as_f64() {
            pieces.push(format!("{label}: {n}% đã dùng"));
        }
    }
    Ok(pieces.join(" · "))
}
