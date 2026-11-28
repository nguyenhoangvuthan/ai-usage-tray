use super::Poll;
use crate::{
    model::{Limits, now, timestamp},
    paths::{Paths, atomic_json, read_json},
};
use anyhow::{Result, ensure};
use reqwest::blocking::Client;
use serde_json::{Value, json};
use std::{
    error::Error,
    fs::{self, File},
    net::ToSocketAddrs,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    thread,
    time::{Duration, SystemTime},
};
pub const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
pub const TOKEN_URL: &str = "https://platform.claude.com/v1/oauth/token";
const CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const POLL_INTERVAL: f64 = 60.;

// Never retain an HTTP body, request or bearer in an error displayed to the user.
#[derive(Debug)]
pub struct HttpFailure {
    pub status: u16,
    pub retry_after: Option<String>,
}
impl std::fmt::Display for HttpFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Claude HTTP {}", self.status)
    }
}
impl Error for HttpFailure {}
pub trait Transport: Send {
    fn usage(&self, token: &str) -> Result<Value>;
    fn refresh(&self, payload: &Value) -> Result<Value>;
}
pub struct HttpTransport {
    client: Client,
}
impl HttpTransport {
    pub fn new() -> Result<Self> {
        Ok(Self {
            client: Self::builder().build()?,
        })
    }
    fn builder() -> reqwest::blocking::ClientBuilder {
        Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(4))
            .timeout(Duration::from_secs(8))
            .user_agent(concat!("ai-usage-tray/", env!("CARGO_PKG_VERSION")))
    }
    fn send(
        client: &Client,
        url: &str,
        token: Option<&str>,
        body: Option<&Value>,
    ) -> std::result::Result<reqwest::blocking::Response, reqwest::Error> {
        let request = if let Some(body) = body {
            client.post(url).json(body)
        } else {
            client
                .get(url)
                .bearer_auth(token.unwrap_or(""))
                .header("anthropic-beta", "oauth-2025-04-20")
        };
        request.header("Accept", "application/json").send()
    }
    fn can_fallback(error: &reqwest::Error) -> bool {
        // Only connection establishment can be retried: never replay a submitted refresh.
        if !error.is_connect() {
            return false;
        }
        let mut source: Option<&(dyn Error + 'static)> = Some(error);
        while let Some(e) = source {
            let reason = e.to_string().to_lowercase();
            if reason.contains("certificate")
                || reason.contains("certvalid")
                || reason.contains("unknownissuer")
            {
                return false;
            }
            source = e.source();
        }
        !["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"]
            .iter()
            .any(|k| std::env::var_os(k).is_some_and(|s| !s.is_empty()))
    }
    fn request(&self, url: &str, token: Option<&str>, body: Option<&Value>) -> Result<Value> {
        let mut response = Self::send(&self.client, url, token, body);
        if response.as_ref().is_err_and(Self::can_fallback) {
            let host = reqwest::Url::parse(url)?
                .host_str()
                .unwrap_or_default()
                .to_owned();
            if let Ok(addresses) = (host.as_str(), 443).to_socket_addrs() {
                // Keep the URL hostname for SNI/certificate checks, only override DNS.
                for address in addresses.take(3) {
                    let client = Self::builder().no_proxy().resolve(&host, address).build()?;
                    response = Self::send(&client, url, token, body);
                    if !response.as_ref().is_err_and(Self::can_fallback) {
                        break;
                    }
                }
            }
        }
        let response =
            response.map_err(|_| anyhow::anyhow!("Không kết nối được máy chủ Claude"))?;
        if !response.status().is_success() {
            return Err(HttpFailure {
                status: response.status().as_u16(),
                retry_after: response
                    .headers()
                    .get("Retry-After")
                    .and_then(|h| h.to_str().ok())
                    .map(str::to_owned),
            }
            .into());
        }
        // Bound input without retaining response metadata in errors.
        use std::io::Read;
        let mut bytes = Vec::new();
        response
            .take(1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| anyhow::anyhow!("Không đọc được quota Claude"))?;
        ensure!(bytes.len() <= 1024 * 1024, "Phản hồi Claude quá lớn");
        serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("Phản hồi Claude không hợp lệ"))
    }
}
impl Transport for HttpTransport {
    fn usage(&self, token: &str) -> Result<Value> {
        self.request(USAGE_URL, Some(token), None)
    }
    fn refresh(&self, payload: &Value) -> Result<Value> {
        self.request(TOKEN_URL, None, Some(payload))
    }
}
struct HeldLock {
    path: PathBuf,
    file: File,
}
impl HeldLock {
    fn owns(&self) -> bool {
        self.path
            .metadata()
            .ok()
            .zip(self.file.metadata().ok())
            .is_some_and(|(a, b)| a.dev() == b.dev() && a.ino() == b.ino())
    }
}
pub struct RefreshLock {
    held: Arc<Vec<HeldLock>>,
    stop: Option<mpsc::Sender<()>>,
    heartbeat: Option<thread::JoinHandle<()>>,
}
impl RefreshLock {
    pub fn acquire(home: &Path) -> Result<Self> {
        let mut lock = Self {
            held: Arc::new(Vec::new()),
            stop: None,
            heartbeat: None,
        };
        let legacy = PathBuf::from(format!("{}.lock", home.canonicalize()?.display()));
        for path in [home.join(".oauth_refresh.lock"), legacy] {
            let mkdir = || fs::DirBuilder::new().mode(0o700).create(&path);
            if let Err(e) = mkdir() {
                if e.kind() != std::io::ErrorKind::AlreadyExists {
                    return Err(e.into());
                }
                let previous = path.metadata()?;
                ensure!(
                    SystemTime::now()
                        .duration_since(previous.modified()?)
                        .unwrap_or_default()
                        > Duration::from_secs(60),
                    "Claude đang gia hạn đăng nhập"
                );
                let current = path.metadata()?;
                ensure!(
                    previous.ino() == current.ino()
                        && previous.dev() == current.dev()
                        && previous.mtime() == current.mtime()
                        && previous.mtime_nsec() == current.mtime_nsec(),
                    "Lock gia hạn thay đổi"
                );
                fs::remove_dir(&path)?;
                mkdir()?;
            }
            let file = match File::open(&path) {
                Ok(f) => f,
                Err(e) => {
                    let _ = fs::remove_dir(&path);
                    return Err(e.into());
                }
            };
            Arc::get_mut(&mut lock.held)
                .unwrap()
                .push(HeldLock { path, file });
        }
        let (tx, rx) = mpsc::channel();
        let held = lock.held.clone();
        lock.stop = Some(tx);
        lock.heartbeat = Some(thread::spawn(move || {
            while matches!(
                rx.recv_timeout(Duration::from_secs(5)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                if !held.iter().all(HeldLock::owns) {
                    break;
                }
                for h in held.iter() {
                    if h.file.set_modified(SystemTime::now()).is_err() {
                        return;
                    }
                }
            }
        }));
        Ok(lock)
    }
    pub fn owns(&self) -> bool {
        self.held.iter().all(HeldLock::owns)
    }
}
impl Drop for RefreshLock {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(thread) = self.heartbeat.take() {
            let _ = thread.join();
        }
        for h in self.held.iter().rev() {
            if h.owns() {
                let _ = fs::remove_dir(&h.path);
            }
        }
    }
}
fn oauth(home: &Path) -> Result<Value> {
    let v = read_json(&home.join(".credentials.json"))?;
    Ok(v.get("claudeAiOauth")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or(json!({})))
}
fn same_tokens(a: &Value, b: &Value) -> bool {
    a["accessToken"] == b["accessToken"] && a["refreshToken"] == b["refreshToken"]
}
pub fn refresh_oauth(
    home: &Path,
    transport: &dyn Transport,
    failed: &Value,
    time: f64,
) -> Result<Value> {
    let lock = RefreshLock::acquire(home)?;
    let current = oauth(home)?;
    if !same_tokens(&current, failed) {
        return Ok(current);
    }
    let refresh = current["refreshToken"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("Thiếu refresh token"))?;
    let mut payload = json!({"grant_type": "refresh_token", "refresh_token": refresh, "client_id": current["clientId"].as_str().filter(|s| !s.is_empty()).unwrap_or(CLIENT_ID)});
    if let Some(scopes) = current["scopes"].as_array().filter(|s| !s.is_empty()) {
        payload["scope"] = scopes
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" ")
            .into();
    }
    ensure!(lock.owns(), "Lock gia hạn đã được thay thế");
    let data = transport.refresh(&payload)?;
    let access = data["access_token"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("Thiếu access token mới"))?;
    let refresh = data
        .get("refresh_token")
        .unwrap_or(&current["refreshToken"])
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("Refresh token không hợp lệ"))?;
    let expires = data["expires_in"]
        .as_f64()
        .filter(|n| *n > 0.)
        .ok_or_else(|| anyhow::anyhow!("Hạn đăng nhập không hợp lệ"))?;
    let path = home.join(".credentials.json");
    let mut credential = read_json(&path)?;
    ensure!(credential.is_object(), "Credential không hợp lệ");
    let latest = &credential["claudeAiOauth"];
    if !same_tokens(latest, &current) {
        return Ok(latest.clone());
    }
    // Preserve metadata from the latest reread, including changes made during refresh.
    let mut updated = latest.as_object().cloned().unwrap_or_default();
    updated.insert("accessToken".into(), access.into());
    updated.insert("refreshToken".into(), refresh.into());
    updated.insert("expiresAt".into(), json!((time + expires) * 1000.));
    if let Some(scopes) = data["scope"].as_str() {
        updated.insert(
            "scopes".into(),
            json!(scopes.split_whitespace().collect::<Vec<_>>()),
        );
    }
    credential["claudeAiOauth"] = Value::Object(updated);
    atomic_json(&path, &credential)?;
    Ok(credential["claudeAiOauth"].clone())
}
pub fn normalize(data: &Value, observed: f64) -> Result<Value> {
    ensure!(
        data.is_object() && (data.get("five_hour").is_some() || data.get("seven_day").is_some()),
        "Không có trường quota"
    );
    let mut rates = json!({});
    for key in ["five_hour", "seven_day"] {
        let w = &data[key];
        if w.is_null() {
            rates[key] = Value::Null;
            continue;
        }
        let p = w["utilization"]
            .as_f64()
            .filter(|p| *p >= 0.)
            .ok_or_else(|| anyhow::anyhow!("Quota không hợp lệ"))?;
        let reset = timestamp(&w["resets_at"]);
        ensure!(
            w["resets_at"].is_null() || reset.is_some(),
            "Thời điểm reset không hợp lệ"
        );
        rates[key] = json!({"used_percentage": p, "resets_at": reset});
    }
    Ok(json!({"observed_at": observed, "rate_limits": rates, "source": "Claude · quota trực tiếp"}))
}
pub struct ClaudeClient {
    home: PathBuf,
    cache: PathBuf,
    retry: PathBuf,
    pub transport: Box<dyn Transport>,
    pub state: Poll,
    pub next_poll: f64,
    failures: u32,
}
impl ClaudeClient {
    pub fn new(paths: &Paths) -> Result<Self> {
        Ok(Self::with_transport(paths, Box::new(HttpTransport::new()?)))
    }
    pub fn with_transport(paths: &Paths, transport: Box<dyn Transport>) -> Self {
        let cache = paths.state.join("claude-api-limits.json");
        let retry = paths.state.join("claude-api-retry.json");
        let snapshot = read_json(&cache)
            .ok()
            .and_then(|v| Limits::claude_snapshot(&v));
        let mut next_poll = snapshot
            .as_ref()
            .map_or(0., |l| l.observed_at + POLL_INTERVAL);
        let mut error = None;
        if let Some(deadline) = read_json(&retry).ok().and_then(|v| v["next_poll"].as_f64()) {
            next_poll = next_poll.max(deadline);
            if deadline > now() {
                error = Some("Claude HTTP 429; đang chờ hết thời gian giới hạn máy chủ.".into());
            }
        }
        Self {
            home: paths.claude.clone(),
            cache,
            retry,
            transport,
            state: Poll { snapshot, error },
            next_poll,
            failures: 0,
        }
    }
    fn fetch(&self, time: f64) -> Result<Value> {
        let mut auth = oauth(&self.home)?;
        let mut refreshed = false;
        if auth["refreshToken"].as_str().is_some_and(|s| !s.is_empty())
            && let Some(expires) = auth["expiresAt"].as_f64()
            && expires / 1000. <= time + 300.
        {
            refreshed = true;
            match refresh_oauth(&self.home, self.transport.as_ref(), &auth, time) {
                Ok(v) => auth = v,
                Err(e)
                    if expires / 1000. <= time
                        || auth["accessToken"].as_str().is_none_or(str::is_empty)
                        || e.downcast_ref::<HttpFailure>()
                            .is_some_and(|h| h.status == 429) =>
                {
                    return Err(e);
                }
                Err(_) => (), // Early renewal can fail while the existing bearer still works.
            }
        }
        let token = auth["accessToken"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("Chưa đăng nhập Claude"))?;
        match self.transport.usage(token) {
            Err(e)
                if e.downcast_ref::<HttpFailure>()
                    .is_some_and(|h| h.status == 401)
                    && !refreshed
                    && auth["refreshToken"].as_str().is_some_and(|s| !s.is_empty()) =>
            {
                let auth = refresh_oauth(&self.home, self.transport.as_ref(), &auth, time)?;
                self.transport
                    .usage(auth["accessToken"].as_str().unwrap_or(""))
            }
            v => v,
        }
    }
    pub fn poll(&mut self) -> Poll {
        self.poll_impl(now(), true)
    }
    pub fn poll_with_status_line(&mut self, status_line: Option<&Limits>) -> Poll {
        let time = now();
        let Some(local) = status_line
            .filter(|l| l.observed_at <= time && (l.primary.is_some() || l.secondary.is_some()))
        else {
            return self.poll();
        };
        let newer_than = |api: &Limits| local.observed_at >= api.observed_at;
        if local.primary.is_some()
            && local.secondary.is_some()
            && time - local.observed_at < POLL_INTERVAL
            && self.state.snapshot.as_ref().is_none_or(newer_than)
        {
            return Poll {
                snapshot: Some(local.clone()),
                error: None,
            };
        }
        let mut reply = self.poll();
        if reply.snapshot.as_ref().is_none_or(|api| {
            newer_than(api)
                && (local.primary.is_some() || api.primary.is_none())
                && (local.secondary.is_some() || api.secondary.is_none())
        }) {
            reply.snapshot = Some(local.clone());
        }
        reply
    }
    pub fn poll_at(&mut self, time: f64) -> Poll {
        self.poll_impl(time, false)
    }
    fn poll_impl(&mut self, time: f64, live: bool) -> Poll {
        if time < self.next_poll {
            return self.state.clone();
        }
        match self
            .fetch(time)
            .and_then(|v| normalize(&v, if live { now() } else { time }))
        {
            Ok(v) => {
                self.state.snapshot = Limits::claude_snapshot(&v);
                self.state.error = None;
                self.failures = 0;
                self.next_poll = self.state.snapshot.as_ref().unwrap().observed_at + POLL_INTERVAL;
                let _ = fs::remove_file(&self.retry);
                if atomic_json(&self.cache, &v).is_err() {
                    self.state.error =
                        Some("Claude: đọc quota thành công nhưng chưa lưu được cache.".into());
                }
            }
            Err(e) => {
                self.failures = self.failures.saturating_add(1);
                let mut delay = (5 * 2u32.pow(self.failures.min(3))).min(30) as f64;
                self.state.error = Some(format!(
                    "Claude: chưa cập nhật được quota; kiểm tra `claude auth login`; thử lại sau {delay} giây."
                ));
                if let Some(h) = e.downcast_ref::<HttpFailure>() {
                    delay = (60 * 2u32.pow(self.failures.saturating_sub(1).min(4))).min(900) as f64;
                    if h.status >= 500 {
                        delay = (5 * 2u32.pow(self.failures.min(3))).min(30) as f64;
                    }
                    if [400, 401, 403].contains(&h.status) {
                        delay = 60.;
                    }
                    if h.status == 429
                        && let Some(retry) = &h.retry_after
                    {
                        let seconds =
                            retry
                                .parse::<f64>()
                                .ok()
                                .filter(|n| n.is_finite())
                                .or_else(|| {
                                    httpdate::parse_http_date(retry)
                                        .ok()
                                        .and_then(|d| d.duration_since(SystemTime::UNIX_EPOCH).ok())
                                        .map(|d| d.as_secs_f64() - time)
                                });
                        if let Some(s) = seconds {
                            delay = delay.max(s);
                        }
                    }
                    self.state.error = Some(if [400, 401, 403].contains(&h.status) {
                        format!(
                            "Claude HTTP {}: đăng nhập lại bằng `claude auth login`.",
                            h.status
                        )
                    } else {
                        format!("Claude HTTP {}; thử lại sau {delay} giây.", h.status)
                    });
                    if h.status == 429 {
                        let _ = atomic_json(&self.retry, &json!({"next_poll": time + delay}));
                    }
                }
                self.next_poll = time + delay;
            }
        }
        self.state.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };

    #[test]
    fn transport_refuses_redirect_without_replaying_authorization() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut request = Vec::new();
            let mut bytes = [0; 1024];
            while !request.windows(4).any(|s| s == b"\r\n\r\n") {
                let n = socket.read(&mut bytes).unwrap();
                if n == 0 {
                    break;
                }
                request.extend_from_slice(&bytes[..n]);
            }
            socket.write_all(b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/secret\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        });
        let transport = HttpTransport {
            client: HttpTransport::builder().no_proxy().build().unwrap(),
        };
        let e = transport
            .request(
                &format!("http://{address}/usage"),
                Some("synthetic-bearer"),
                None,
            )
            .unwrap_err();
        assert_eq!(e.downcast_ref::<HttpFailure>().unwrap().status, 302);
        assert!(!format!("{e:?}").contains("synthetic-bearer"));
        server.join().unwrap();
    }
}
