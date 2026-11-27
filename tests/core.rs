use ai_usage_tray::{
    alarms::ResetAlarms,
    bridge,
    config::{Config, PercentageMode},
    install,
    logs::LogCollector,
    model::{Details, Limits, Tokens, Window, now, reset_text, timestamp},
    paths::{Paths, atomic_json, read_json},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, io::Write, os::unix::fs::PermissionsExt, path::Path};
fn append(path: &Path, v: &Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    writeln!(
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap(),
        "{v}"
    )
    .unwrap();
}
fn codex(time: f64, input: u64, output: u64) -> Value {
    json!({"type":"event_msg","timestamp":time,"payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":input,"cached_input_tokens":input/2,"output_tokens":output}}}})
}
fn claude(time: f64, output: u64) -> Value {
    json!({"type":"assistant","timestamp":time,"message":{"id":"m1","usage":{"input_tokens":10,"cache_read_input_tokens":100,"cache_creation_input_tokens":20,"output_tokens":output}}})
}
fn totals(c: &mut LogCollector, p: &str, t: f64) -> Tokens {
    c.scan(t).providers[p].tokens_today.clone()
}
#[test]
fn codex_incremental_duplicate_counter_reset_and_day_boundary() {
    let tmp = tempfile::tempdir().unwrap();
    let p = Paths::isolated(tmp.path());
    let log = p.codex.join("sessions/a.jsonl");
    let t = now();
    let mut c = LogCollector::new(p);
    append(&log, &codex(t - 86400., 100, 10));
    append(&log, &codex(t, 160, 25));
    append(&log, &codex(t, 160, 25));
    assert_eq!(
        totals(&mut c, "codex", t),
        Tokens {
            input: 60,
            cache: 30,
            output: 15
        }
    );
    assert_eq!(totals(&mut c, "codex", t).input, 60);
    append(&log, &codex(t, 200, 40));
    assert_eq!(totals(&mut c, "codex", t).input, 100);
    append(&log, &codex(t, 20, 3));
    assert_eq!(totals(&mut c, "codex", t).input, 120);
    assert_eq!(totals(&mut c, "codex", t + 86400.).input, 0);
}
#[test]
fn claude_streamed_blocks_and_copied_transcript_are_deduplicated() {
    let tmp = tempfile::tempdir().unwrap();
    let p = Paths::isolated(tmp.path());
    let log = p.claude.join("projects/a.jsonl");
    let t = now();
    let mut c = LogCollector::new(p);
    for out in [20, 20, 30] {
        append(&log, &claude(t, out));
    }
    append(&log.with_file_name("copy.jsonl"), &claude(t, 20));
    assert_eq!(
        totals(&mut c, "claude", t),
        Tokens {
            input: 130,
            cache: 100,
            output: 30
        }
    );
}
#[test]
fn partial_lines_truncation_deletion_and_replacement() {
    let tmp = tempfile::tempdir().unwrap();
    let p = Paths::isolated(tmp.path());
    let log = p.codex.join("sessions/a.jsonl");
    let t = now();
    let mut c = LogCollector::new(p);
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    let line = codex(t, 100000, 10000).to_string();
    fs::write(&log, &line[..40]).unwrap();
    assert_eq!(totals(&mut c, "codex", t).input, 0);
    writeln!(
        fs::OpenOptions::new().append(true).open(&log).unwrap(),
        "{}",
        &line[40..]
    )
    .unwrap();
    assert_eq!(totals(&mut c, "codex", t).input, 100000);
    fs::write(&log, "").unwrap();
    append(&log, &codex(t, 10, 1));
    assert_eq!(totals(&mut c, "codex", t).input, 10);
    let replacement = log.with_extension("tmp");
    append(&replacement, &codex(t, 100, 10));
    fs::rename(replacement, &log).unwrap();
    assert_eq!(totals(&mut c, "codex", t).input, 100);
    fs::remove_file(&log).unwrap();
    assert_eq!(totals(&mut c, "codex", t).input, 0);
}
#[test]
fn codex_archive_session_copies_do_not_double_count() {
    let tmp = tempfile::tempdir().unwrap();
    let p = Paths::isolated(tmp.path());
    let log = p.codex.join("sessions/a.jsonl");
    let archive = p.codex.join("archived_sessions/a.jsonl");
    let t = now();
    append(
        &log,
        &json!({"type":"session_meta","payload":{"id":"same-session"}}),
    );
    append(&log, &codex(t, 100, 10));
    append(&log, &codex(t, 200, 20));
    fs::create_dir_all(archive.parent().unwrap()).unwrap();
    fs::copy(&log, &archive).unwrap();
    assert_eq!(totals(&mut LogCollector::new(p), "codex", t).input, 200);
}
#[test]
fn malformed_logs_and_latest_general_codex_bucket() {
    let tmp = tempfile::tempdir().unwrap();
    let p = Paths::isolated(tmp.path());
    let log = p.codex.join("sessions/a.jsonl");
    let t = now();
    append(&log, &json!(null));
    let mut ev = codex(t, 100, 10);
    ev["payload"]["info"] = Value::Null;
    ev["payload"]["rate_limits"] = json!({"primary":{"used_percent":42}});
    append(&log, &ev);
    ev["timestamp"] = json!(t - 86400.);
    ev["payload"]["rate_limits"]["primary"]["used_percent"] = json!(20);
    append(&log, &ev);
    ev["timestamp"] = json!(t + 1.);
    ev["payload"]["rate_limits"]["limit_id"] = json!("model-x");
    append(&log, &ev);
    writeln!(
        fs::OpenOptions::new().append(true).open(&log).unwrap(),
        "{{broken}}"
    )
    .unwrap();
    let scan = LogCollector::new(p).scan(t);
    assert!(!scan.errors.is_empty());
    assert_eq!(
        scan.providers["codex"]
            .limits
            .as_ref()
            .unwrap()
            .primary
            .as_ref()
            .unwrap()
            .used_percent,
        42.
    );
}
fn gemini_message(t: f64, id: &str) -> Value {
    json!({"id":id,"timestamp":t,"type":"gemini","tokens":{"input":20,"tool":3,"output":4,"thoughts":2,"cached":12}})
}
fn agy_step(t: f64, step: u64, input: u64, cache: u64, output: u64) -> Value {
    let at = chrono::DateTime::from_timestamp(t as i64, 0)
        .unwrap()
        .to_rfc3339();
    json!({"step_index":step,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":at,"model":"gemini","input_tokens":input,"cache_read_tokens":cache,"output_tokens":output})
}
#[test]
fn antigravity_transcripts_count_model_steps_once() {
    let tmp = tempfile::tempdir().unwrap();
    let p = Paths::isolated(tmp.path());
    let t = now();
    let logs = p
        .gemini
        .join("antigravity-cli/brain/conv-a/.system_generated/logs");
    let log = logs.join("transcript.jsonl");
    append(
        &log,
        &json!({"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-01-01T00:00:00Z","content":"hi"}),
    );
    append(&log, &agy_step(t, 1, 100, 0, 10));
    append(&log, &agy_step(t, 2, 20, 100, 5));
    append(&log, &agy_step(t - 86400., 3, 999, 999, 999));
    // Bản sao của cùng dữ liệu: không được đếm lần nữa.
    append(
        &logs.join("transcript_full.jsonl"),
        &agy_step(t, 1, 100, 0, 10),
    );
    append(
        &logs.join("chunks/transcript/00000000.jsonl"),
        &agy_step(t, 1, 100, 0, 10),
    );
    let ide = p
        .gemini
        .join("antigravity/brain/conv-b/.system_generated/logs/transcript.jsonl");
    append(&ide, &agy_step(t, 1, 7, 3, 2));
    let mut c = LogCollector::new(p);
    assert_eq!(
        totals(&mut c, "gemini", t),
        Tokens {
            input: 100 + 120 + 10,
            cache: 103,
            output: 17
        }
    );
    // Cùng step được ghi lại (ví dụ cập nhật trạng thái) thì thay thế, không cộng dồn.
    append(&log, &agy_step(t, 2, 20, 100, 8));
    assert_eq!(totals(&mut c, "gemini", t).output, 20);
}
#[test]
fn gemini_json_jsonl_migration_rewrite_and_deletion() {
    let tmp = tempfile::tempdir().unwrap();
    let p = Paths::isolated(tmp.path());
    let chats = p.gemini.join("tmp/project/chats");
    fs::create_dir_all(&chats).unwrap();
    let t = now();
    let legacy = chats.join("session-x.json");
    let log = chats.join("session-x.jsonl");
    let msg = gemini_message(t, "uuid");
    let old = gemini_message(t - 86400., "old");
    atomic_json(&legacy, &json!({"messages":[old,msg]})).unwrap();
    append(&log, &msg);
    let mut c = LogCollector::new(p);
    assert_eq!(
        totals(&mut c, "gemini", t),
        Tokens {
            input: 23,
            cache: 12,
            output: 6
        }
    );
    append(&log, &gemini_message(t, "next"));
    assert_eq!(totals(&mut c, "gemini", t).input, 46);
    fs::remove_file(&log).unwrap();
    atomic_json(&legacy, &json!({"messages":[old]})).unwrap();
    let s = c.scan(t);
    assert_eq!(s.providers["gemini"].tokens_today.input, 0);
    assert_eq!(s.providers["gemini"].last_event, Some(t - 86400.));
}
#[test]
fn gemini_json_partial_write_preserves_previous_snapshot_and_set_updates() {
    let tmp = tempfile::tempdir().unwrap();
    let p = Paths::isolated(tmp.path());
    let chats = p.gemini.join("tmp/project/chats");
    fs::create_dir_all(&chats).unwrap();
    let t = now();
    let legacy = chats.join("session-x.json");
    let log = chats.join("session-y.jsonl");
    atomic_json(&legacy, &json!({"messages":[gemini_message(t,"uuid")]})).unwrap();
    let mut c = LogCollector::new(p);
    assert_eq!(totals(&mut c, "gemini", t).input, 23);
    // Same inode, incomplete rewrite longer than the old offset, as a writer may produce.
    fs::write(&legacy, format!("{{\"messages\":[{}", " ".repeat(500))).unwrap();
    assert_eq!(totals(&mut c, "gemini", t).input, 23);
    append(
        &log,
        &json!({"$set":{"messages":[gemini_message(t,"uuid"),gemini_message(t,"next")]}}),
    );
    assert_eq!(totals(&mut c, "gemini", t).input, 46);
}
#[test]
fn bridge_is_private_and_never_stores_prompt_or_credentials() {
    let tmp = tempfile::tempdir().unwrap();
    let p = Paths::isolated(tmp.path());
    bridge::capture(&json!({"prompt":"secret-prompt","accessToken":"secret-access","rate_limits":{"five_hour":{"used_percentage":23,"resets_at":2000000000}}}),&p.state).unwrap();
    let path = p.state.join("claude-limits.json");
    let original = fs::read_to_string(&path).unwrap();
    assert!(!original.contains("secret"));
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    bridge::capture(&json!({}), &p.state).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    assert_eq!(
        LogCollector::new(p).scan(now()).providers["claude"]
            .limits
            .as_ref()
            .unwrap()
            .primary
            .as_ref()
            .unwrap()
            .used_percent,
        23.
    );
}
#[test]
fn preferences_upgrade_validation_and_missing_quota() {
    let c: Config = serde_json::from_value(json!({"colors":{"claude":"#ffffff"}})).unwrap();
    c.validate().unwrap();
    assert_eq!(c.colors.gemini, "#8ab4f8");
    for v in [
        json!({"show_label":1}),
        json!({"percentage_mode":"other"}),
        json!({"colors":[]}),
    ] {
        assert!(serde_json::from_value::<Config>(v).is_err());
    }
    let bad = Config {
        background_color: "#foo".into(),
        ..Config::default()
    };
    assert!(bad.validate().is_err());
    let l = Limits {
        primary: Some(Window {
            used_percent: 100.,
            resets_at: Some(50.),
        }),
        ..Limits::default()
    };
    assert_eq!(c.tray_value(Some(&l)), Some(100.));
    let c = Config {
        percentage_mode: PercentageMode::Remaining,
        ..c
    };
    assert_eq!(c.tray_value(Some(&l)), Some(0.));
    assert_eq!(c.tray_value(None), None);
    assert!(reset_text(Some(50.), 100.).contains("chờ dữ liệu mới"));
    assert!(timestamp(&json!(1e300)).is_none());
    assert!(timestamp(&json!(true)).is_none());
}
fn snapshot(
    used: f64,
    reset: Option<f64>,
    observed: f64,
    minutes: f64,
) -> BTreeMap<String, Details> {
    [(
        "claude".into(),
        Details {
            limits: Some(Limits {
                observed_at: observed,
                primary: Some(Window {
                    used_percent: used,
                    resets_at: reset,
                }),
                primary_minutes: Some(minutes),
                ..Limits::default()
            }),
            ..Details::default()
        },
    )]
    .into()
}
#[test]
fn alarms_due_confirmed_and_restart_deduplication() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("alarms.json");
    let old = snapshot(100., Some(100.), 90., 300.);
    let mut a = ResetAlarms::new(p.clone());
    assert!(a.evaluate(&old, 90., true, true).unwrap().is_empty());
    assert_eq!(a.evaluate(&old, 101., true, true).unwrap()[0].kind, "due");
    let mut a = ResetAlarms::new(p.clone());
    assert!(a.evaluate(&old, 102., true, true).unwrap().is_empty());
    let new = snapshot(0., Some(200.), 103., 300.);
    assert_eq!(
        a.evaluate(&new, 103., true, true).unwrap()[0].kind,
        "confirmed"
    );
    let mut a = ResetAlarms::new(p);
    assert!(a.evaluate(&new, 104., true, true).unwrap().is_empty());
}
#[test]
fn alarms_require_fresh_zero_and_never_infer_reset() {
    let tmp = tempfile::tempdir().unwrap();
    let mut a = ResetAlarms::new(tmp.path().join("a.json"));
    a.evaluate(&snapshot(100., Some(100.), 90., 300.), 90., true, true)
        .unwrap();
    assert_eq!(
        a.evaluate(&snapshot(0., Some(100.), 95., 300.), 101., true, true)
            .unwrap()[0]
            .kind,
        "due"
    );
    assert_eq!(
        a.evaluate(&snapshot(0., None, 102., 300.), 102., true, true)
            .unwrap()[0]
            .kind,
        "confirmed"
    );
}
#[test]
fn alarms_skip_due_when_confirmed_arrives_first_and_rearm_new_window() {
    let tmp = tempfile::tempdir().unwrap();
    let mut a = ResetAlarms::new(tmp.path().join("a.json"));
    a.evaluate(&snapshot(100., Some(100.), 90., 300.), 90., true, true)
        .unwrap();
    let e = a
        .evaluate(&snapshot(0., Some(200.), 101., 300.), 101., true, true)
        .unwrap();
    assert_eq!(e.len(), 1);
    assert_eq!(e[0].kind, "confirmed");
    a.evaluate(&snapshot(20., Some(200.), 150., 300.), 150., true, true)
        .unwrap();
    assert_eq!(
        a.evaluate(&snapshot(0., Some(300.), 201., 300.), 201., true, true)
            .unwrap()[0]
            .kind,
        "confirmed"
    );
}
#[test]
fn alarms_jitter_disabled_history_and_non_five_hour() {
    let tmp = tempfile::tempdir().unwrap();
    let mut a = ResetAlarms::new(tmp.path().join("a.json"));
    assert!(
        a.evaluate(&snapshot(100., Some(100.), 90., 300.), 200., true, true)
            .unwrap()
            .is_empty()
    );
    a.evaluate(&snapshot(100., Some(300.1), 210., 300.), 210., true, true)
        .unwrap();
    a.evaluate(&snapshot(100., Some(300.5), 250., 300.), 250., true, true)
        .unwrap();
    assert_eq!(a.state["claude"].reset_at, Some(300.1));
    assert!(
        a.evaluate(&snapshot(100., Some(300.5), 250., 300.), 301., false, true)
            .unwrap()
            .is_empty()
    );
    assert!(
        a.evaluate(&snapshot(100., Some(300.5), 250., 300.), 302., true, true)
            .unwrap()
            .is_empty()
    );
    let mut a = ResetAlarms::new(tmp.path().join("b.json"));
    a.evaluate(&snapshot(100., Some(100.), 90., 10080.), 90., true, true)
        .unwrap();
    assert!(
        a.evaluate(&snapshot(0., Some(200.), 101., 10080.), 101., true, true)
            .unwrap()
            .is_empty()
    );
}
#[test]
fn alarm_scheduled_reminder_optional_but_confirmation_enabled() {
    let tmp = tempfile::tempdir().unwrap();
    let mut a = ResetAlarms::new(tmp.path().join("a.json"));
    a.evaluate(&snapshot(100., Some(100.), 90., 300.), 90., true, false)
        .unwrap();
    assert!(
        a.evaluate(&snapshot(100., Some(100.), 90., 300.), 101., true, false)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        a.evaluate(&snapshot(0., Some(200.), 102., 300.), 102., true, false)
            .unwrap()[0]
            .kind,
        "confirmed"
    );
}
#[test]
fn installer_plan_preserves_custom_statusline_and_existing_service_mode() {
    let tmp = tempfile::tempdir().unwrap();
    let p = Paths::isolated(tmp.path());
    let settings = p.claude.join("settings.json");
    atomic_json(
        &settings,
        &json!({"other":123,"statusLine":{"command":"custom"}}),
    )
    .unwrap();
    let plan = install::prepare(&p, false).unwrap();
    assert!(!plan.files.iter().any(|(path, _, _)| path == &settings));
    atomic_json(&settings, &json!({"other":123})).unwrap();
    let plan = install::prepare(&p, false).unwrap();
    assert!(
        plan.files
            .iter()
            .any(|(path, _, _)| path.ends_with("claude-settings.before-tray.json"))
    );
    let v: Value = serde_json::from_slice(
        &plan
            .files
            .iter()
            .find(|(path, _, _)| path == &settings)
            .unwrap()
            .1,
    )
    .unwrap();
    assert_eq!(v["other"], 123);
    assert_eq!(v["statusLine"]["refreshInterval"], 5);
    fs::create_dir_all(plan.unit.parent().unwrap()).unwrap();
    fs::write(&plan.unit, "").unwrap();
    assert!(install::prepare(&p, false).unwrap().use_service);
    assert_eq!(read_json(&settings).unwrap(), json!({"other":123}));
}
#[test]
fn installer_escaping_and_environment_allowlist() {
    let path = Path::new("/home/a b/$cash%foo/ai-usage-tray");
    let unit = install::service_unit(
        path,
        &[
            ("PATH".into(), "/a b/%c".into()),
            ("ACCESS_TOKEN".into(), "secret".into()),
        ],
    );
    assert!(unit.contains("$$cash%%foo"));
    assert!(unit.contains("Restart=on-failure"));
    assert!(!unit.contains("secret"));
    assert!(unit.contains("PATH=/a b/%%c"));
    assert!(install::desktop_entry(path, false).contains("%%foo"));
    assert_eq!(install::shell_quote("a'b"), "'a'\"'\"'b'");
}

#[test]
fn microsecond_timestamps_and_last_stream_event_are_preserved() {
    let t = timestamp(&json!("2026-11-26T01:02:03.123456Z")).unwrap();
    assert!((t.fract() - 0.123456).abs() < 0.000001);
    let tmp = tempfile::tempdir().unwrap();
    let p = Paths::isolated(tmp.path());
    let log = p.claude.join("projects/a.jsonl");
    append(&log, &claude(t, 20));
    append(&log, &claude(t + 1., 30));
    let scan = LogCollector::new(p).scan(t);
    assert_eq!(scan.providers["claude"].last_event, Some(t + 1.));
    assert_eq!(scan.providers["claude"].tokens_today.output, 30);
}
#[test]
fn sessions_precede_partial_archive_copies_for_counter_baselines() {
    let tmp = tempfile::tempdir().unwrap();
    let p = Paths::isolated(tmp.path());
    let log = p.codex.join("sessions/a.jsonl");
    let archive = p.codex.join("archived_sessions/a.jsonl");
    let t = now();
    let meta = json!({"type":"session_meta","payload":{"id":"same-session"}});
    append(&log, &meta);
    append(&log, &codex(t - 86400., 100, 10));
    append(&log, &codex(t, 200, 20));
    append(&archive, &meta);
    append(&archive, &codex(t, 200, 20));
    assert_eq!(totals(&mut LogCollector::new(p), "codex", t).input, 100);
}

#[test]
fn cache_round_trip_keeps_submillisecond_observation_time_exact() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("cache.json");
    let snapshot = Limits {
        observed_at: 1795686429.6168323,
        source: "fixture".into(),
        ..Limits::default()
    };
    atomic_json(&path, &snapshot).unwrap();
    let reloaded: Limits = serde_json::from_value(read_json(&path).unwrap()).unwrap();
    assert_eq!(snapshot, reloaded);
}
