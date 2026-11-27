use anyhow::{Context, Result};
use serde::Serialize;
use std::{
    env,
    fs::{self, DirBuilder},
    io::Write,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug)]
pub struct Paths {
    pub home: PathBuf,
    pub config: PathBuf,
    pub data: PathBuf,
    pub state: PathBuf,
    pub claude: PathBuf,
    pub codex: PathBuf,
    pub gemini: PathBuf,
}
impl Paths {
    pub fn from_env() -> Result<Self> {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .context("Không tìm thấy HOME")?;
        let get = |key, fallback: PathBuf| {
            env::var_os(key)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or(fallback)
        };
        Ok(Self {
            config: get("XDG_CONFIG_HOME", home.join(".config")),
            data: get("XDG_DATA_HOME", home.join(".local/share")),
            state: get("XDG_STATE_HOME", home.join(".local/state")).join("ai-usage-tray"),
            claude: get("CLAUDE_CONFIG_DIR", home.join(".claude")),
            codex: get("CODEX_HOME", home.join(".codex")),
            gemini: get("GEMINI_CLI_HOME", home.clone()).join(".gemini"),
            home,
        })
    }
    pub fn config_file(&self) -> PathBuf {
        self.config.join("ai-usage-tray/config.json")
    }
    pub fn isolated(root: &Path) -> Self {
        Self {
            home: root.into(),
            config: root.join("config"),
            data: root.join("data"),
            state: root.join("state"),
            claude: root.join("claude"),
            codex: root.join("codex"),
            gemini: root.join("gemini"),
        }
    }
}
pub fn private_dir(path: &Path) -> Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)?;
    Ok(())
}
pub fn atomic_write(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let parent = path.parent().context("Đường dẫn không có thư mục cha")?;
    private_dir(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(mode))?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|e| e.error)?;
    Ok(())
}
pub fn atomic_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    atomic_write(path, &bytes, 0o600)
}
pub fn read_json(path: &Path) -> Result<serde_json::Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}
pub fn executable(name: &str, home: &Path) -> PathBuf {
    if let Some(paths) = env::var_os("PATH") {
        for root in env::split_paths(&paths) {
            let p = root.join(name);
            if p.is_file() && fs::metadata(&p).is_ok_and(|m| m.permissions().mode() & 0o111 != 0) {
                return p;
            }
        }
    }
    home.join(".local/bin").join(name)
}
