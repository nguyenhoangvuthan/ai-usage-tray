use crate::{
    model::{Limits, Scan, Tokens, Window, local_time, number, timestamp},
    paths::{Paths, read_json},
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{BufRead, BufReader, Seek, SeekFrom},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};
use walkdir::WalkDir;

#[derive(Clone)]
struct Record {
    provider: String,
    timestamp: f64,
    tokens: Tokens,
}
struct FileState {
    inode: (u64, u64),
    provider: String,
    offset: u64,
    session: String,
    previous: Tokens,
    gemini_messages: BTreeMap<String, Record>,
    mtime: (i64, i64),
}
impl FileState {
    fn new(provider: &str, path: &Path, m: &fs::Metadata) -> Self {
        Self {
            inode: (m.dev(), m.ino()),
            provider: provider.into(),
            offset: 0,
            session: path.to_string_lossy().into(),
            previous: Tokens::default(),
            gemini_messages: BTreeMap::new(),
            mtime: (0, 0),
        }
    }
}
fn gemini_message(data: &Value, records: &mut BTreeMap<String, Record>) {
    if data["type"] != "gemini" || !data["tokens"].is_object() {
        return;
    }
    let Some(id) = data["id"].as_str().filter(|s| !s.is_empty()) else {
        return;
    };
    let Some(ts) = timestamp(&data["timestamp"]) else {
        return;
    };
    let t = &data["tokens"];
    records.insert(
        id.into(),
        Record {
            provider: "gemini".into(),
            timestamp: ts,
            tokens: Tokens {
                input: number(&t["input"]).saturating_add(number(&t["tool"])),
                output: number(&t["output"]).saturating_add(number(&t["thoughts"])),
                cache: number(&t["cached"]),
            },
        },
    );
}
/// Một bước model trong transcript của Antigravity (agy CLI / IDE).
/// `input_tokens` không gồm cache, nên cộng `cache_read_tokens` vào để input
/// cùng quy ước với Claude/Codex/Gemini CLI (cache nằm trong input).
fn agy_step(data: &Value, session: &str, records: &mut BTreeMap<String, Record>) {
    if data["source"] != "MODEL"
        || ["input_tokens", "output_tokens"]
            .iter()
            .all(|k| data[k].is_null())
    {
        return;
    }
    let (Some(step), Some(ts)) = (data["step_index"].as_u64(), timestamp(&data["created_at"]))
    else {
        return;
    };
    let cache = number(&data["cache_read_tokens"]);
    records.insert(
        format!("agy:{session}:{step}"),
        Record {
            provider: "gemini".into(),
            timestamp: ts,
            tokens: Tokens {
                input: number(&data["input_tokens"]).saturating_add(cache),
                output: number(&data["output_tokens"]),
                cache,
            },
        },
    );
}
fn gemini_messages(data: &Value, records: &mut BTreeMap<String, Record>) {
    if let Some(messages) = data.as_array() {
        for m in messages {
            gemini_message(m, records);
        }
    }
}
pub struct LogCollector {
    paths: Paths,
    files: BTreeMap<PathBuf, FileState>,
    records: BTreeMap<String, Record>,
    limits: BTreeMap<String, Limits>,
    last_event: BTreeMap<String, f64>,
}
impl LogCollector {
    pub fn new(paths: Paths) -> Self {
        Self {
            paths,
            files: BTreeMap::new(),
            records: BTreeMap::new(),
            limits: BTreeMap::new(),
            last_event: BTreeMap::new(),
        }
    }
    fn event(&mut self, provider: &str, d: &Value, f: &mut FileState) {
        if provider == "gemini" {
            if d.get("step_index").is_some() {
                agy_step(d, &f.session, &mut f.gemini_messages);
                return;
            }
            gemini_message(d, &mut f.gemini_messages);
            gemini_messages(
                &d.get("$set").unwrap_or(d)["messages"],
                &mut f.gemini_messages,
            );
            return;
        }
        let p = &d["payload"];
        if provider == "codex" && d["type"] == "session_meta" {
            if let Some(s) = p["id"].as_str() {
                f.session = s.into();
            }
            return;
        }
        let Some(ts) = timestamp(&d["timestamp"]) else {
            return;
        };
        if provider == "codex" {
            if d["type"] != "event_msg" || p["type"] != "token_count" {
                return;
            }
            let rate = &p["rate_limits"];
            if rate.is_object()
                && (rate["limit_id"].is_null() || rate["limit_id"] == "codex")
                && self
                    .limits
                    .get(provider)
                    .is_none_or(|l| ts >= l.observed_at)
            {
                self.limits.insert(
                    provider.into(),
                    Limits {
                        observed_at: ts,
                        source: "Log Codex · token_count".into(),
                        primary: Window::from_value(&rate["primary"], "used_percent"),
                        secondary: Window::from_value(&rate["secondary"], "used_percent"),
                        primary_minutes: rate["primary"]["window_minutes"].as_f64(),
                        secondary_minutes: rate["secondary"]["window_minutes"].as_f64(),
                    },
                );
            }
            let t = &p["info"]["total_token_usage"];
            if !t.is_object() {
                return;
            }
            let values = Tokens {
                input: number(&t["input_tokens"]),
                cache: number(&t["cached_input_tokens"]),
                output: number(&t["output_tokens"]),
            };
            let zero = Tokens::default();
            let delta = values.delta(if values.input < f.previous.input {
                &zero
            } else {
                &f.previous
            });
            let key = format!(
                "codex:{}:{ts}:{}:{}:{}",
                f.session, values.input, values.cache, values.output
            );
            f.previous = values;
            self.records.entry(key).or_insert(Record {
                provider: provider.into(),
                timestamp: ts,
                tokens: delta,
            });
        } else {
            let msg = &d["message"];
            let u = &msg["usage"];
            if d["type"] != "assistant" || !u.is_object() {
                return;
            }
            let Some(id) = msg["id"].as_str().filter(|s| !s.is_empty()) else {
                return;
            };
            let tokens = Tokens {
                input: number(&u["input_tokens"])
                    .saturating_add(number(&u["cache_read_input_tokens"]))
                    .saturating_add(number(&u["cache_creation_input_tokens"])),
                cache: number(&u["cache_read_input_tokens"]),
                output: number(&u["output_tokens"]),
            };
            let r = self
                .records
                .entry(format!("claude:{id}"))
                .or_insert(Record {
                    provider: provider.into(),
                    timestamp: ts,
                    tokens: Tokens::default(),
                });
            r.timestamp = ts.min(r.timestamp);
            r.tokens.merge_max(&tokens);
        }
        self.last_event
            .entry(provider.into())
            .and_modify(|t| *t = t.max(ts))
            .or_insert(ts);
    }
    fn discover(&self, errors: &mut Vec<String>) -> Vec<(String, PathBuf)> {
        let mut paths: Vec<(String, PathBuf)> = Vec::new();
        for (provider, root) in [
            ("codex", self.paths.codex.join("sessions")),
            ("codex", self.paths.codex.join("archived_sessions")),
            ("claude", self.paths.claude.join("projects")),
            ("gemini", self.paths.gemini.join("tmp")),
            // agy CLI và Antigravity IDE: brain/<id>/.system_generated/logs/transcript.jsonl
            ("gemini", self.paths.gemini.join("antigravity-cli/brain")),
            ("gemini", self.paths.gemini.join("antigravity/brain")),
        ] {
            if !root.exists() {
                continue;
            }
            let agy = root.ends_with("brain");
            let start = paths.len();
            let walker = WalkDir::new(&root).sort_by_file_name();
            let walker = if agy { walker.max_depth(4) } else { walker };
            for entry in walker {
                let e = match entry {
                    Ok(e) => e,
                    Err(_) => {
                        errors.push(format!("Không đọc được thư mục log {provider}"));
                        continue;
                    }
                };
                if !e.file_type().is_file() {
                    continue;
                }
                let p = e.path();
                let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
                if agy {
                    // Chỉ transcript.jsonl; transcript_full và chunks/ là bản sao cùng dữ liệu.
                    let parts: Vec<_> = p.strip_prefix(&root).unwrap_or(p).components().collect();
                    if parts.len() != 4
                        || parts[1].as_os_str() != ".system_generated"
                        || parts[2].as_os_str() != "logs"
                        || parts[3].as_os_str() != "transcript.jsonl"
                    {
                        continue;
                    }
                } else if provider == "gemini" {
                    let parts: Vec<_> = p.strip_prefix(&root).unwrap_or(p).components().collect();
                    if parts.len() < 3
                        || parts[1].as_os_str() != "chats"
                        || !["json", "jsonl"].contains(&ext)
                        || (parts.len() == 3
                            && !e.file_name().to_string_lossy().starts_with("session-"))
                    {
                        continue;
                    }
                } else if ext != "jsonl" {
                    continue;
                }
                paths.push((provider.into(), p.into()));
            }
            paths[start..].sort_by(|a, b| a.1.cmp(&b.1));
        }
        paths
    }
    pub fn scan(&mut self, now: f64) -> Scan {
        let mut result = Scan {
            scanned_at: now,
            ..Scan::default()
        };
        let paths = self.discover(&mut result.errors);
        let found: BTreeSet<_> = paths.iter().map(|(_, p)| p).collect();
        let mut rebuild = self
            .files
            .iter()
            .any(|(p, f)| !found.contains(p) && f.provider != "gemini");
        self.files
            .retain(|p, f| f.provider != "gemini" || found.contains(p));
        for (provider, path) in &paths {
            if let Ok(m) = fs::metadata(path)
                && let Some(f) = self.files.get(path)
                && (f.inode != (m.dev(), m.ino()) || m.len() < f.offset)
            {
                if provider == "gemini" {
                    self.files.remove(path);
                } else {
                    rebuild = true;
                }
            }
        }
        if rebuild {
            self.files.clear();
            self.records.clear();
            self.limits.clear();
            self.last_event.clear();
        }
        for (provider, path) in &paths {
            let read = || -> anyhow::Result<(fs::Metadata, File)> {
                Ok((fs::metadata(path)?, File::open(path)?))
            };
            let (m, mut stream) = match read() {
                Ok(r) => r,
                Err(_) => {
                    result
                        .errors
                        .push(format!("Không đọc được một file log {provider}"));
                    continue;
                }
            };
            let mut f = self
                .files
                .remove(path)
                .unwrap_or_else(|| FileState::new(provider, path, &m));
            if path.extension().is_some_and(|e| e == "json") {
                if f.mtime != (m.mtime(), m.mtime_nsec()) || f.offset != m.len() {
                    match serde_json::from_reader::<_, Value>(&mut stream) {
                        Ok(v) if v["messages"].is_array() => {
                            let mut messages = BTreeMap::new();
                            gemini_messages(&v["messages"], &mut messages);
                            f.gemini_messages = messages;
                            f.offset = m.len();
                            f.mtime = (m.mtime(), m.mtime_nsec());
                        }
                        _ => result
                            .errors
                            .push("Chưa đọc được phiên JSON của Gemini CLI".into()),
                    }
                }
            } else if m.len() != f.offset {
                let read = || -> anyhow::Result<()> {
                    stream.seek(SeekFrom::Start(f.offset))?;
                    let mut reader = BufReader::new(stream);
                    let mut line = Vec::new();
                    loop {
                        line.clear();
                        let n = reader.read_until(b'\n', &mut line)?;
                        if n == 0 || line.last() != Some(&b'\n') {
                            break;
                        }
                        f.offset += n as u64;
                        match serde_json::from_slice::<Value>(&line) {
                            Ok(v) if v.is_object() => self.event(provider, &v, &mut f),
                            Ok(_) => (),
                            Err(_) => result
                                .errors
                                .push(format!("Bỏ qua một dòng log {provider} không hợp lệ")),
                        }
                    }
                    Ok(())
                };
                if read().is_err() {
                    result
                        .errors
                        .push(format!("Không đọc được một file log {provider}"));
                }
            }
            self.files.insert(path.clone(), f);
        }
        let mut gemini = BTreeMap::new();
        for f in self.files.values().filter(|f| f.provider == "gemini") {
            gemini.extend(f.gemini_messages.clone());
        }
        let today = local_time(now).map(|t| t.date_naive());
        for r in self.records.values().chain(gemini.values()) {
            let d = result.providers.get_mut(&r.provider).unwrap();
            d.last_event = Some(d.last_event.unwrap_or(0.).max(r.timestamp));
            if local_time(r.timestamp).map(|t| t.date_naive()) == today {
                d.tokens_today.add(&r.tokens);
            }
        }
        for (provider, limits) in &self.limits {
            result.providers.get_mut(provider).unwrap().limits = Some(limits.clone());
        }
        for (provider, time) in &self.last_event {
            result.providers.get_mut(provider).unwrap().last_event = Some(*time);
        }
        match read_json(&self.paths.state.join("claude-limits.json")) {
            Ok(v) => {
                result.providers.get_mut("claude").unwrap().limits = Limits::claude_snapshot(&v)
            }
            Err(_) if self.paths.state.join("claude-limits.json").exists() => result
                .errors
                .push("Không đọc được snapshot hạn mức Claude".into()),
            _ => (),
        }
        result.files = self.files.len();
        result.errors.sort();
        result.errors.dedup();
        result
    }
}
