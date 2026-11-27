use crate::{
    model::Limits,
    paths::{atomic_json, read_json},
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::Path;
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Colors {
    pub claude: String,
    pub codex: String,
    pub gemini: String,
}
impl Default for Colors {
    fn default() -> Self {
        Self {
            claude: "#df9a78".into(),
            codex: "#65d5ba".into(),
            gemini: "#8ab4f8".into(),
        }
    }
}
impl Colors {
    pub fn get(&self, provider: &str) -> &str {
        match provider {
            "claude" => &self.claude,
            "codex" => &self.codex,
            _ => &self.gemini,
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PercentageMode {
    #[default]
    Used,
    Remaining,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Period {
    #[default]
    Primary,
    Secondary,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    pub show_percent: bool,
    pub show_label: bool,
    pub percentage_mode: PercentageMode,
    pub period: Period,
    #[serde(deserialize_with = "deserialize_colors")]
    pub colors: Colors,
    pub background_color: String,
    pub alarm_enabled: bool,
    pub alarm_sound: bool,
    pub alarm_on_schedule: bool,
}
fn deserialize_colors<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Colors, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    if !value.is_object() {
        return Err(serde::de::Error::custom("colors phải là JSON object"));
    }
    serde_json::from_value(value).map_err(serde::de::Error::custom)
}
impl Default for Config {
    fn default() -> Self {
        Self {
            show_percent: true,
            show_label: true,
            percentage_mode: PercentageMode::Used,
            period: Period::Primary,
            colors: Colors::default(),
            background_color: "#182231".into(),
            alarm_enabled: true,
            alarm_sound: true,
            alarm_on_schedule: true,
        }
    }
}
impl Config {
    pub fn validate(&self) -> Result<()> {
        for color in [
            &self.colors.claude,
            &self.colors.codex,
            &self.colors.gemini,
            &self.background_color,
        ] {
            ensure!(
                color.len() == 7
                    && color.starts_with('#')
                    && color.as_bytes()[1..].iter().all(|b| b.is_ascii_hexdigit()),
                "Màu phải có dạng #RRGGBB"
            );
        }
        Ok(())
    }
    pub fn load(path: &Path) -> (Self, Option<String>) {
        if !path.exists() {
            return (Self::default(), None);
        }
        let load = || -> Result<Self> {
            let value = read_json(path)?;
            ensure!(value.is_object(), "Config phải là JSON object");
            let c: Self = serde_json::from_value(value)?;
            c.validate()?;
            Ok(c)
        };
        match load() {
            Ok(c) => (c, None),
            Err(_) => (
                Self::default(),
                Some("Không đọc được cấu hình; đang dùng mặc định.".into()),
            ),
        }
    }
    pub fn save(&self, path: &Path) -> Result<()> {
        self.validate()?;
        atomic_json(path, self)
    }
    pub fn tray_value(&self, limits: Option<&Limits>) -> Option<f64> {
        let l = limits?;
        let used = match self.period {
            Period::Primary => l.primary.as_ref()?,
            Period::Secondary => l.secondary.as_ref()?,
        }
        .used_percent;
        Some(if self.percentage_mode == PercentageMode::Remaining {
            (100. - used).max(0.)
        } else {
            used
        })
    }
}
