use std::process::Command;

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

fn cleanup(dir: &std::path::Path) {
    drop(std::fs::remove_dir_all(dir));
}

#[test]
fn prints_version_and_exits_successfully() {
    let output = cli().arg("--version").output().unwrap();

    assert!(output.status.success());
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
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Database created at"));

    // Verify files were created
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

    // Check settings were applied
    let output = cli().arg(&dir).arg("settings").output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("require_goal=false"));
    assert!(stdout.contains("history_len=500"));

    cleanup(&dir);
}

#[test]
fn write_and_read() {
    let dir = temp_dir("write-read");

    // Create database
    let output = cli().arg("create").arg(&dir).output().unwrap();
    assert!(output.status.success());

    // Write with goal
    let output = cli()
        .arg(&dir)
        .arg(r#"{"goal": "test goal", "changes": [{"put": "key1", "value": "value1"}]}"#)
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("\"ok\":true"));
    assert!(stdout.contains("\"tx\":1"));

    // Read back
    let output = cli().arg(&dir).arg(r#"{"get": "key1"}"#).output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("\"ok\":true"));
    assert!(stdout.contains("\"value\":\"value1\""));

    cleanup(&dir);
}

#[test]
fn write_with_condition() {
    let dir = temp_dir("condition");

    // Create database
    let output = cli().arg("create").arg(&dir).output().unwrap();
    assert!(output.status.success());

    // Write initial value
    let output = cli()
        .arg(&dir)
        .arg(r#"{"goal": "initial", "changes": [{"put": "key", "value": "100"}]}"#)
        .output()
        .unwrap();
    assert!(output.status.success());

    // Conditional write: should succeed (value is 100)
    let output = cli()
        .arg(&dir)
        .arg(
            r#"{"goal": "update", "changes": [{"put": "key", "value": "200", "if_value": "100"}]}"#,
        )
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("\"ok\":true"));

    // Conditional write: should fail (value is now 200, expected 100)
    let output = cli()
        .arg(&dir)
        .arg(r#"{"goal": "update2", "changes": [{"put": "key", "value": "300", "if_value": "100"}]}"#)
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("\"ok\":false"));
    assert!(stdout.contains("\"error\":\"condition_failed\""));

    cleanup(&dir);
}

#[test]
fn delete_key() {
    let dir = temp_dir("delete");

    // Create database
    let output = cli().arg("create").arg(&dir).output().unwrap();
    assert!(output.status.success());

    // Write a key
    let output = cli()
        .arg(&dir)
        .arg(r#"{"goal": "test", "changes": [{"put": "key", "value": "value"}]}"#)
        .output()
        .unwrap();
    assert!(output.status.success());

    // Delete it
    let output = cli()
        .arg(&dir)
        .arg(r#"{"goal": "delete", "changes": [{"delete": "key"}]}"#)
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("\"ok\":true"));

    // Verify it's gone
    let output = cli().arg(&dir).arg(r#"{"get": "key"}"#).output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("\"value\":null"));

    cleanup(&dir);
}

#[test]
fn scan_range() {
    let dir = temp_dir("scan");

    // Create database
    let output = cli().arg("create").arg(&dir).output().unwrap();
    assert!(output.status.success());

    // Write several keys
    let output = cli()
        .arg(&dir)
        .arg(r#"{"goal": "test", "changes": [{"put": "a/1", "value": "1"}, {"put": "a/2", "value": "2"}, {"put": "b/1", "value": "3"}]}"#)
        .output()
        .unwrap();
    assert!(output.status.success());

    // Scan range
    let output = cli()
        .arg(&dir)
        .arg(r#"{"scan": {"from": "a/", "to": "b"}}"#)
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("\"ok\":true"));
    assert!(stdout.contains("a/1"));
    assert!(stdout.contains("a/2"));
    assert!(!stdout.contains("b/1"));

    cleanup(&dir);
}

#[test]
fn history_query() {
    let dir = temp_dir("history");

    // Create database
    let output = cli().arg("create").arg(&dir).output().unwrap();
    assert!(output.status.success());

    // Write with goal
    let output = cli()
        .arg(&dir)
        .arg(r#"{"goal": "my goal", "changes": [{"put": "key", "value": "value"}]}"#)
        .output()
        .unwrap();
    assert!(output.status.success());

    // Query history
    let output = cli()
        .arg(&dir)
        .arg(r#"{"history": "key"}"#)
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("\"ok\":true"));
    assert!(stdout.contains("\"found\":true"));
    assert!(stdout.contains("my goal"));

    cleanup(&dir);
}

#[test]
fn check_database() {
    let dir = temp_dir("check");

    // Create database
    let output = cli().arg("create").arg(&dir).output().unwrap();
    assert!(output.status.success());

    // Check it
    let output = cli().arg(&dir).arg("check").output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("OK"));

    cleanup(&dir);
}

#[test]
fn settings_get_and_set() {
    let dir = temp_dir("settings");

    // Create database
    let output = cli().arg("create").arg(&dir).output().unwrap();
    assert!(output.status.success());

    // Get current settings
    let output = cli().arg(&dir).arg("settings").output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("require_goal=true"));
    assert!(stdout.contains("history_len=100000"));

    // Change settings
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
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Settings updated"));

    // Verify changes
    let output = cli().arg(&dir).arg("settings").output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("require_goal=false"));
    assert!(stdout.contains("history_len=1000"));

    cleanup(&dir);
}

#[test]
fn goal_required_error() {
    let dir = temp_dir("goal-required");

    // Create database with require_goal=true (default)
    let output = cli().arg("create").arg(&dir).output().unwrap();
    assert!(output.status.success());

    // Try to write without goal
    let output = cli()
        .arg(&dir)
        .arg(r#"{"changes": [{"put": "key", "value": "value"}]}"#)
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("\"ok\":false"));
    assert!(stdout.contains("\"error\":\"goal_required\""));

    cleanup(&dir);
}

#[test]
fn reserved_key_error() {
    let dir = temp_dir("reserved-key");

    // Create database
    let output = cli().arg("create").arg(&dir).output().unwrap();
    assert!(output.status.success());

    // Try to write to a _history/ key
    let output = cli()
        .arg(&dir)
        .arg(r#"{"goal": "test", "changes": [{"put": "_history/foo", "value": "bar"}]}"#)
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("\"ok\":false"));
    assert!(stdout.contains("\"error\":\"reserved_key\""));

    cleanup(&dir);
}

#[test]
fn invalid_json_error() {
    let dir = temp_dir("invalid-json");

    // Create database
    let output = cli().arg("create").arg(&dir).output().unwrap();
    assert!(output.status.success());

    // Try invalid JSON
    let output = cli().arg(&dir).arg("not json").output().unwrap();
    assert!(!output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("invalid_request"));
    assert!(stdout.contains("Bad JSON"));

    cleanup(&dir);
}

#[test]
fn unknown_field_rejected() {
    let dir = temp_dir("unknown-field");

    let output = cli().arg("create").arg(&dir).output().unwrap();
    assert!(output.status.success());

    let output = cli()
        .arg(&dir)
        .arg(r#"{"goal":"g","changes":[{"put":"k","value":"v","if_vaule":"wrong"}]}"#)
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("invalid_request"));
    assert!(stdout.contains("Unknown field"));

    cleanup(&dir);
}

#[test]
fn wrong_type_rejected() {
    let dir = temp_dir("wrong-type");

    let output = cli().arg("create").arg(&dir).output().unwrap();
    assert!(output.status.success());

    let output = cli()
        .arg(&dir)
        .arg(r#"{"scan":{"from":"a","to":5}}"#)
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("invalid_request"));
    assert!(stdout.contains("scan.to must be a string"));

    cleanup(&dir);
}

#[test]
fn delete_with_value_rejected() {
    let dir = temp_dir("delete-value");

    let output = cli().arg("create").arg(&dir).output().unwrap();
    assert!(output.status.success());

    let output = cli()
        .arg(&dir)
        .arg(r#"{"goal":"g","changes":[{"delete":"k","value":"ignored"}]}"#)
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("invalid_request"));
    assert!(stdout.contains("value field is not allowed"));

    cleanup(&dir);
}

#[test]
fn history_time_is_iso8601() {
    let dir = temp_dir("history-time");

    let output = cli().arg("create").arg(&dir).output().unwrap();
    assert!(output.status.success());

    let output = cli()
        .arg(&dir)
        .arg(r#"{"goal":"test","changes":[{"put":"key","value":"value"}]}"#)
        .output()
        .unwrap();
    assert!(output.status.success());

    let output = cli()
        .arg(&dir)
        .arg(r#"{"history":"key"}"#)
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("\"found\":true"));
    assert!(stdout.contains('T'));
    assert!(stdout.contains('Z'));

    cleanup(&dir);
}
