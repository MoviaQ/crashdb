#![expect(
    clippy::unwrap_used,
    reason = "CLI integration tests panic on setup failures"
)]

use std::path::Path;
use std::process::{Command, Output, Stdio};

use crashdb::db::{Database, Transaction};
use crashdb::disk::RealFs;
use crashdb::format::Settings;
use crashdb::history::NOT_FOUND_MESSAGE;
use serde_json::{Value, json};

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_crashdb-cli"))
}

#[expect(
    clippy::unwrap_used,
    reason = "test helper: temp dir creation must succeed"
)]
fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("crashdb-cli-test-{name}-{}", std::process::id()));
    drop(std::fs::remove_dir_all(&dir));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn cleanup(dir: &Path) {
    drop(std::fs::remove_dir_all(dir));
}

fn create_db(dir: &Path) {
    let output = cli().arg("create").arg(dir).output().unwrap();
    assert!(output.status.success());
}

fn run_raw(dir: &Path, request: &str) -> Output {
    cli().arg(dir).arg(request).output().unwrap()
}

fn response(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap()
}

fn request(dir: &Path, text: &str) -> Value {
    let output = run_raw(dir, text);
    assert!(
        output.status.success(),
        "expected success, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value = response(&output);
    assert_eq!(value.get("ok"), Some(&json!(true)));
    value
}

fn refusal(dir: &Path, text: &str) -> Value {
    let output = run_raw(dir, text);
    assert!(
        !output.status.success(),
        "expected failure, stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let value = response(&output);
    assert_eq!(value.get("ok"), Some(&json!(false)));
    value
}

fn write_ok(dir: &Path, text: &str) -> Value {
    request(dir, text)
}

fn assert_error(value: &Value, code: &str) {
    assert_eq!(value.get("error"), Some(&json!(code)), "{value}");
    assert!(
        value
            .get("message")
            .and_then(Value::as_str)
            .is_some_and(|message| !message.is_empty()),
        "missing message: {value}"
    );
}

fn seed_binary_value(dir: &Path) {
    let disk = RealFs::new(dir).unwrap();
    let mut db = Database::create(&disk, Settings::default()).unwrap();
    let mut tx = Transaction::new("binary seed");
    tx.put(b"bin".to_vec(), vec![0xff, 0xfe]);
    tx.put(b"text", b"ok");
    let _tx = db.commit(&tx).unwrap();
}

#[test]
fn prints_version_and_exits_successfully() {
    let output = cli().arg("--version").output().unwrap();

    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("crashdb {}\n", env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(output.stderr.len(), 0);
}

#[test]
fn create_makes_a_database() {
    let dir = temp_dir("create");
    let output = cli().arg("create").arg(&dir).output().unwrap();

    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("Database created at {}\n", dir.display())
    );
    assert!(dir.join("data.db").exists());
    assert!(dir.join("data.wal").exists());
    assert!(dir.join("data.mark").exists());

    cleanup(&dir);
}

#[test]
fn create_with_settings() {
    let dir = temp_dir("create-settings");
    let output = cli()
        .arg("create")
        .arg(&dir)
        .arg("--require-goal")
        .arg("false")
        .arg("--history-len")
        .arg("500")
        .output()
        .unwrap();
    assert!(output.status.success());

    let output = cli().arg(&dir).arg("settings").output().unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "Current settings: require_goal=false, history_len=500\n"
    );

    cleanup(&dir);
}

#[test]
fn write_and_read() {
    let dir = temp_dir("write-read");
    create_db(&dir);

    let written = write_ok(
        &dir,
        r#"{"goal":"test goal","changes":[{"put":"key1","value":"value1"}]}"#,
    );
    assert_eq!(written, json!({"ok": true, "tx": 1}));

    let got = request(&dir, r#"{"get":"key1"}"#);
    assert_eq!(got, json!({"ok": true, "value": "value1"}));

    let missing = request(&dir, r#"{"get":"missing"}"#);
    assert_eq!(missing, json!({"ok": true, "value": null}));

    cleanup(&dir);
}

#[test]
fn write_with_condition() {
    let dir = temp_dir("condition");
    create_db(&dir);

    let _written = write_ok(
        &dir,
        r#"{"goal":"initial","changes":[{"put":"key","value":"100"}]}"#,
    );
    let updated = write_ok(
        &dir,
        r#"{"goal":"update","changes":[{"put":"key","value":"200","if_value":"100"}]}"#,
    );
    assert_eq!(updated, json!({"ok": true, "tx": 2}));

    let failed = refusal(
        &dir,
        r#"{"goal":"update2","changes":[{"put":"key","value":"300","if_value":"100"}]}"#,
    );
    assert_error(&failed, "condition_failed");
    assert_eq!(failed.get("key"), Some(&json!("key")));
    assert_eq!(failed.get("expected"), Some(&json!("100")));
    assert_eq!(failed.get("actual"), Some(&json!("200")));

    let created = write_ok(
        &dir,
        r#"{"goal":"new","changes":[{"put":"fresh","value":"v","if_absent":true}]}"#,
    );
    assert_eq!(created, json!({"ok": true, "tx": 3}));
    assert_eq!(
        request(&dir, r#"{"get":"fresh"}"#),
        json!({"ok": true, "value": "v"})
    );

    let repeated = refusal(
        &dir,
        r#"{"goal":"new","changes":[{"put":"fresh","value":"x","if_absent":true}]}"#,
    );
    assert_error(&repeated, "condition_failed");
    assert_eq!(repeated.get("expected"), Some(&Value::Null));
    assert_eq!(repeated.get("actual"), Some(&json!("v")));

    let deleted = write_ok(
        &dir,
        r#"{"goal":"remove","changes":[{"delete":"fresh","if_value":"v"}]}"#,
    );
    assert_eq!(deleted, json!({"ok": true, "tx": 4}));
    assert_eq!(
        request(&dir, r#"{"get":"fresh"}"#),
        json!({"ok": true, "value": null})
    );

    cleanup(&dir);
}

#[test]
fn delete_key() {
    let dir = temp_dir("delete");
    create_db(&dir);

    let _written = write_ok(
        &dir,
        r#"{"goal":"test","changes":[{"put":"key","value":"value"}]}"#,
    );
    let deleted = write_ok(&dir, r#"{"goal":"delete","changes":[{"delete":"key"}]}"#);
    assert_eq!(deleted, json!({"ok": true, "tx": 2}));
    assert_eq!(
        request(&dir, r#"{"get":"key"}"#),
        json!({"ok": true, "value": null})
    );

    let missing = write_ok(
        &dir,
        r#"{"goal":"delete missing","changes":[{"delete":"nope"}]}"#,
    );
    assert_eq!(missing, json!({"ok": true, "tx": 3}));

    cleanup(&dir);
}

#[test]
fn scan_range_and_bounds() {
    let dir = temp_dir("scan");
    create_db(&dir);

    let _written = write_ok(
        &dir,
        r#"{"goal":"test","changes":[{"put":"a/1","value":"1"},{"put":"a/2","value":"2"},{"put":"b/1","value":"3"}]}"#,
    );

    let scanned = request(&dir, r#"{"scan":{"from":"a/","to":"b"}}"#);
    assert_eq!(
        scanned,
        json!({
            "ok": true,
            "items": [
                {"key": "a/1", "value": "1"},
                {"key": "a/2", "value": "2"}
            ],
            "skipped": 0
        })
    );

    let bounded = request(&dir, r#"{"scan":{"from":"a/1","to":"a/2"}}"#);
    assert_eq!(
        bounded,
        json!({
            "ok": true,
            "items": [{"key": "a/1", "value": "1"}],
            "skipped": 0
        })
    );

    let equal = request(&dir, r#"{"scan":{"from":"a/1","to":"a/1"}}"#);
    assert_eq!(equal, json!({"ok": true, "items": [], "skipped": 0}));

    cleanup(&dir);
}

#[test]
fn full_scan_with_history_skips_binary_header() {
    let dir = temp_dir("scan-history");
    create_db(&dir);

    let _written = write_ok(
        &dir,
        r#"{"goal":"g","changes":[{"put":"a","value":"1"},{"put":"b","value":"2"}]}"#,
    );
    let scanned = request(&dir, r#"{"scan":{}}"#);
    assert_eq!(scanned.get("ok"), Some(&json!(true)));
    assert_eq!(scanned.get("skipped"), Some(&json!(1)));
    let items = scanned.get("items").and_then(Value::as_array).unwrap();
    let keys: Vec<&str> = items
        .iter()
        .filter_map(|item| item.get("key").and_then(Value::as_str))
        .collect();
    assert_eq!(
        keys,
        vec![
            "_history/00000000000000000001/0001",
            "_history/00000000000000000001/0002",
            "a",
            "b"
        ]
    );
    let a = items
        .iter()
        .find(|item| item.get("key") == Some(&json!("a")))
        .unwrap();
    assert_eq!(a, &json!({"key": "a", "value": "1"}));

    cleanup(&dir);
}

#[test]
fn scan_skips_binary_values_and_counts_them() {
    let dir = temp_dir("scan-binary");
    seed_binary_value(&dir);

    let scanned = request(&dir, r#"{"scan":{}}"#);
    assert_eq!(scanned.get("ok"), Some(&json!(true)));
    assert_eq!(scanned.get("skipped"), Some(&json!(2)));
    let items = scanned["items"].as_array().unwrap();
    assert!(items.contains(&json!({"key": "text", "value": "ok"})));
    assert!(
        !items
            .iter()
            .any(|item| item.get("key") == Some(&json!("bin")))
    );

    cleanup(&dir);
}

#[test]
fn history_query() {
    let dir = temp_dir("history");
    create_db(&dir);

    let _written = write_ok(
        &dir,
        r#"{"goal":"my goal","changes":[{"put":"key","value":"value"}]}"#,
    );
    let found = request(&dir, r#"{"history":"key"}"#);
    assert_eq!(found.get("ok"), Some(&json!(true)));
    assert_eq!(found.get("found"), Some(&json!(true)));
    assert_eq!(found.get("tx"), Some(&json!(1)));
    assert_eq!(found.get("goal_declared_by_agent"), Some(&json!("my goal")));
    let time = found.get("time").and_then(Value::as_str).unwrap();
    assert_eq!(time.len(), 20, "{time}");
    assert!(time.ends_with('Z'));
    assert_eq!(time.get(4..5), Some("-"));
    assert_eq!(time.get(10..11), Some("T"));

    let missing = request(&dir, r#"{"history":"never"}"#);
    assert_eq!(
        missing,
        json!({"ok": true, "found": false, "message": NOT_FOUND_MESSAGE})
    );

    cleanup(&dir);
}

#[test]
fn check_database() {
    let dir = temp_dir("check");
    create_db(&dir);

    let output = cli().arg(&dir).arg("check").output().unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "OK\n");
    assert_eq!(output.stderr.len(), 0);

    cleanup(&dir);
}

#[test]
fn settings_get_and_set() {
    let dir = temp_dir("settings");
    create_db(&dir);

    let output = cli().arg(&dir).arg("settings").output().unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "Current settings: require_goal=true, history_len=100000\n"
    );

    let output = cli()
        .arg(&dir)
        .arg("settings")
        .arg("--require-goal")
        .arg("false")
        .arg("--history-len")
        .arg("1000")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "Settings updated: require_goal=false, history_len=1000\n"
    );

    let output = cli().arg(&dir).arg("settings").output().unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "Current settings: require_goal=false, history_len=1000\n"
    );

    cleanup(&dir);
}

#[test]
fn goal_required_error() {
    let dir = temp_dir("goal-required");
    create_db(&dir);

    let value = refusal(&dir, r#"{"changes":[{"put":"key","value":"value"}]}"#);
    assert_error(&value, "goal_required");

    let dir2 = temp_dir("goal-optional");
    let output = cli()
        .arg("create")
        .arg(&dir2)
        .arg("--require-goal")
        .arg("false")
        .output()
        .unwrap();
    assert!(output.status.success());
    let value = write_ok(&dir2, r#"{"changes":[{"put":"key","value":"value"}]}"#);
    assert_eq!(value, json!({"ok": true, "tx": 1}));

    cleanup(&dir);
    cleanup(&dir2);
}

#[test]
fn reserved_key_error() {
    let dir = temp_dir("reserved-key");
    create_db(&dir);

    let value = refusal(
        &dir,
        r#"{"goal":"test","changes":[{"put":"_history/foo","value":"bar"}]}"#,
    );
    assert_error(&value, "reserved_key");
    assert_eq!(value.get("key"), Some(&json!("_history/foo")));

    cleanup(&dir);
}

#[test]
fn invalid_json_error() {
    let dir = temp_dir("invalid-json");
    create_db(&dir);

    let value = refusal(&dir, "not json");
    assert_error(&value, "invalid_request");
    let message = value.get("message").and_then(Value::as_str).unwrap();
    assert!(message.contains("Bad JSON"), "{message}");

    cleanup(&dir);
}

#[test]
fn unknown_field_rejected() {
    let dir = temp_dir("unknown-field");
    create_db(&dir);

    let value = refusal(
        &dir,
        r#"{"goal":"g","changes":[{"put":"k","value":"v","if_vaule":"wrong"}]}"#,
    );
    assert_error(&value, "invalid_request");
    assert_eq!(
        value.get("message"),
        Some(&json!("Unknown field: \"if_vaule\""))
    );

    cleanup(&dir);
}

#[test]
fn wrong_type_rejected() {
    let dir = temp_dir("wrong-type");
    create_db(&dir);

    let value = refusal(&dir, r#"{"scan":{"from":"a","to":5}}"#);
    assert_error(&value, "invalid_request");
    assert_eq!(
        value.get("message"),
        Some(&json!("scan.to must be a string"))
    );

    cleanup(&dir);
}

#[test]
fn delete_with_value_rejected() {
    let dir = temp_dir("delete-value");
    create_db(&dir);

    let value = refusal(
        &dir,
        r#"{"goal":"g","changes":[{"delete":"k","value":"ignored"}]}"#,
    );
    assert_error(&value, "invalid_request");
    assert_eq!(
        value.get("message"),
        Some(&json!("delete: value field is not allowed"))
    );

    cleanup(&dir);
}

#[test]
fn history_time_is_iso8601() {
    let dir = temp_dir("history-time");
    create_db(&dir);

    let _written = write_ok(
        &dir,
        r#"{"goal":"test","changes":[{"put":"key","value":"value"}]}"#,
    );
    let found = request(&dir, r#"{"history":"key"}"#);
    let time = found.get("time").and_then(Value::as_str).unwrap();
    assert_eq!(time.len(), 20);
    assert!(time.ends_with('Z'));

    cleanup(&dir);
}

#[test]
fn duplicate_keys_rejected() {
    let dir = temp_dir("duplicate-keys");
    create_db(&dir);

    let value = refusal(&dir, r#"{"get":"k","get":"nope"}"#);
    assert_error(&value, "invalid_request");
    let message = value.get("message").and_then(Value::as_str).unwrap();
    assert!(message.contains("Duplicate key"), "{message}");

    cleanup(&dir);
}

#[test]
fn escaped_duplicate_keys_rejected() {
    let dir = temp_dir("escaped-duplicate-keys");
    create_db(&dir);

    let value = refusal(&dir, r#"{"get":"k","\u0067et":"nope"}"#);
    assert_error(&value, "invalid_request");
    let message = value.get("message").and_then(Value::as_str).unwrap();
    assert!(message.contains("Duplicate key"), "{message}");

    cleanup(&dir);
}

#[test]
fn duplicate_keys_with_surrogate_escapes_are_detected() {
    let dir = temp_dir("surrogate-keys");
    create_db(&dir);

    let value = refusal(&dir, "{\"😀\":1,\"\\uD83D\\uDE00\":2}");
    assert_error(&value, "invalid_request");
    let message = value.get("message").and_then(Value::as_str).unwrap();
    assert!(message.contains("Duplicate key"), "{message}");

    let other = refusal(&dir, r#"{"uD83DuDE00":1,"\uD83D\uDE00":2}"#);
    assert_error(&other, "invalid_request");
    let message = other.get("message").and_then(Value::as_str).unwrap();
    assert!(message.contains("Unknown request type"), "{message}");

    cleanup(&dir);
}

#[test]
fn if_absent_false_is_refused_and_writes_nothing() {
    let dir = temp_dir("if-absent-false");
    create_db(&dir);

    let value = refusal(
        &dir,
        r#"{"goal":"g","changes":[{"put":"k","value":"v","if_absent":false}]}"#,
    );
    assert_error(&value, "invalid_request");
    assert_eq!(value.get("message"), Some(&json!("if_absent must be true")));
    assert_eq!(
        request(&dir, r#"{"get":"k"}"#),
        json!({"ok": true, "value": null})
    );

    let non_bool = refusal(
        &dir,
        r#"{"goal":"g","changes":[{"put":"k","value":"v","if_absent":"yes"}]}"#,
    );
    assert_error(&non_bool, "invalid_request");

    cleanup(&dir);
}

#[test]
fn empty_changes_are_refused() {
    let dir = temp_dir("empty-changes");
    create_db(&dir);

    let value = refusal(&dir, r#"{"goal":"g","changes":[]}"#);
    assert_error(&value, "invalid_request");
    assert_eq!(
        value.get("message"),
        Some(&json!("Write request must have at least one change"))
    );

    let goal_only = refusal(&dir, r#"{"goal":"g"}"#);
    assert_error(&goal_only, "invalid_request");

    cleanup(&dir);
}

#[test]
fn limit_exceeded_is_reported() {
    let dir = temp_dir("limit");
    create_db(&dir);
    let value = "x".repeat(1025);
    let request_text = format!(r#"{{"goal":"g","changes":[{{"put":"k","value":"{value}"}}]}}"#);
    let response = refusal(&dir, &request_text);
    assert_error(&response, "limit_exceeded");
    let message = response.get("message").and_then(Value::as_str).unwrap();
    assert!(message.contains("the limit is 1024"), "{message}");
    assert!(message.contains("1 over"), "{message}");

    cleanup(&dir);
}

#[test]
fn binary_value_is_refused_for_get_and_reported_conditions() {
    let dir = temp_dir("binary");
    seed_binary_value(&dir);

    let got = refusal(&dir, r#"{"get":"bin"}"#);
    assert_error(&got, "not_text");

    let condition = refusal(
        &dir,
        r#"{"goal":"g","changes":[{"put":"bin","value":"x","if_value":"y"}]}"#,
    );
    assert_error(&condition, "not_text");
    assert_eq!(condition.get("key"), Some(&json!("bin")));
    assert_eq!(condition.get("field"), Some(&json!("actual")));

    cleanup(&dir);
}

#[test]
fn storage_error_on_missing_database() {
    let dir = temp_dir("missing-db");
    let output = run_raw(&dir, r#"{"get":"k"}"#);
    assert!(!output.status.success());
    let value = response(&output);
    assert_eq!(value.get("ok"), Some(&json!(false)));
    assert_eq!(value.get("error"), Some(&json!("storage_error")));

    cleanup(&dir);
}

#[test]
fn corrupt_mark_is_reported_on_stderr() {
    let dir = temp_dir("mark-warning");
    create_db(&dir);
    let _written = write_ok(&dir, r#"{"goal":"g","changes":[{"put":"k","value":"v"}]}"#);
    let mark = dir.join("data.mark");
    let mut bytes = std::fs::read(&mark).unwrap();
    for byte in bytes.iter_mut().take(20) {
        *byte = 0;
    }
    std::fs::write(&mark, bytes).unwrap();

    let output = cli().arg(&dir).arg("check").output().unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "OK\n");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("warning:"), "{stderr}");
    assert!(stderr.contains("confirmation mark"), "{stderr}");

    cleanup(&dir);
}

#[cfg(unix)]
#[test]
fn non_utf8_argument_is_a_normal_error() {
    use std::os::unix::ffi::OsStringExt;

    let dir = temp_dir("non-utf8");
    let bad = std::ffi::OsString::from_vec(vec![0xff, 0xfe]);
    let output = cli().arg(&dir).arg(bad).output().unwrap();
    assert!(!output.status.success());
    assert_ne!(output.status.code(), Some(101));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("not valid UTF-8"), "{stderr}");

    cleanup(&dir);
}

#[test]
fn usage_and_argument_errors_go_to_stderr_with_failure() {
    let output = cli().output().unwrap();
    assert!(!output.status.success());
    assert_eq!(output.stdout.len(), 0);
    assert!(String::from_utf8_lossy(&output.stderr).contains("Usage:"));

    let dir = temp_dir("args");
    let output = cli().arg("create").arg(&dir).output().unwrap();
    assert!(output.status.success());

    let output = cli().arg("create").arg(&dir).output().unwrap();
    assert!(!output.status.success());
    assert_eq!(output.stdout.len(), 0);
    assert!(String::from_utf8_lossy(&output.stderr).contains("already exists"));

    let output = cli().arg(&dir).output().unwrap();
    assert!(!output.status.success());
    assert_eq!(output.stdout.len(), 0);

    let output = cli()
        .arg(&dir)
        .arg(r#"{"get":"k"}"#)
        .arg("extra")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(output.stdout.len(), 0);

    let output = cli()
        .arg("create")
        .arg(&dir)
        .arg("--require-goal")
        .arg("maybe")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(output.stdout.len(), 0);

    let output = cli()
        .arg(&dir)
        .arg("settings")
        .arg("--history-len")
        .arg("not-a-number")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(output.stdout.len(), 0);

    let output = cli().arg(&dir).arg("check").arg("extra").output().unwrap();
    assert!(!output.status.success());
    assert_eq!(output.stdout.len(), 0);

    cleanup(&dir);
}

#[test]
fn check_refuses_damaged_database() {
    let dir = temp_dir("damaged-check");
    create_db(&dir);
    let data = dir.join("data.db");
    let mut bytes = std::fs::read(&data).unwrap();
    if let Some(byte) = bytes.get_mut(8192) {
        *byte ^= 0xff;
    }
    std::fs::write(&data, bytes).unwrap();

    let output = cli().arg(&dir).arg("check").output().unwrap();
    assert!(!output.status.success());
    assert_eq!(output.stdout.len(), 0);
    assert!(String::from_utf8_lossy(&output.stderr).contains("check:"));

    cleanup(&dir);
}

#[test]
fn broken_pipe_does_not_panic() {
    let dir = temp_dir("broken-pipe");
    create_db(&dir);
    let _written = write_ok(&dir, r#"{"goal":"g","changes":[{"put":"k","value":"v"}]}"#);

    let mut child = cli()
        .arg(&dir)
        .arg(r#"{"scan":{}}"#)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let status = child.wait().unwrap();
    assert_ne!(status.code(), Some(101), "child panicked: {status}");

    cleanup(&dir);
}
