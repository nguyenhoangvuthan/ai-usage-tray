use crate::{model::Details, paths::atomic_json};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AlarmState {
    pub reset_at: Option<f64>,
    pub had_usage: bool,
    pub last_observed: f64,
    pub due: Option<f64>,
    pub confirmed: Option<f64>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub provider: String,
    pub kind: &'static str,
    pub reset_at: f64,
}
pub struct ResetAlarms {
    pub state: BTreeMap<String, AlarmState>,
    path: PathBuf,
}
impl ResetAlarms {
    pub fn new(path: PathBuf) -> Self {
        let state = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self { state, path }
    }
    pub fn evaluate(
        &mut self,
        providers: &BTreeMap<String, Details>,
        now: f64,
        enabled: bool,
        remind: bool,
    ) -> Result<Vec<Event>> {
        let before = self.state.clone();
        let mut events = Vec::new();
        for (provider, details) in providers {
            let row = self.state.entry(provider.clone()).or_default();
            let reset = row.reset_at;
            let limits = details.limits.as_ref();
            let window = limits
                .filter(|l| l.primary_minutes == Some(300.))
                .and_then(|l| l.primary.as_ref());
            let observed = limits.map_or(0., |l| l.observed_at);
            if let Some(w) = window
                && observed > row.last_observed
            {
                if let Some(r) = reset
                    && row.had_usage
                    && observed >= r
                    && w.used_percent == 0.
                    && row.confirmed != reset
                    && now - r <= 18000.
                {
                    row.confirmed = reset;
                    if enabled {
                        events.push(Event {
                            provider: provider.clone(),
                            kind: "confirmed",
                            reset_at: r,
                        });
                    }
                }
                row.last_observed = observed;
            }
            if let Some(r) = reset
                && row.had_usage
                && (0. ..=18000.).contains(&(now - r))
                && row.due != reset
                && row.confirmed != reset
            {
                row.due = reset;
                if enabled && remind {
                    events.push(Event {
                        provider: provider.clone(),
                        kind: "due",
                        reset_at: r,
                    });
                }
            }
            if let Some(w) = window
                && let Some(next) = w.resets_at
                && next > now
                && observed >= row.last_observed
            {
                if reset.is_none_or(|r| (next - r).abs() > 60.) {
                    row.reset_at = Some(next);
                    row.had_usage = w.used_percent > 0.;
                } else {
                    row.had_usage |= w.used_percent > 0.;
                }
            }
        }
        if self.state != before
            && let Err(e) = atomic_json(&self.path, &self.state)
        {
            self.state = before;
            return Err(e);
        }
        Ok(events)
    }
}
