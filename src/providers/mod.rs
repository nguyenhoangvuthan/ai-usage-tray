pub mod claude;
pub mod codex;
pub mod gemini;
pub mod process;
use crate::{
    logs::LogCollector,
    model::{Limits, Scan, now},
    paths::Paths,
};
#[derive(Clone, Debug, Default)]
pub struct Poll {
    pub snapshot: Option<Limits>,
    pub error: Option<String>,
}
pub struct Collector {
    logs: LogCollector,
    pub claude: claude::ClaudeClient,
    pub codex: codex::CodexClient,
    pub gemini: gemini::GeminiClient,
    online: bool,
}
impl Collector {
    pub fn new(paths: Paths, online: bool) -> anyhow::Result<Self> {
        Ok(Self {
            logs: LogCollector::new(paths.clone()),
            claude: claude::ClaudeClient::new(&paths)?,
            codex: codex::CodexClient::new(&paths),
            gemini: gemini::GeminiClient::new(&paths),
            online,
        })
    }
    pub fn scan(&mut self) -> Scan {
        let mut result = self.logs.scan(now());
        if self.online {
            let status_line = result.providers.get_mut("claude").unwrap().limits.take();
            let replies = std::thread::scope(|s| {
                let c = s.spawn(|| self.claude.poll_with_status_line(status_line.as_ref()));
                let x = s.spawn(|| self.codex.poll());
                let g = s.spawn(|| self.gemini.poll());
                [
                    ("claude", c.join()),
                    ("codex", x.join()),
                    ("gemini", g.join()),
                ]
            });
            for (name, reply) in replies {
                let reply = reply.unwrap_or_else(|_| Poll {
                    snapshot: None,
                    error: Some(format!("{name}: worker quota gặp lỗi")),
                });
                let d = result.providers.get_mut(name).unwrap();
                if reply.snapshot.is_some() {
                    d.limits = reply.snapshot;
                }
                d.quota_error = reply.error.clone();
                if let Some(error) = reply.error {
                    result.errors.push(error);
                }
            }
        }
        result.scanned_at = now();
        result.errors.sort();
        result.errors.dedup();
        result
    }
}
