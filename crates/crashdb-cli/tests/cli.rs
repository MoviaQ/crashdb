use std::ffi::OsString;
use std::io::{Seek, Write};
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use crashdb::db::{Database, Transaction};
use crashdb::disk::RealFs;
use crashdb::format::Settings;
use crashdb::history::NOT_FOUND_MESSAGE;
use crashdb::mark::{MARK_FILE, SLOT_OFFSETS};
use serde_json::{Value, json};

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_crashdb-cli"))
}

#[expect(clippy::unwrap_used, reason = "test helper: temp dir setup")]
fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("crashdb-cli-test-{name}-{}", std::process::id()));
    drop(std::fs::remove_dir_all(&dir));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[expect(clippy::unwrap_used, reason = "test helper: database setup")]
fn create_cli_db(name: &str) -> PathBuf {
    let dir = temp_dir(name);
    let output = cli().arg("create").arg(&dir).output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(output.status.success(), "create failed: {text}");
    assert_eq!(output.stderr, Vec::<u8>::new());
    dir
}

fn cleanup(dir: &Path) {
    drop(std::fs::remove_dir_all(dir));
}

#[expect(
    clippy::unwrap_used,
    reason = "test helper: run the CLI with piped stdin and capture output"
)]
fn run_with_stdin(args: &[&str], input: &[u8]) -> Output {
    let mut child = cli()
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(input).unwrap();
    }
    child.wait_with_output().unwrap()
}

#[expect(
    clippy::unwrap_used,
    reason = "test helper: parse a captured stdout response as JSON"
)]
fn parse_stdout_json(output: &Output) -> Value {
    let stdout = String::from_utf8(output.stdout.clone()).unwrap();
    serde_json::from_str(&stdout).unwrap()
}

#[expect(
    clippy::unwrap_used,
    reason = "test helper: run the CLI and parse JSON"
)]
fn run_json(dir: &Path, request: &str) -> (Output, Value) {
    let output = cli().arg(dir).arg(request).output().unwrap();
    assert_eq!(
        output.stderr,
        Vec::<u8>::new(),
        "stderr was not empty: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout.clone()).unwrap();
    let value: Value = serde_json::from_str(&stdout).unwrap();
    (output, value)
}

fn ok_json(dir: &Path, request: &str) -> Value {
    let (output, value) = run_json(dir, request);
    assert!(output.status.success(), "request failed: {value}");
    assert_eq!(value.get("ok"), Some(&Value::Bool(true)));
    value
}

fn err_json(dir: &Path, request: &str, code: &str) -> Value {
    let (output, value) = run_json(dir, request);
    assert_eq!(output.status.code(), Some(1), "wrong exit code: {value}");
    assert_eq!(value.get("ok"), Some(&Value::Bool(false)));
    assert_eq!(value.get("error").and_then(Value::as_str), Some(code));
    value
}

fn write_tx(dir: &Path, goal: &str, key: &str, value: &str) -> Value {
    let request = json!({
        "goal": goal,
        "changes": [{"put": key, "value": value}]
    })
    .to_string();
    ok_json(dir, &request)
}

#[test]
fn prints_version_and_exits_successfully() {
    let output = cli().arg("--version").output().unwrap();

    assert!(output.status.success());
    assert_eq!(output.stderr, Vec::<u8>::new());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("crashdb {}\n", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn create_makes_a_database() {
    let dir = temp_dir("create");
    let output = cli().arg("create").arg(&dir).output().unwrap();

    assert!(output.status.success());
    assert_eq!(output.stderr, Vec::<u8>::new());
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
fn create_makes_missing_directories_and_rejects_existing_database() {
    let parent = temp_dir("create-new-path");
    let missing = parent.join("absent").join("nested");
    let output = cli().arg("create").arg(&missing).output().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stderr, Vec::<u8>::new());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("Database created at {}\n", missing.display())
    );
    assert!(missing.join("data.db").exists());
    assert!(missing.join("data.wal").exists());
    assert!(missing.join("data.mark").exists());

    let output = cli().arg("create").arg(&missing).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, Vec::<u8>::new());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.starts_with("create: "), "{stderr}");
    assert!(stderr.contains("already exists"), "{stderr}");

    let file_path = parent.join("not-a-directory");
    std::fs::write(&file_path, b"x").unwrap();
    let output = cli().arg("create").arg(&file_path).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, Vec::<u8>::new());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.starts_with("create: "), "{stderr}");

    let untouched = parent.join("not-created");
    let output = cli()
        .args(["create", "--require-goal", "maybe"])
        .arg(&untouched)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, Vec::<u8>::new());
    assert_ne!(output.stderr, Vec::<u8>::new());
    assert!(!untouched.exists());
    cleanup(&parent);
}

#[test]
fn create_with_settings_and_settings_commands() {
    let dir = temp_dir("settings");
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

    let output = cli()
        .arg(&dir)
        .arg("settings")
        .arg("--require-goal")
        .arg("true")
        .arg("--history-len")
        .arg("1000")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "Settings updated: require_goal=true, history_len=1000\n"
    );

    let output = cli().arg(&dir).arg("settings").output().unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "Current settings: require_goal=true, history_len=1000\n"
    );

    cleanup(&dir);
}

#[test]
fn usage_and_argument_errors_exit_one_on_stderr() {
    let dir = create_cli_db("usage");
    let dir_arg = dir.to_str().unwrap();
    let cases: Vec<Vec<&str>> = vec![
        vec![],
        vec!["create"],
        vec!["create", dir_arg, "--unknown"],
        vec!["create", dir_arg, "--require-goal", "maybe"],
        vec!["create", dir_arg, "--history-len", "many"],
        vec!["create", dir_arg, "--require-goal"],
        vec![dir_arg, r#"{"get":"k"}"#, "extra"],
        vec![dir_arg, "check", "extra"],
        vec!["check", "extra", dir_arg],
        vec!["check"],
        vec!["settings"],
        vec![dir_arg, "settings", "--history-len", "x"],
        vec![dir_arg, "settings", "--nope"],
        vec![dir_arg, "settings", "--require-goal"],
        vec![dir_arg, "--nope"],
        vec!["--unknown"],
        vec!["--file"],
        vec!["--file", "req.json"],
        vec!["--file", "req.json", "--nope"],
        vec!["--require-goal", "false"],
    ];
    for args in cases {
        let output = cli().args(&args).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "args: {args:?}");
        assert!(output.stdout.is_empty(), "args: {args:?}");
        assert!(!output.stderr.is_empty(), "args: {args:?}");
    }
    let output = cli().arg("check").output().unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.starts_with("check: missing directory argument"),
        "{stderr}"
    );
    let output = cli().args(["--file", "req.json"]).output().unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.starts_with("missing command or directory argument"),
        "{stderr}"
    );
    let output = cli()
        .args(["--file", "req.json", "--nope"])
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.starts_with("unknown argument: --nope"), "{stderr}");
    cleanup(&dir);
}

#[test]
fn non_utf8_argument_is_rejected_without_panicking() {
    let bad = OsString::from_vec(vec![b'd', b'b', 0xff]);
    let output = cli().arg(bad).arg(r#"{"get":"k"}"#).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, Vec::<u8>::new());
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "argument is not valid UTF-8\n"
    );
}

#[test]
fn write_read_delete_and_tx_numbers() {
    let dir = create_cli_db("write-read");

    assert_eq!(
        write_tx(&dir, "test goal", "key1", "value1"),
        json!({"ok": true, "tx": 1})
    );
    assert_eq!(
        ok_json(&dir, r#"{"get": "key1"}"#),
        json!({"ok": true, "value": "value1"})
    );
    assert_eq!(
        ok_json(&dir, r#"{"get": "missing"}"#),
        json!({"ok": true, "value": null})
    );
    assert_eq!(
        write_tx(&dir, "second", "key2", "value2"),
        json!({"ok": true, "tx": 2})
    );
    assert_eq!(
        ok_json(&dir, r#"{"get": "key2"}"#),
        json!({"ok": true, "value": "value2"})
    );
    assert_eq!(
        ok_json(
            &dir,
            r#"{"goal": "delete", "changes": [{"delete": "key1"}]}"#
        ),
        json!({"ok": true, "tx": 3})
    );
    assert_eq!(
        ok_json(&dir, r#"{"get": "key1"}"#),
        json!({"ok": true, "value": null})
    );

    let error = err_json(
        &dir,
        r#"{"changes": [{"put": "key", "value": "value"}]}"#,
        "goal_required",
    );
    assert_eq!(
        error,
        json!({
            "ok": false,
            "error": "goal_required",
            "message": "this database requires a goal. Nothing was written."
        })
    );

    cleanup(&dir);
}

#[test]
fn conditions_reported_and_enforced() {
    let dir = create_cli_db("conditions");
    drop(write_tx(&dir, "initial", "key", "100"));

    assert_eq!(
        ok_json(
            &dir,
            r#"{"goal": "update", "changes": [{"put": "key", "value": "200", "if_value": "100"}]}"#,
        ),
        json!({"ok": true, "tx": 2})
    );
    assert_eq!(
        ok_json(&dir, r#"{"get": "key"}"#),
        json!({"ok": true, "value": "200"})
    );

    let failed = err_json(
        &dir,
        r#"{"goal": "update2", "changes": [{"put": "key", "value": "300", "if_value": "100"}]}"#,
        "condition_failed",
    );
    assert_eq!(
        failed,
        json!({
            "ok": false,
            "error": "condition_failed",
            "key": "key",
            "expected": "100",
            "actual": "200",
            "message": "The value has changed. Nothing was written."
        })
    );

    assert_eq!(
        ok_json(
            &dir,
            r#"{"goal": "only new", "changes": [{"put": "new", "value": "v", "if_absent": true}]}"#,
        ),
        json!({"ok": true, "tx": 3})
    );
    let failed = err_json(
        &dir,
        r#"{"goal": "only new again", "changes": [{"put": "new", "value": "w", "if_absent": true}]}"#,
        "condition_failed",
    );
    assert_eq!(
        failed,
        json!({
            "ok": false,
            "error": "condition_failed",
            "key": "new",
            "expected": null,
            "actual": "v",
            "message": "The value has changed. Nothing was written."
        })
    );

    cleanup(&dir);
}

#[test]
fn delete_conditions_and_if_absent_validation() {
    let dir = create_cli_db("conditions-delete");
    drop(write_tx(&dir, "initial", "key", "200"));
    drop(ok_json(
        &dir,
        r#"{"goal": "new", "changes": [{"put": "new", "value": "v"}]}"#,
    ));
    assert_eq!(
        ok_json(
            &dir,
            r#"{"goal": "delete guarded", "changes": [{"delete": "key", "if_value": "200"}]}"#,
        ),
        json!({"ok": true, "tx": 3})
    );
    let failed = err_json(
        &dir,
        r#"{"goal": "delete guarded", "changes": [{"delete": "key", "if_value": "200"}]}"#,
        "condition_failed",
    );
    assert_eq!(
        failed,
        json!({
            "ok": false,
            "error": "condition_failed",
            "key": "key",
            "expected": "200",
            "actual": null,
            "message": "The value has changed. Nothing was written."
        })
    );

    let rejected = err_json(
        &dir,
        r#"{"goal": "typo", "changes": [{"put": "new", "value": "written", "if_absent": false}]}"#,
        "invalid_request",
    );
    assert_eq!(
        rejected,
        json!({
            "ok": false,
            "error": "invalid_request",
            "message": "if_absent must be true when present"
        })
    );
    assert_eq!(
        ok_json(&dir, r#"{"get": "new"}"#),
        json!({"ok": true, "value": "v"})
    );
    let rejected = err_json(
        &dir,
        r#"{"goal": "bad type", "changes": [{"put": "new", "value": "written", "if_absent": "true"}]}"#,
        "invalid_request",
    );
    assert_eq!(rejected["message"], json!("if_absent must be a boolean"));
    drop(err_json(
        &dir,
        r#"{"goal": "both", "changes": [{"put": "new", "value": "written", "if_value": "v", "if_absent": true}]}"#,
        "invalid_request",
    ));

    cleanup(&dir);
}

#[test]
fn write_request_validation_errors() {
    let dir = create_cli_db("write-validation");
    let cases: Vec<(&str, &str)> = vec![
        (
            r#"{"goal":"g","changes":[]}"#,
            "Write request must have at least one change",
        ),
        (r#"{"goal":"g"}"#, "Write request must have a changes array"),
        (
            r#"{"goal":"g","changes":{}}"#,
            "Write request must have a changes array",
        ),
        (
            r#"{"goal":"g","changes":[{"put":"k","value":"v","if_vaule":"x"}]}"#,
            "Unknown field",
        ),
        (
            r#"{"goal":"g","changes":[{"delete":"k","value":"v"}]}"#,
            "delete: value field is not allowed",
        ),
        (
            r#"{"goal":"g","changes":[{"put":"k"}]}"#,
            "put: missing value field",
        ),
        (
            r#"{"goal":"g","changes":[{"put":"k","value":5}]}"#,
            "put: value must be a string",
        ),
        (
            r#"{"goal":"g","changes":[{"put":"k","delete":"k"}]}"#,
            "exactly one of: put or delete",
        ),
        (
            r#"{"goal":"g","changes":[{"value":"v"}]}"#,
            "exactly one of: put or delete",
        ),
        (
            r#"{"goal":"g","changes":[{"put":"k","value":"v"},{"delete":"k"}]}"#,
            "appears more than once",
        ),
        (
            r#"{"goal":"g","changes":["x"]}"#,
            "Each change must be an object",
        ),
        (
            r#"{"goal":"g","changes":[{"put":5,"value":"v"}]}"#,
            "Change key must be a string",
        ),
        (
            r#"{"goal":5,"changes":[{"put":"k","value":"v"}]}"#,
            "goal must be a string",
        ),
        (r#"{"get":5}"#, "get: key must be a string"),
        (r#"{"scan":5}"#, "scan: expected an object"),
        (r#"{"scan":{"from":5}}"#, "scan.from must be a string"),
        (r#"{"scan":{"to":5}}"#, "scan.to must be a string"),
        (r#"{"scan":{"from":"a","nope":1}}"#, "Unknown field"),
        (r#"{"history":5}"#, "history: key must be a string"),
        (r#"{"nope":1}"#, "Unknown request type"),
        (r"[1,2]", "Request must be a JSON object"),
        (r#"{"get":"a","nope":1}"#, "Unknown field"),
        (
            r#"{"goal":"g","changes":[{"put":"k","value":"v","delete":"k2"}]}"#,
            "exactly one of: put or delete",
        ),
    ];
    for (request, expected) in cases {
        let value = err_json(&dir, request, "invalid_request");
        let message = value["message"].as_str().unwrap();
        assert!(
            message.contains(expected),
            "request {request}: {message:?} does not contain {expected:?}"
        );
    }
    assert_eq!(
        write_tx(&dir, "first valid", "k", "v"),
        json!({"ok": true, "tx": 1})
    );
    cleanup(&dir);
}

#[test]
fn duplicate_and_escaped_keys_are_handled_by_json_rules() {
    let dir = create_cli_db("duplicates");
    for request in [
        r#"{"get":"k","get":"nope"}"#,
        r#"{"get":"k","\u0067et":"nope"}"#,
        r#"{"goal":"g","changes":[{"put":"k","value":"a","value":"b"}]}"#,
        r#"{"😀":1,"\uD83D\uDE00":2}"#,
    ] {
        let value = err_json(&dir, request, "invalid_request");
        let message = value["message"].as_str().unwrap();
        assert!(
            message.starts_with("Duplicate key:"),
            "{request}: {message}"
        );
        assert!(!message.contains("Bad JSON"), "{request}: {message}");
    }
    let value = err_json(
        &dir,
        r#"{"get":"k","uD83DuDE00":1,"\uD83D\uDE00":2}"#,
        "invalid_request",
    );
    let message = value["message"].as_str().unwrap();
    assert!(message.contains("Unknown field"), "{message}");
    assert!(!message.contains("Duplicate key"), "{message}");

    let value = err_json(&dir, "{not json", "invalid_request");
    assert!(value["message"].as_str().unwrap().starts_with("Bad JSON:"));
    cleanup(&dir);
}

#[test]
fn limits_and_reserved_keys_are_reported() {
    let dir = create_cli_db("limits");
    let long_key = "k".repeat(129);
    let request = json!({
        "goal": "g",
        "changes": [{"put": long_key, "value": "v"}]
    })
    .to_string();
    let error = err_json(&dir, &request, "limit_exceeded");
    assert_eq!(
        error,
        json!({
            "ok": false,
            "error": "limit_exceeded",
            "message": "key has 129 bytes, the limit is 128 (1 over). Nothing was written."
        })
    );

    let long_value = "v".repeat(1025);
    let request = json!({
        "goal": "g",
        "changes": [{"put": "k", "value": long_value}]
    })
    .to_string();
    let error = err_json(&dir, &request, "limit_exceeded");
    assert_eq!(
        error["message"],
        json!("value has 1025 bytes, the limit is 1024 (1 over). Nothing was written.")
    );

    let changes: Vec<Value> = (0..1001)
        .map(|i| json!({"put": format!("k{i}"), "value": "v"}))
        .collect();
    let request = json!({"goal": "g", "changes": changes}).to_string();
    let error = err_json(&dir, &request, "limit_exceeded");
    assert_eq!(
        error["message"],
        json!("transaction has 1001 changes, the limit is 1000 (1 over). Nothing was written.")
    );

    let error = err_json(
        &dir,
        r#"{"goal":"test","changes":[{"put":"_history/foo","value":"bar"}]}"#,
        "reserved_key",
    );
    assert_eq!(
        error,
        json!({
            "ok": false,
            "error": "reserved_key",
            "key": "_history/foo",
            "message": "key \"_history/foo\" is under _history/; history is written only by the database. Nothing was written."
        })
    );
    cleanup(&dir);
}

#[test]
fn scan_range_is_exact_and_excludes_to() {
    let dir = create_cli_db("scan");
    let output = cli()
        .arg(&dir)
        .arg("settings")
        .arg("--require-goal")
        .arg("false")
        .output()
        .unwrap();
    assert!(output.status.success());
    drop(ok_json(
        &dir,
        r#"{"changes": [{"put": "a/1", "value": "1"}, {"put": "a/2", "value": "2"}, {"put": "b/1", "value": "3"}]}"#,
    ));

    assert_eq!(
        ok_json(&dir, r#"{"scan": {"from": "a/", "to": "b"}}"#),
        json!({
            "ok": true,
            "items": [
                {"key": "a/1", "value": "1"},
                {"key": "a/2", "value": "2"}
            ],
            "skipped": 0
        })
    );
    assert_eq!(
        ok_json(&dir, r#"{"scan": {"from": "a/2", "to": "b/1"}}"#),
        json!({
            "ok": true,
            "items": [{"key": "a/2", "value": "2"}],
            "skipped": 0
        })
    );
    assert_eq!(
        ok_json(&dir, r#"{"scan": {}}"#),
        json!({
            "ok": true,
            "items": [
                {"key": "_history/00000000000000000001/0001", "value": "a/1"},
                {"key": "_history/00000000000000000001/0002", "value": "a/2"},
                {"key": "_history/00000000000000000001/0003", "value": "b/1"},
                {"key": "a/1", "value": "1"},
                {"key": "a/2", "value": "2"},
                {"key": "b/1", "value": "3"}
            ],
            "skipped": 0
        })
    );
    cleanup(&dir);
}

#[test]
fn scan_skips_binary_entries_and_conditions_keep_fields() {
    let dir = temp_dir("scan-binary");
    let disk = RealFs::new(&dir).unwrap();
    let settings = Settings {
        require_goal: false,
        ..Settings::default()
    };
    let mut db = Database::create(&disk, settings).unwrap();
    let mut tx = Transaction::new("");
    tx.put(vec![b'b', 0xff], b"text".to_vec());
    tx.put(b"bin".to_vec(), vec![0xff, 0xfe]);
    assert_eq!(db.commit(&tx).unwrap(), 1);
    drop(db);

    assert_eq!(
        ok_json(&dir, r#"{"scan": {}}"#),
        json!({
            "ok": true,
            "items": [
                {"key": "_history/00000000000000000001/0002", "value": "bin"}
            ],
            "skipped": 3
        })
    );
    let error = err_json(&dir, r#"{"get": "bin"}"#, "not_text");
    assert_eq!(
        error,
        json!({
            "ok": false,
            "error": "not_text",
            "message": "Stored value is not valid UTF-8"
        })
    );
    let error = err_json(
        &dir,
        r#"{"goal":"g","changes":[{"put":"bin","value":"new","if_value":"text"}]}"#,
        "condition_failed",
    );
    assert_eq!(
        error,
        json!({
            "ok": false,
            "error": "condition_failed",
            "key": "bin",
            "expected": "text",
            "actual": {"not_text": true},
            "message": "The value has changed. Nothing was written."
        })
    );
    cleanup(&dir);
}

#[test]
fn history_reports_found_not_found_and_time() {
    let dir = create_cli_db("history");
    drop(write_tx(&dir, "my goal", "key", "value"));

    let found = ok_json(&dir, r#"{"history": "key"}"#);
    assert_eq!(found["ok"], json!(true));
    assert_eq!(found["found"], json!(true));
    assert_eq!(found["tx"], json!(1));
    assert_eq!(found["goal_declared_by_agent"], json!("my goal"));
    let time = found["time"].as_str().unwrap();
    assert_eq!(time.len(), 20, "{time}");
    assert_eq!(time.as_bytes()[4], b'-');
    assert_eq!(time.as_bytes()[7], b'-');
    assert_eq!(time.as_bytes()[10], b'T');
    assert_eq!(time.as_bytes()[13], b':');
    assert_eq!(time.as_bytes()[16], b':');
    assert_eq!(time.as_bytes()[19], b'Z');
    assert!(time.as_bytes()[..4].iter().all(u8::is_ascii_digit));

    assert_eq!(
        ok_json(&dir, r#"{"history": "missing"}"#),
        json!({
            "ok": true,
            "found": false,
            "message": NOT_FOUND_MESSAGE
        })
    );

    let output = cli()
        .arg(&dir)
        .arg("settings")
        .arg("--require-goal")
        .arg("false")
        .output()
        .unwrap();
    assert!(output.status.success());
    drop(ok_json(
        &dir,
        r#"{"goal":"","changes":[{"put":"nogoal","value":"v"}]}"#,
    ));
    assert_eq!(
        ok_json(&dir, r#"{"history": "nogoal"}"#),
        json!({
            "ok": true,
            "found": false,
            "message": NOT_FOUND_MESSAGE
        })
    );
    cleanup(&dir);
}

#[test]
fn check_reports_ok_and_corrupt_database_errors() {
    let dir = create_cli_db("check");
    let output = cli().arg(&dir).arg("check").output().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stderr, Vec::<u8>::new());
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "OK\n");

    let data = dir.join("data.db");
    let mut file = std::fs::OpenOptions::new().write(true).open(&data).unwrap();
    file.write_all(&vec![0_u8; 8192]).unwrap();
    drop(file);

    let output = cli().arg(&dir).arg("check").output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, Vec::<u8>::new());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.starts_with("check: "), "{stderr}");

    let error = err_json(&dir, r#"{"get": "k"}"#, "storage_error");
    assert_eq!(error["ok"], json!(false));
    cleanup(&dir);
}

#[test]
fn a_write_closes_the_database_and_reports_damage_found_then() {
    let dir = create_cli_db("close");
    let journal = dir.join("data.wal");
    let first = write_tx(&dir, "first", "a", "1");
    assert_eq!(first["ok"], true);
    assert_eq!(std::fs::metadata(&journal).unwrap().len(), 0);

    let data = dir.join("data.db");
    let mut bytes = std::fs::read(&data).unwrap();
    for page in bytes.chunks_mut(4096).skip(2) {
        page[100] ^= 1;
    }
    std::fs::write(&data, bytes).unwrap();
    for (request, exit, field, expected) in [
        (
            r#"{"goal":"second","changes":[{"put":"b","value":"2"}]}"#,
            0,
            "tx",
            json!(2),
        ),
        (r#"{"get":"b"}"#, 0, "value", json!("2")),
        (r#"{"get":"a"}"#, 1, "error", json!("storage_error")),
    ] {
        let output = cli().arg(&dir).arg(request).output().unwrap();
        assert_eq!(output.status.code(), Some(exit), "{request}");
        assert_eq!(parse_stdout_json(&output)[field], expected, "{request}");
        let warning = String::from_utf8(output.stderr).unwrap();
        assert!(
            warning.starts_with("warning: closing the database failed: storage error: damaged"),
            "{warning}"
        );
        assert!(std::fs::metadata(&journal).unwrap().len() > 0);
    }
    cleanup(&dir);
}

#[test]
fn missing_mark_is_reported_and_repaired() {
    let dir = create_cli_db("mark-missing");
    std::fs::remove_file(dir.join(MARK_FILE)).unwrap();

    assert_eq!(
        ok_json(&dir, r#"{"get": "k"}"#),
        json!({"ok": true, "value": null, "mark_problem": "missing"})
    );
    assert_eq!(
        ok_json(&dir, r#"{"get": "k"}"#),
        json!({"ok": true, "value": null})
    );

    std::fs::remove_file(dir.join(MARK_FILE)).unwrap();
    let output = cli().arg(&dir).arg("check").output().unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "OK\n");
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "warning: confirmation mark was missing; a new mark was written\n"
    );

    std::fs::remove_file(dir.join(MARK_FILE)).unwrap();
    let output = cli().arg(&dir).arg("settings").output().unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "Current settings: require_goal=true, history_len=100000\n"
    );
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "warning: confirmation mark was missing; a new mark was written\n"
    );
    cleanup(&dir);
}

#[test]
fn invalid_settings_flags_do_not_open_or_repair_the_database() {
    let dir = create_cli_db("settings-invalid-mark");
    drop(write_tx(&dir, "g", "a", "1"));
    std::fs::remove_file(dir.join(MARK_FILE)).unwrap();

    let output = cli()
        .arg(&dir)
        .arg("settings")
        .arg("--bogus")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, Vec::<u8>::new());
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "settings: unknown argument: --bogus\n"
    );
    assert!(!dir.join(MARK_FILE).exists());

    let output = cli().arg(&dir).arg("settings").output().unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "Current settings: require_goal=true, history_len=100000\n"
    );
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "warning: confirmation mark was missing; a new mark was written\n"
    );
    cleanup(&dir);
}

#[test]
fn damaged_mark_slot_is_reported() {
    let dir = create_cli_db("mark-damaged");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .open(dir.join(MARK_FILE))
        .unwrap();
    file.write_all(&[0_u8; 20]).unwrap();
    drop(file);

    assert_eq!(
        ok_json(&dir, r#"{"get": "k"}"#),
        json!({"ok": true, "value": null, "mark_problem": "damaged"})
    );
    assert!(SLOT_OFFSETS[1] > SLOT_OFFSETS[0]);
    assert_eq!(
        ok_json(&dir, r#"{"get": "k"}"#),
        json!({"ok": true, "value": null})
    );

    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .open(dir.join(MARK_FILE))
        .unwrap();
    let _position = file
        .seek(std::io::SeekFrom::Start(SLOT_OFFSETS[1]))
        .unwrap();
    file.write_all(&[0_u8; 20]).unwrap();
    drop(file);
    let output = cli().arg(&dir).arg("check").output().unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "OK\n");
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "warning: confirmation mark was damaged; the mark was rewritten\n"
    );
    cleanup(&dir);
}

#[test]
fn broken_stdout_pipe_exits_quietly() {
    let dir = temp_dir("broken-pipe");
    let disk = RealFs::new(&dir).unwrap();
    let settings = Settings {
        require_goal: false,
        ..Settings::default()
    };
    let mut db = Database::create(&disk, settings).unwrap();
    let mut tx = Transaction::new("");
    for i in 0..1000 {
        tx.put(
            format!("key-{i:04}").into_bytes(),
            "x".repeat(500).into_bytes(),
        );
    }
    let _tx = db.commit(&tx).unwrap();
    drop(db);

    let mut child = cli()
        .arg(&dir)
        .arg(r#"{"scan": {}}"#)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{:?}", output.status.code());
    assert_eq!(output.stderr, Vec::<u8>::new());
    cleanup(&dir);
}

#[test]
fn help_prints_usage_to_stdout_and_exits_zero() {
    for args in [
        vec!["--help"],
        vec!["-h"],
        vec!["create", "--help"],
        vec!["check", "-h"],
        vec!["settings", "--help"],
        vec!["--help", "extra"],
    ] {
        let output = cli().args(&args).output().unwrap();
        assert!(output.status.success(), "args: {args:?}");
        assert_eq!(output.stderr, Vec::<u8>::new(), "args: {args:?}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        for expected in [
            "Usage:",
            "crashdb-cli --help",
            "--require-goal",
            "--history-len",
            "--file",
            "if_value",
            "if_absent",
            "true/yes/1",
            "false/no/0",
            "End option parsing",
            "Exit status:",
        ] {
            assert!(
                stdout.contains(expected),
                "args {args:?}: help misses {expected:?}"
            );
        }
    }
}

#[test]
fn version_matches_help_placement_and_help_takes_precedence() {
    let expected = format!("crashdb {}\n", env!("CARGO_PKG_VERSION"));
    for args in [
        vec!["--version"],
        vec!["-V"],
        vec!["--version", "extra"],
        vec!["-V", "extra"],
        vec!["check", "db", "--version"],
        vec!["check", "db", "-V"],
    ] {
        let output = cli().args(&args).output().unwrap();
        assert!(output.status.success(), "args: {args:?}");
        assert_eq!(output.stderr, Vec::<u8>::new(), "args: {args:?}");
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            expected,
            "args: {args:?}"
        );
    }
    for args in [vec!["--help", "--version"], vec!["--version", "--help"]] {
        let output = cli().args(&args).output().unwrap();
        assert!(output.status.success(), "args: {args:?}");
        assert_eq!(output.stderr, Vec::<u8>::new(), "args: {args:?}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(
            stdout.starts_with("crashdb-cli — "),
            "args: {args:?}: {stdout}"
        );
    }
}

#[test]
fn request_reads_stdin_with_dash_or_no_argument_and_from_file() {
    let dir = create_cli_db("stdin-file");
    let dir_arg = dir.to_str().unwrap();

    let output = run_with_stdin(
        &[dir_arg, "-"],
        br#"{"goal":"stdin dash","changes":[{"put":"a","value":"1"}]}"#,
    );
    assert!(output.status.success(), "{:?}", output.status.code());
    assert_eq!(output.stderr, Vec::<u8>::new());
    assert_eq!(parse_stdout_json(&output), json!({"ok": true, "tx": 1}));

    let output = run_with_stdin(&[dir_arg], br#"{"get":"a"}"#);
    assert!(output.status.success());
    assert_eq!(output.stderr, Vec::<u8>::new());
    assert_eq!(
        parse_stdout_json(&output),
        json!({"ok": true, "value": "1"})
    );

    let request_file = dir.join("request.json");
    std::fs::write(
        &request_file,
        r#"{"goal":"from file","changes":[{"put":"b","value":"2"}]}"#,
    )
    .unwrap();
    let request_file_arg = request_file.to_str().unwrap();
    let output = cli()
        .args([dir_arg, "--file", request_file_arg])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stderr, Vec::<u8>::new());
    assert_eq!(parse_stdout_json(&output), json!({"ok": true, "tx": 2}));

    let output = cli()
        .args(["--file", request_file_arg, dir_arg])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stderr, Vec::<u8>::new());
    assert_eq!(parse_stdout_json(&output), json!({"ok": true, "tx": 3}));

    for args in [
        vec![
            dir_arg,
            "--file",
            request_file_arg,
            "--file",
            request_file_arg,
        ],
        vec![
            "--file",
            request_file_arg,
            dir_arg,
            "--file",
            request_file_arg,
        ],
    ] {
        let output = cli().args(&args).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "args: {args:?}");
        assert_eq!(output.stdout, Vec::<u8>::new(), "args: {args:?}");
        assert_eq!(
            String::from_utf8(output.stderr).unwrap(),
            "request: --file: given more than once\n",
            "args: {args:?}"
        );
    }

    let output = run_with_stdin(&[dir_arg, "--file", "-"], br#"{"get":"b"}"#);
    assert!(output.status.success());
    assert_eq!(
        parse_stdout_json(&output),
        json!({"ok": true, "value": "2"})
    );

    let missing = dir.join("missing.json");
    let output = cli()
        .args([dir_arg, "--file", missing.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stderr, Vec::<u8>::new());
    let value = parse_stdout_json(&output);
    assert_eq!(value["ok"], json!(false));
    assert_eq!(value["error"], json!("invalid_request"));
    let message = value["message"].as_str().unwrap();
    assert!(message.contains("failed to read request file"), "{message}");

    let output = run_with_stdin(&[dir_arg, "-"], &[0xff]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stderr, Vec::<u8>::new());
    let value = parse_stdout_json(&output);
    assert_eq!(value["ok"], json!(false));
    assert_eq!(value["error"], json!("invalid_request"));
    let message = value["message"].as_str().unwrap();
    assert!(
        message.contains("failed to read request from stdin"),
        "{message}"
    );
    cleanup(&dir);
}

#[test]
fn maximum_size_transaction_is_accepted_via_stdin() {
    let dir = create_cli_db("max-stdin");
    let changes: Vec<Value> = (0..1000)
        .map(|i| json!({"put": format!("key-{i:04}"), "value": "x".repeat(1024)}))
        .collect();
    let request = json!({"goal": "max size", "changes": changes}).to_string();
    assert!(
        request.len() > 1_000_000,
        "request is too small: {}",
        request.len()
    );

    let output = run_with_stdin(&[dir.to_str().unwrap(), "-"], request.as_bytes());
    assert!(output.status.success(), "{:?}", output.status.code());
    assert_eq!(output.stderr, Vec::<u8>::new());
    assert_eq!(parse_stdout_json(&output), json!({"ok": true, "tx": 1}));

    let output = run_with_stdin(&[dir.to_str().unwrap()], br#"{"get":"key-0999"}"#);
    assert!(output.status.success());
    assert_eq!(
        parse_stdout_json(&output),
        json!({"ok": true, "value": "x".repeat(1024)})
    );
    cleanup(&dir);
}

#[test]
fn flags_work_before_and_after_operands() {
    let parent = temp_dir("flags-order");
    let db = parent.join("db");

    let output = cli()
        .args(["create", "--require-goal", "false", "--history-len", "12"])
        .arg(&db)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stderr, Vec::<u8>::new());
    assert!(db.join("data.db").exists());

    let db_arg = db.to_str().unwrap();
    let output = cli()
        .args([
            "settings",
            "--require-goal",
            "yes",
            "--history-len",
            "7",
            db_arg,
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stderr, Vec::<u8>::new());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "Settings updated: require_goal=true, history_len=7\n"
    );

    let output = cli()
        .args([
            db_arg,
            "--require-goal",
            "no",
            "--history-len",
            "9",
            "settings",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stderr, Vec::<u8>::new());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "Settings updated: require_goal=false, history_len=9\n"
    );

    let output = cli().args(["check", db_arg]).output().unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "OK\n");
    assert_eq!(output.stderr, Vec::<u8>::new());

    let output = cli()
        .args(["settings", db_arg, "--history-len", "11"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "Settings updated: require_goal=false, history_len=11\n"
    );
    cleanup(&parent);
}

#[test]
fn double_dash_reaches_directories_named_like_commands_or_options() {
    let parent = temp_dir("double-dash");
    for name in ["create", "--version", "check"] {
        let output = cli()
            .current_dir(&parent)
            .args(["create", "--", name])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "create {name}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let output = cli()
            .current_dir(&parent)
            .args(["--", name, "check"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "check {name}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8(output.stdout).unwrap(), "OK\n");
    }
    cleanup(&parent);
}

#[test]
fn file_flag_and_double_dash_reach_command_named_directory() {
    let parent = temp_dir("file-flag-check-dir");
    let output = cli()
        .current_dir(&parent)
        .args(["create", "--", "check"])
        .output()
        .unwrap();
    assert!(output.status.success());
    std::fs::write(
        parent.join("req.json"),
        r#"{"goal":"via file","changes":[{"put":"a","value":"1"}]}"#,
    )
    .unwrap();

    let output = cli()
        .current_dir(&parent)
        .args(["--file", "req.json", "--", "check"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(parse_stdout_json(&output), json!({"ok": true, "tx": 1}));

    std::fs::write(parent.join("get.json"), r#"{"get":"a"}"#).unwrap();
    let output = cli()
        .current_dir(&parent)
        .args(["--file", "get.json", "--", "check"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        parse_stdout_json(&output),
        json!({"ok": true, "value": "1"})
    );
    cleanup(&parent);
}

#[test]
fn scan_hides_history_headers_without_counting_them_as_skipped() {
    let dir = create_cli_db("scan-hides-headers");
    for i in 1..=20 {
        drop(write_tx(
            &dir,
            &format!("goal {i}"),
            &format!("k{i:02}"),
            "v",
        ));
    }
    let response = ok_json(&dir, r#"{"scan": {}}"#);
    assert_eq!(response["skipped"], json!(0));
    let items = response["items"].as_array().unwrap();
    for item in items {
        let key = item["key"].as_str().unwrap();
        assert!(!key.ends_with("/0000"), "leaked history header: {key}");
    }
    assert_eq!(items.len(), 40);
    cleanup(&dir);
}

#[test]
fn broken_stdout_pipe_on_refusal_exits_one_quietly() {
    let dir = create_cli_db("broken-pipe-refusal");
    let unknown = "u".repeat(200_000);
    let request = json!({unknown: 1}).to_string();
    let mut child = cli()
        .arg(&dir)
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let mut stdin = child.stdin.take().unwrap();
    drop(stdin.write_all(request.as_bytes()));
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{:?}", output.status.code());
    assert_eq!(output.stderr, Vec::<u8>::new());
    cleanup(&dir);
}

#[test]
fn missing_mark_is_reported_when_open_checkpoint_fails() {
    let dir = create_cli_db("mark-missing-open-fail");
    drop(write_tx(&dir, "first", "a", "1"));

    let data = dir.join("data.db");
    let mut bytes = std::fs::read(&data).unwrap();
    for page in bytes.chunks_mut(4096).skip(2) {
        page[100] ^= 1;
    }
    std::fs::write(&data, bytes).unwrap();

    std::fs::remove_file(dir.join(MARK_FILE)).unwrap();
    let output = cli().arg(&dir).arg("check").output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, Vec::<u8>::new());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("check: "), "{stderr}");
    assert!(
        stderr.contains(
            "warning: confirmation mark was missing (open failed before repair completed)"
        ),
        "{stderr}"
    );

    std::fs::remove_file(dir.join(MARK_FILE)).unwrap();
    let output = cli().arg(&dir).arg("settings").output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, Vec::<u8>::new());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("settings: "), "{stderr}");
    assert!(
        stderr.contains(
            "warning: confirmation mark was missing (open failed before repair completed)"
        ),
        "{stderr}"
    );

    std::fs::remove_file(dir.join(MARK_FILE)).unwrap();
    let output = cli().arg(&dir).arg(r#"{"get": "a"}"#).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stderr, Vec::<u8>::new());
    let value = parse_stdout_json(&output);
    assert_eq!(value["ok"], json!(false));
    assert_eq!(value["error"], json!("storage_error"));
    assert_eq!(value["mark_problem"], json!("missing"));
    cleanup(&dir);
}

#[test]
fn history_returns_not_text_for_invalid_utf8_goal() {
    let dir = create_cli_db("history-not-text");
    let marker = b"goal-marker-for-utf8";
    drop(write_tx(&dir, "goal-marker-for-utf8", "k", "v"));

    let data = dir.join("data.db");
    let mut bytes = std::fs::read(&data).unwrap();
    let mut patched = false;
    for page in bytes.chunks_mut(4096).skip(2) {
        if let Some(pos) = page.windows(marker.len()).position(|w| w == marker) {
            page[pos] = 0xff;
            let crc = crashdb::checksum::crc32c(&page[..4092]);
            page[4092..4096].copy_from_slice(&crc.to_le_bytes());
            patched = true;
            break;
        }
    }
    assert!(patched, "did not find goal marker in data.db");
    std::fs::write(&data, bytes).unwrap();

    let error = err_json(&dir, r#"{"history": "k"}"#, "not_text");
    assert_eq!(
        error,
        json!({
            "ok": false,
            "error": "not_text",
            "message": "Stored history goal is not valid UTF-8"
        })
    );
    cleanup(&dir);
}

#[test]
fn invalid_request_does_not_open_or_repair_database() {
    let dir = create_cli_db("invalid-no-open");
    std::fs::remove_file(dir.join(MARK_FILE)).unwrap();

    for request in [
        r#"{"get":5}"#,
        r#"{"scan":{"from":5}}"#,
        r#"{"history":5}"#,
        r#"{"goal":"g","changes":[]}"#,
        r#"{"goal":"g","changes":[{"put":"k","value":"v","if_vaule":"x"}]}"#,
        r#"{"goal":"g","changes":[{"put":"k","value":"1"},{"delete":"k"}]}"#,
        r#"{"nope":1}"#,
        r"[1,2]",
        r#"{"get":"a","get":"b"}"#,
    ] {
        let value = err_json(&dir, request, "invalid_request");
        assert!(
            value.get("mark_problem").is_none(),
            "request {request} opened DB and reported mark_problem: {value}"
        );
        assert!(
            !dir.join(MARK_FILE).exists(),
            "request {request} recreated data.mark"
        );
    }

    assert_eq!(
        ok_json(&dir, r#"{"get":"k"}"#),
        json!({"ok": true, "value": null, "mark_problem": "missing"})
    );
    cleanup(&dir);
}

#[test]
fn invalid_request_on_missing_dir_returns_invalid_request() {
    let parent = temp_dir("invalid-missing-dir");
    let missing = parent.join("does-not-exist");
    let missing_arg = missing.to_str().unwrap();

    let value = err_json(&missing, r#"{"get":5}"#, "invalid_request");
    assert_eq!(value["message"], json!("get: key must be a string"));

    let request_file = parent.join("bad.json");
    std::fs::write(&request_file, r#"{"scan":{"from":5}}"#).unwrap();
    let output = cli()
        .args([missing_arg, "--file", request_file.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stderr, Vec::<u8>::new());
    let value = parse_stdout_json(&output);
    assert_eq!(value["error"], json!("invalid_request"));

    let output = run_with_stdin(&[missing_arg, "-"], br#"{"history":5}"#);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stderr, Vec::<u8>::new());
    let value = parse_stdout_json(&output);
    assert_eq!(value["error"], json!("invalid_request"));

    let value = err_json(&missing, r#"{"get":"valid"}"#, "storage_error");
    assert_eq!(value["ok"], json!(false));
    assert!(!missing.exists());
    cleanup(&parent);
}

fn assert_oversized_response(output: &Output) {
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stderr, Vec::<u8>::new());
    let value = parse_stdout_json(output);
    assert_eq!(value.get("ok"), Some(&json!(false)));
    assert_eq!(value.get("error"), Some(&json!("invalid_request")));
    assert!(
        value
            .get("message")
            .and_then(Value::as_str)
            .is_some_and(|message| message.contains("exceeds maximum size")),
        "{value}"
    );
}

#[test]
fn oversized_request_from_file_and_stdin_is_rejected() {
    const MAX_BYTES: usize = 16 * 1024 * 1024;
    let dir = create_cli_db("oversized");
    let dir_arg = dir.to_str().unwrap();

    let huge_file = dir.join("huge.json");
    std::fs::write(&huge_file, vec![b' '; MAX_BYTES + 1]).unwrap();
    let output = cli()
        .args([dir_arg, "--file", huge_file.to_str().unwrap()])
        .output()
        .unwrap();
    assert_oversized_response(&output);

    let output = cli()
        .args([dir_arg, "--file", "/dev/zero"])
        .output()
        .unwrap();
    assert_oversized_response(&output);

    let zero_stdin = std::fs::File::open("/dev/zero").unwrap();
    let output = cli()
        .args([dir_arg, "-"])
        .stdin(Stdio::from(zero_stdin))
        .output()
        .unwrap();
    assert_oversized_response(&output);

    let mut invalid_utf8 = vec![0xff; MAX_BYTES + 1];
    invalid_utf8[0] = b'{';
    let mut child = cli()
        .args([dir_arg, "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        if let Err(err) = stdin.write_all(&invalid_utf8) {
            assert_eq!(err.kind(), std::io::ErrorKind::BrokenPipe, "{err}");
        }
    }
    let output = child.wait_with_output().unwrap();
    assert_oversized_response(&output);
    cleanup(&dir);
}

#[test]
fn worst_case_escaped_max_transaction_passes_input_cap() {
    let dir = create_cli_db("worst-case-escaped");
    let escaped_value = "\\u0000".repeat(1024);
    let escaped_goal = "\\u0000".repeat(500);
    let escaped_key_prefix = "\\u0000".repeat(124);
    let mut json_text = format!(r#"{{"goal":"{escaped_goal}","changes":["#);
    for i in 0..1000 {
        if i > 0 {
            json_text.push(',');
        }
        let key_index = format!("{i:04}");
        json_text.push_str(r#"{"put":""#);
        json_text.push_str(&escaped_key_prefix);
        json_text.push_str(&key_index);
        json_text.push_str(r#"","value":""#);
        json_text.push_str(&escaped_value);
        json_text.push_str(r#"","if_value":""#);
        json_text.push_str(&escaped_value);
        json_text.push_str(r#""}"#);
    }
    json_text.push_str("]}");
    assert!(
        json_text.len() > 13_000_000,
        "expected > 13 MB, got {}",
        json_text.len()
    );

    let output = run_with_stdin(&[dir.to_str().unwrap(), "-"], json_text.as_bytes());
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stderr, Vec::<u8>::new());
    let value = parse_stdout_json(&output);
    assert_eq!(
        value["error"],
        json!("condition_failed"),
        "expected request to pass cap and reach DB commit: {value}"
    );
    cleanup(&dir);
}
