use std::collections::BTreeMap;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_crashdb-cli"))
}

#[expect(clippy::panic, reason = "test helper: temp dir creation must succeed")]
fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("crashdb-kill-test-{name}-{}", std::process::id()));
    drop(std::fs::remove_dir_all(&dir));
    std::fs::create_dir_all(&dir)
        .unwrap_or_else(|e| panic!("failed to create temp dir {}: {e}", dir.display()));
    dir
}

fn cleanup(dir: &std::path::Path) {
    drop(std::fs::remove_dir_all(dir));
}

#[expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helper: scan must succeed"
)]
fn scan_prefix(dir: &std::path::Path, prefix: &str) -> BTreeMap<String, String> {
    let request = format!(r#"{{"scan":{{"from":"{prefix}"}}}}"#);
    let output = cli().arg(dir).arg(&request).output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let value: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        value.get("ok").and_then(Value::as_bool),
        Some(true),
        "scan returned ok=false: {stdout}"
    );
    let items = value
        .get("items")
        .and_then(Value::as_array)
        .expect("scan response missing items array");
    let mut map = BTreeMap::new();
    for item in items {
        let key = item
            .get("key")
            .and_then(Value::as_str)
            .expect("item missing key");
        let val = item
            .get("value")
            .and_then(Value::as_str)
            .expect("item missing value");
        drop(map.insert(key.to_owned(), val.to_owned()));
    }
    map
}

fn make_large_transaction(iter: u64, changes: usize) -> String {
    let mut parts = Vec::new();
    for j in 0..changes {
        let key = format!("tx{iter:03}/key{j:03}");
        let value = "x".repeat(500);
        parts.push(format!(r#"{{"put":"{key}","value":"{value}"}}"#));
    }
    format!(
        r#"{{"goal":"kill test {iter}","changes":[{}]}}"#,
        parts.join(",")
    )
}

#[test]
fn kill_during_write_never_leaves_partial_state() {
    let dir = temp_dir("kill-write");
    let output = cli().arg("create").arg(&dir).output().unwrap();
    assert!(output.status.success());

    let mut model: BTreeMap<String, String> = BTreeMap::new();
    let changes_per_tx = 20;
    let mut fully_present = 0;
    let mut fully_absent = 0;
    let mut actual_kills = 0;

    for i in 0..15_u64 {
        let request = make_large_transaction(i, changes_per_tx);

        let start = Instant::now();
        let mut child = cli()
            .arg(&dir)
            .arg(&request)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();

        let delay = Duration::from_millis(20 + (i % 40));
        std::thread::sleep(delay);

        let alive_before_kill = child.try_wait().unwrap().is_none();
        if alive_before_kill {
            let kill_result = child.kill();
            assert!(kill_result.is_ok(), "kill failed at iteration {i}");
            actual_kills += 1;
        }
        drop(child.wait());
        let elapsed = start.elapsed();

        let prefix = format!("tx{i:03}/");
        let state = scan_prefix(&dir, &prefix);
        let tx_keys_present = state.len();

        if tx_keys_present == 0 {
            fully_absent += 1;
        } else if tx_keys_present == changes_per_tx {
            fully_present += 1;
            for (k, v) in state {
                drop(model.insert(k, v));
            }
        } else {
            panic!(
                "Partial state at iteration {i}: {tx_keys_present}/{changes_per_tx} keys present. Elapsed: {elapsed:?}"
            );
        }

        let confirmed_state = scan_prefix(&dir, "tx");
        for (key, value) in &model {
            assert_eq!(
                confirmed_state.get(key),
                Some(value),
                "Previously confirmed key {key} lost at iteration {i}"
            );
        }
    }

    eprintln!(
        "Kill test: {actual_kills} actual kills, {fully_present} fully present, {fully_absent} fully absent, 0 partial states"
    );
    assert!(actual_kills > 0, "No process was ever killed alive");
    assert!(fully_present > 0, "No transaction was ever fully present");
    assert!(fully_absent > 0, "No transaction was ever fully absent");

    cleanup(&dir);
}

#[test]
fn confirmed_transactions_survive_kills() {
    let dir = temp_dir("kill-confirmed");
    let output = cli().arg("create").arg(&dir).output().unwrap();
    assert!(output.status.success());

    let mut model: BTreeMap<String, String> = BTreeMap::new();
    let mut actual_kills = 0;

    for i in 0..10_u64 {
        let key = format!("confirmed/{i:03}");
        let value = format!("value-{i:03}-{}", "y".repeat(200));
        let request = format!(
            r#"{{"goal":"confirmed {i}","changes":[{{"put":"{key}","value":"{value}"}}]}}"#
        );

        let output = cli().arg(&dir).arg(&request).output().unwrap();
        assert!(output.status.success());
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(stdout.contains("\"ok\":true"));
        drop(model.insert(key, value));

        let write_req = make_large_transaction(100 + i, 15);
        let mut child = cli()
            .arg(&dir)
            .arg(&write_req)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(25 + (i % 30)));
        let alive = child.try_wait().unwrap().is_none();
        if alive {
            let kill_result = child.kill();
            assert!(kill_result.is_ok(), "kill failed at iteration {i}");
            actual_kills += 1;
        }
        drop(child.wait());

        let state = scan_prefix(&dir, "confirmed/");
        for (k, v) in &model {
            assert_eq!(
                state.get(k),
                Some(v),
                "Confirmed key {k} lost after kill at iteration {i}"
            );
        }
    }

    eprintln!(
        "Confirmed transactions survive kills: {actual_kills} actual kills, 10/10 model entries verified"
    );
    assert!(actual_kills > 0, "No write process was ever killed alive");

    cleanup(&dir);
}
