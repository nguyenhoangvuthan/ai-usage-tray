use ai_usage_tray::{
    model::{Limits, now},
    paths::{Paths, atomic_json, read_json},
    providers::{
        claude::{self, ClaudeClient, HttpFailure, RefreshLock, Transport},
        codex::{self, AppServer, CodexClient},
        gemini,
    },
};
use anyhow::Result;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    fs::{self, File},
    os::unix::fs::PermissionsExt,
    path::Path,
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime},
};
enum Reply {
    Data(Value),
    Http(u16, Option<String>),
    Network,
}
impl Reply {
    fn value(self) -> Result<Value> {
        match self {
            Self::Data(v) => Ok(v),
            Self::Http(status, retry_after) => Err(HttpFailure {
                status,
                retry_after,
            }
            .into()),
            Self::Network => anyhow::bail!("network failure"),
        }
    }
}
#[derive(Default)]
struct Calls {
    usage: AtomicUsize,
    refresh: AtomicUsize,
    tokens: Mutex<Vec<String>>,
}
struct Mock {
    usage: Mutex<VecDeque<Reply>>,
    refresh: Mutex<VecDeque<Reply>>,
    calls: Arc<Calls>,
    hook: Option<Box<dyn Fn() + Send>>,
}
impl Transport for Mock {
    fn usage(&self, token: &str) -> Result<Value> {
        self.calls.usage.fetch_add(1, Ordering::SeqCst);
        self.calls.tokens.lock().unwrap().push(token.into());
        self.usage
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected usage request")
            .value()
    }
    fn refresh(&self, payload: &Value) -> Result<Value> {
        assert_eq!(payload["grant_type"], "refresh_token");
        self.calls.refresh.fetch_add(1, Ordering::SeqCst);
        if let Some(h) = &self.hook {
            h();
        }
        self.refresh
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected refresh request")
            .value()
    }
}
fn mock(usage: Vec<Reply>, refresh: Vec<Reply>) -> (Mock, Arc<Calls>) {
    let calls = Arc::new(Calls::default());
    (
        Mock {
            usage: Mutex::new(usage.into()),
            refresh: Mutex::new(refresh.into()),
            calls: calls.clone(),
            hook: None,
        },
        calls,
    )
}
fn quota(percent: f64) -> Reply {
    Reply::Data(
        json!({"five_hour":{"utilization":percent,"resets_at":"2026-09-30T14:30:00Z"},"seven_day":{"utilization":44,"resets_at":null}}),
    )
}
fn refreshed() -> Reply {
    Reply::Data(
        json!({"access_token":"new-access","refresh_token":"new-refresh","expires_in":3600,"scope":"user:profile user:inference"}),
    )
}
fn credentials(p: &Paths, expires: Option<f64>) {
    let mut oauth = json!({"accessToken":"test-access","refreshToken":"test-refresh","subscriptionType":"max","scopes":["user:profile"]});
    if let Some(e) = expires {
        oauth["expiresAt"] = json!(e);
    }
    atomic_json(
        &p.claude.join(".credentials.json"),
        &json!({"claudeAiOauth":oauth,"otherCredential":{"keep":true}}),
    )
    .unwrap();
}
#[test]
fn claude_private_cache_poll_interval_and_server_retry_survive_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let p = Paths::isolated(tmp.path());
    credentials(&p, None);
    let (transport, calls) = mock(
        vec![quota(100.), Reply::Http(429, Some("120".into()))],
        vec![],
    );
    let mut c = ClaudeClient::with_transport(&p, Box::new(transport));
    let first = c.poll_at(100.);
    assert!(first.error.is_none());
    assert_eq!(
        first
            .snapshot
            .as_ref()
            .unwrap()
            .primary
            .as_ref()
            .unwrap()
            .used_percent,
        100.
    );
    c.poll_at(104.);
    assert_eq!(calls.usage.load(Ordering::SeqCst), 1);
    let stale = c.poll_at(160.);
    assert_eq!(first.snapshot, stale.snapshot);
    assert!(stale.error.unwrap().contains("429"));
    assert_eq!(c.next_poll, 280.);
    c.poll_at(279.);
    assert_eq!(calls.usage.load(Ordering::SeqCst), 2);
    let cache = p.state.join("claude-api-limits.json");
    assert_eq!(
        fs::metadata(&cache).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(!fs::read_to_string(&cache).unwrap().contains("test-access"));
    let (transport, calls) = mock(vec![quota(0.)], vec![]);
    let mut c = ClaudeClient::with_transport(&p, Box::new(transport));
    c.poll_at(279.);
    assert_eq!(calls.usage.load(Ordering::SeqCst), 0);
    assert!(c.poll_at(280.).error.is_none());
    assert!(!p.state.join("claude-api-retry.json").exists());
}
#[test]
fn claude_prefers_recent_status_line_and_keeps_the_api_retry_deadline() {
    let tmp = tempfile::tempdir().unwrap();
    let p = Paths::isolated(tmp.path());
    credentials(&p, None);
    let (transport, calls) = mock(
        vec![quota(20.), Reply::Http(429, Some("300".into()))],
        vec![],
    );
    let mut c = ClaudeClient::with_transport(&p, Box::new(transport));
    let time = now();
    let api = c.poll_at(time - 180.).snapshot.unwrap();
    let mut local = Limits::claude_snapshot(&json!({
        "observed_at": time,
        "rate_limits": {"five_hour":{"used_percentage":21}, "seven_day":{"used_percentage":62}}
    }))
    .unwrap();

    let fresh = c.poll_with_status_line(Some(&local));
    assert_eq!(fresh.snapshot.as_ref(), Some(&local));
    assert!(fresh.error.is_none());
    assert_eq!(calls.usage.load(Ordering::SeqCst), 1);

    local.observed_at = time - 100.;
    let stale = c.poll_with_status_line(Some(&local));
    assert_eq!(stale.snapshot.as_ref(), Some(&local));
    assert!(stale.error.unwrap().contains("429"));
    let deadline = c.next_poll;

    local.observed_at = time;
    let updated = c.poll_with_status_line(Some(&local));
    assert_eq!(updated.snapshot.as_ref(), Some(&local));
    assert!(updated.error.is_none());
    assert_eq!(c.next_poll, deadline);
    local.secondary = None;
    let partial = c.poll_with_status_line(Some(&local));
    assert_eq!(partial.snapshot.as_ref(), Some(&api));
    assert!(partial.error.unwrap().contains("429"));
    assert_eq!(calls.usage.load(Ordering::SeqCst), 2);
}
#[test]
fn claude_refresh_expired_credentials_and_preserve_metadata() {
    let tmp = tempfile::tempdir().unwrap();
    let p = Paths::isolated(tmp.path());
    credentials(&p, Some(1000.));
    let (transport, calls) = mock(vec![quota(42.)], vec![refreshed()]);
    let mut c = ClaudeClient::with_transport(&p, Box::new(transport));
    assert!(c.poll_at(100.).error.is_none());
    let v = read_json(&p.claude.join(".credentials.json")).unwrap();
    assert_eq!(v["claudeAiOauth"]["accessToken"], "new-access");
    assert_eq!(v["claudeAiOauth"]["expiresAt"], 3700000.);
    assert_eq!(v["claudeAiOauth"]["subscriptionType"], "max");
    assert_eq!(v["otherCredential"]["keep"], true);
    assert_eq!(calls.tokens.lock().unwrap().as_slice(), ["new-access"]);
    assert_eq!(calls.refresh.load(Ordering::SeqCst), 1);
    assert!(!p.claude.join(".oauth_refresh.lock").exists());
}
#[test]
fn claude_401_refreshes_once_and_second_401_stops() {
    for second_ok in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let p = Paths::isolated(tmp.path());
        credentials(&p, None);
        let (transport, calls) = mock(
            vec![
                Reply::Http(401, None),
                if second_ok {
                    quota(0.)
                } else {
                    Reply::Http(401, None)
                },
            ],
            vec![refreshed()],
        );
        let mut c = ClaudeClient::with_transport(&p, Box::new(transport));
        let v = c.poll_at(100.);
        assert_eq!(v.error.is_none(), second_ok);
        assert_eq!(calls.refresh.load(Ordering::SeqCst), 1);
        assert_eq!(calls.usage.load(Ordering::SeqCst), 2);
    }
}
#[test]
fn malformed_refresh_never_overwrites_credentials_or_returns_zero() {
    for reply in [
        Reply::Data(json!({"access_token":"new","expires_in":true})),
        Reply::Http(403, None),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let p = Paths::isolated(tmp.path());
        credentials(&p, Some(1000.));
        let original = fs::read(p.claude.join(".credentials.json")).unwrap();
        let (transport, calls) = mock(vec![], vec![reply]);
        let mut c = ClaudeClient::with_transport(&p, Box::new(transport));
        let v = c.poll_at(100.);
        assert!(v.error.is_some());
        assert!(v.snapshot.is_none());
        assert_eq!(calls.usage.load(Ordering::SeqCst), 0);
        assert_eq!(
            fs::read(p.claude.join(".credentials.json")).unwrap(),
            original
        );
    }
}
#[test]
fn early_refresh_failure_still_uses_valid_bearer_except_429() {
    for limited in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let p = Paths::isolated(tmp.path());
        credentials(&p, Some(150000.));
        let (transport, calls) = mock(
            if limited { vec![] } else { vec![quota(42.)] },
            vec![if limited {
                Reply::Http(429, Some("120".into()))
            } else {
                Reply::Network
            }],
        );
        let mut c = ClaudeClient::with_transport(&p, Box::new(transport));
        let v = c.poll_at(100.);
        assert_eq!(v.error.is_some(), limited);
        assert_eq!(calls.usage.load(Ordering::SeqCst), usize::from(!limited));
    }
}
#[test]
fn account_change_during_refresh_is_preserved_and_used() {
    let tmp = tempfile::tempdir().unwrap();
    let p = Paths::isolated(tmp.path());
    credentials(&p, Some(1000.));
    let (mut transport, calls) = mock(vec![quota(42.)], vec![refreshed()]);
    let path = p.claude.join(".credentials.json");
    transport.hook = Some(Box::new(move || {
        atomic_json(&path,&json!({"claudeAiOauth":{"accessToken":"new-account","refreshToken":"other"},"keep":"metadata"})).unwrap()
    }));
    let mut c = ClaudeClient::with_transport(&p, Box::new(transport));
    assert!(c.poll_at(100.).error.is_none());
    assert_eq!(calls.tokens.lock().unwrap().as_slice(), ["new-account"]);
    assert_eq!(
        read_json(&p.claude.join(".credentials.json")).unwrap()["keep"],
        "metadata"
    );
}
#[test]
fn metadata_change_during_refresh_is_preserved_with_rotated_tokens() {
    let tmp = tempfile::tempdir().unwrap();
    let p = Paths::isolated(tmp.path());
    credentials(&p, Some(1000.));
    let (mut transport, _) = mock(vec![quota(42.)], vec![refreshed()]);
    let path = p.claude.join(".credentials.json");
    transport.hook = Some(Box::new(move || {
        let mut v = read_json(&path).unwrap();
        v["claudeAiOauth"]["newMetadata"] = json!(true);
        atomic_json(&path, &v).unwrap();
    }));
    let mut c = ClaudeClient::with_transport(&p, Box::new(transport));
    assert!(c.poll_at(100.).error.is_none());
    let v = read_json(&p.claude.join(".credentials.json")).unwrap();
    assert_eq!(v["claudeAiOauth"]["accessToken"], "new-access");
    assert_eq!(v["claudeAiOauth"]["newMetadata"], true);
}
#[test]
fn fresh_cli_lock_prevents_rotation_and_stale_lock_recovers() {
    let tmp = tempfile::tempdir().unwrap();
    let p = Paths::isolated(tmp.path());
    credentials(&p, Some(1000.));
    let path = p.claude.join(".oauth_refresh.lock");
    fs::create_dir(&path).unwrap();
    let (transport, calls) = mock(vec![quota(42.)], vec![refreshed()]);
    let mut c = ClaudeClient::with_transport(&p, Box::new(transport));
    assert!(c.poll_at(100.).error.is_some());
    assert_eq!(calls.refresh.load(Ordering::SeqCst), 0);
    File::open(&path)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(120))
        .unwrap();
    assert!(c.poll_at(140.).error.is_none());
    assert_eq!(calls.refresh.load(Ordering::SeqCst), 1);
    assert!(!path.exists());
}
#[test]
fn lock_drops_only_its_own_inodes_and_releases_partial_acquisition() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("claude");
    fs::create_dir(&home).unwrap();
    let lock = RefreshLock::acquire(&home).unwrap();
    let path = home.join(".oauth_refresh.lock");
    fs::rename(&path, home.join("old.lock")).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(!lock.owns());
    drop(lock);
    assert!(path.exists());
    fs::remove_dir(&path).unwrap();
    let legacy = tmp.path().join("claude.lock");
    fs::create_dir(&legacy).unwrap();
    assert!(RefreshLock::acquire(&home).is_err());
    assert!(!path.exists());
    assert!(legacy.exists());
}
#[test]
fn network_server_outage_backoff_and_relogin_recovery_keep_snapshot() {
    let tmp = tempfile::tempdir().unwrap();
    let p = Paths::isolated(tmp.path());
    credentials(&p, None);
    let (transport, _) = mock(
        vec![
            quota(42.),
            Reply::Network,
            Reply::Http(503, None),
            quota(0.),
        ],
        vec![],
    );
    let mut c = ClaudeClient::with_transport(&p, Box::new(transport));
    let first = c.poll_at(100.).snapshot;
    assert_eq!(c.poll_at(160.).snapshot, first);
    assert!(c.next_poll <= 190.);
    let next = c.next_poll;
    assert_eq!(c.poll_at(next).snapshot, first);
    assert!(c.next_poll <= next + 30.);
    fs::remove_file(p.claude.join(".credentials.json")).unwrap();
    let next = c.next_poll;
    let v = c.poll_at(next);
    assert_eq!(v.snapshot, first);
    assert!(v.error.unwrap().contains("claude auth login"));
    credentials(&p, None);
    let next = c.next_poll;
    assert_eq!(
        c.poll_at(next)
            .snapshot
            .unwrap()
            .primary
            .unwrap()
            .used_percent,
        0.
    );
}
#[test]
fn normalization_rejects_invalid_data_and_keeps_unknown_windows() {
    assert!(claude::normalize(&json!({"five_hour":null,"seven_day":null}),100.).unwrap()["rate_limits"]["five_hour"].is_null());
    for bad in [json!(true), json!(-1), json!("100"), Value::Null] {
        assert!(claude::normalize(&json!({"five_hour":{"utilization":bad}}), 100.).is_err());
    }
    let v = json!({"rateLimits":{"limitId":"other"},"rateLimitsByLimitId":{"codex":{"primary":{"usedPercent":100,"windowDurationMins":10080,"resetsAt":20000},"secondary":null}}});
    let l = codex::normalize(&v, 100.).unwrap();
    assert_eq!(l.primary.unwrap().used_percent, 100.);
    assert_eq!(l.primary_minutes, Some(10080.));
    assert!(l.secondary.is_none());
    assert!(codex::normalize(&json!({"rateLimits":{"limitId":"other"}}), 100.).is_err());
    for bad in [json!(true), json!(-1), json!("100"), Value::Null] {
        assert!(
            codex::normalize(
                &json!({"rateLimits":{"primary":{"usedPercent":bad,"windowDurationMins":300}}}),
                100.
            )
            .is_err()
        );
    }
}
#[test]
fn gemini_filters_buckets_fraction_types_and_disabled_windows() {
    let payload = |fraction: Value| json!({"command":{"name":"usage","data":{"groups":[{"buckets":[{"id":"gemini-5h","remaining_fraction":fraction,"reset_time":"2026-01-01T00:00:00Z"},{"id":"gemini-weekly","remaining_fraction":0},{"id":"3p-5h","remaining_fraction":0.99}]}]}}});
    let l = gemini::normalize(&payload(json!(0.875)), 10.).unwrap();
    assert_eq!(l.primary.unwrap().used_percent, 13.);
    let l = gemini::normalize(&payload(json!(0.7342)), 10.).unwrap();
    assert_eq!(l.primary.unwrap().used_percent, 27.);
    assert_eq!(l.secondary.unwrap().used_percent, 100.);
    for bad in [json!(true), json!(1.1), json!("0"), Value::Null] {
        assert!(
            gemini::normalize(&payload(bad), 10.)
                .unwrap()
                .primary
                .is_none()
        );
    }
    let mut v = payload(json!(0.5));
    v["command"]["data"]["groups"][0]["buckets"][0]["disabled"] = json!(true);
    assert!(gemini::normalize(&v, 10.).unwrap().primary.is_none());
}
fn server(root: &Path, script: &str, timeout: Duration) -> AppServer {
    let path = root.join("server.sh");
    fs::write(&path, script).unwrap();
    let mut command = Command::new("bash");
    command.arg(path).current_dir(root);
    AppServer::with_command(command, timeout)
}
const SERVER: &str = r#"while IFS= read -r line; do
  printf '%s\n' "$line" >> requests.jsonl
  case "$line" in
    *'"method":"initialized"'*) continue;;
    *'"error":'*) continue;;
  esac
  id="${line#*\"id\":}"; id="${id%%,*}"
  printf '%s\n' '{"method":"notice"}' '{"id":"server-request","method":"unsupported"}'
  case "$line" in
    *'"method":"initialize"'*) result='{}';;
    *'"method":"account/rateLimits/read"'*) result='{"rateLimits":{"limitId":"codex","primary":{"usedPercent":100,"windowDurationMins":300,"resetsAt":20000},"secondary":null}}';;
    *) exit 2;;
  esac
  printf '{"id":'; printf '%s,"result":%s}\n' "$id" "$result"
done
"#;
#[test]
fn codex_rpc_handshake_notifications_server_requests_and_process_reuse() {
    let tmp = tempfile::tempdir().unwrap();
    let mut transport = server(tmp.path(), SERVER, Duration::from_secs(2));
    assert_eq!(
        transport.read_limits().unwrap()["rateLimits"]["primary"]["usedPercent"],
        100
    );
    let pid = transport.process_id();
    transport.read_limits().unwrap();
    assert_eq!(transport.process_id(), pid);
    transport.close();
    assert!(transport.process_id().is_none());
    let lines = fs::read_to_string(tmp.path().join("requests.jsonl")).unwrap();
    let methods: Vec<_> = lines
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|v| v["method"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(
        methods,
        [
            "initialize",
            "initialized",
            "account/rateLimits/read",
            "account/rateLimits/read"
        ]
    );
    assert!(lines.contains("-32601"));
}
#[test]
fn codex_hung_or_crashed_process_is_reaped_on_error() {
    for script in ["sleep 30\n", "exit 1\n"] {
        let tmp = tempfile::tempdir().unwrap();
        let mut transport = server(tmp.path(), script, Duration::from_millis(100));
        let start = std::time::Instant::now();
        assert!(transport.read_limits().is_err());
        assert!(transport.process_id().is_none());
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
#[test]
fn codex_client_caches_keeps_snapshot_and_honors_rpc_backoff() {
    let tmp = tempfile::tempdir().unwrap();
    let p = Paths::isolated(tmp.path());
    let mut c = CodexClient::new(&p);
    c.transport = server(tmp.path(), SERVER, Duration::from_secs(2));
    let first = c.poll_at(100.);
    assert!(first.error.is_none());
    let pid = c.transport.process_id();
    c.poll_at(104.);
    assert_eq!(c.transport.process_id(), pid);
    assert_eq!(
        fs::metadata(p.state.join("codex-api-limits.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(CodexClient::new(&p).state.snapshot, first.snapshot);
    c.transport = server(tmp.path(), "exit 1", Duration::from_secs(1));
    assert_eq!(c.poll_at(105.).snapshot, first.snapshot);
    assert!(c.next_poll <= 135.);
    let script = r#"while IFS= read -r line; do id="${line#*\"id\":}"; id="${id%%,*}"; printf '{"id":%s,"error":{"message":"HTTP 429","data":{"retryAfterSeconds":120}}}\n' "$id"; done"#;
    c.transport = server(tmp.path(), script, Duration::from_secs(1));
    c.poll_at(200.);
    assert_eq!(c.next_poll, 320.);
}
#[test]
fn gemini_cli_success_is_cached_across_restarts_and_between_polls() {
    let tmp = tempfile::tempdir().unwrap();
    let p = Paths::isolated(tmp.path());
    let mut c = gemini::GeminiClient::new(&p);
    let mut command = Command::new("sh");
    command.args(["-c",r#"printf '%s' '{"command":{"name":"usage","data":{"groups":[{"buckets":[{"id":"gemini-5h","remaining_fraction":0.6}]}]}}}'"#]);
    c.command = command;
    let t = now();
    let first = c.poll_at(t);
    assert!(first.error.is_none());
    assert_eq!(
        first
            .snapshot
            .as_ref()
            .unwrap()
            .primary
            .as_ref()
            .unwrap()
            .used_percent,
        40.
    );
    assert_eq!(
        fs::metadata(p.state.join("gemini-api-limits.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let mut reloaded = gemini::GeminiClient::new(&p);
    assert_eq!(reloaded.state.snapshot, first.snapshot);
    reloaded.command = Command::new("does-not-exist");
    assert_eq!(reloaded.poll_at(t + 59.).snapshot, first.snapshot);
    assert!(reloaded.poll_at(t + 59.).error.is_none());
    c.command = Command::new("does-not-exist");
    assert_eq!(c.poll_at(t + 5.).snapshot, first.snapshot);
    assert!(first.snapshot.unwrap().observed_at <= now());
}
#[test]
fn gemini_polls_every_minute_after_reset_and_retries_with_backoff() {
    let tmp = tempfile::tempdir().unwrap();
    let p = Paths::isolated(tmp.path());
    let mut c = gemini::GeminiClient::new(&p);
    let t = now().floor();
    let reset = chrono::DateTime::from_timestamp((t + 90.) as i64, 0)
        .unwrap()
        .to_rfc3339();
    let counter = tmp.path().join("runs");
    let payload = json!({"command":{"name":"usage","data":{"groups":[{"buckets":[{"id":"gemini-5h","remaining_fraction":0.6,"reset_time":reset}]}]}}});
    let mut command = Command::new("sh");
    command.args([
        "-c",
        &format!("echo x >> '{}'; printf '%s' '{payload}'", counter.display()),
    ]);
    c.command = command;
    let runs = || {
        fs::read_to_string(&counter)
            .map(|s| s.lines().count())
            .unwrap_or(0)
    };
    c.poll_at(t);
    assert_eq!(runs(), 1, "lần đầu luôn poll");
    c.poll_at(t + 5.);
    c.poll_at(t + 59.);
    assert_eq!(runs(), 1, "chưa đủ 60 giây thì dùng snapshot hiện tại");
    c.poll_at(t + 60.);
    assert_eq!(runs(), 2, "tự refresh mỗi 60 giây ngay cả khi rảnh");
    c.poll_at(t + 91.);
    assert_eq!(runs(), 3, "vừa qua giờ reset thì poll ngay");
    c.poll_at(t + 96.);
    assert_eq!(runs(), 3, "không poll lặp nếu server chưa đổi mốc reset");

    c.command = Command::new("does-not-exist");
    let base = t + 151.;
    let first_err = c.poll_at(base);
    assert!(first_err.error.as_deref().unwrap().contains("10 giây"));
    assert_eq!(c.next_poll, base + 10.);
    c.poll_at(base + 9.);
    let second_err = c.poll_at(base + 10.);
    assert!(second_err.error.as_deref().unwrap().contains("20 giây"));
    assert_eq!(c.next_poll, base + 30.);
    let third_err = c.poll_at(base + 30.);
    assert!(third_err.error.as_deref().unwrap().contains("30 giây"));
    assert_eq!(c.next_poll, base + 60.);
    assert!(third_err.snapshot.is_some());
}

#[test]
fn retry_after_http_date_is_respected() {
    let tmp = tempfile::tempdir().unwrap();
    let p = Paths::isolated(tmp.path());
    credentials(&p, None);
    let retry = httpdate::fmt_http_date(SystemTime::UNIX_EPOCH + Duration::from_secs(500));
    let (transport, _) = mock(vec![Reply::Http(429, Some(retry))], vec![]);
    let mut c = ClaudeClient::with_transport(&p, Box::new(transport));
    c.poll_at(100.);
    assert_eq!(c.next_poll, 500.);
}
#[test]
fn codex_oversized_response_is_rejected_and_process_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let mut transport = server(
        tmp.path(),
        "head -c 4500000 /dev/zero",
        Duration::from_secs(3),
    );
    assert!(transport.read_limits().is_err());
    assert!(transport.process_id().is_none());
}
