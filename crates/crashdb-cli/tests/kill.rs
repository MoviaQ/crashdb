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
        if key.starts_with(prefix) {
            drop(map.insert(key.to_owned(), val.to_owned()));
        }
    }
    map
}

fn make_large_transaction_with_prefix(prefix: &str, iter: u64, changes: usize) -> String {
    let mut parts = Vec::new();
    for j in 0..changes {
        let key = format!("{prefix}{iter:03}/key{j:03}");
        let value = "x".repeat(500);
        parts.push(format!(r#"{{"put":"{key}","value":"{value}"}}"#));
    }
    format!(
        r#"{{"goal":"kill test {prefix}{iter}","changes":[{}]}}"#,
        parts.join(",")
    )
}

fn make_large_transaction(iter: u64, changes: usize) -> String {
    make_large_transaction_with_prefix("tx", iter, changes)
}

#[expect(clippy::unwrap_used, reason = "test helper: probe write must succeed")]
fn measure_write_time(dir: &std::path::Path, changes: usize) -> Duration {
    let warmup = make_large_transaction_with_prefix("probe", 0, changes);
    let output = cli().arg(dir).arg(&warmup).output().unwrap();
    assert!(output.status.success());

    let mut min_elapsed = Duration::MAX;
    for sample in 1..=3_u64 {
        let request = make_large_transaction_with_prefix("probe", sample, changes);
        let start = Instant::now();
        let output = cli().arg(dir).arg(&request).output().unwrap();
        let elapsed = start.elapsed();
        assert!(output.status.success());
        min_elapsed = min_elapsed.min(elapsed);
    }
    min_elapsed
}

#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "test helper: fractional delay calculation"
)]
#[test]
fn kill_during_write_never_leaves_partial_state() {
    let dir = temp_dir("kill-write");
    let output = cli().arg("create").arg(&dir).output().unwrap();
    assert!(output.status.success());

    let changes_per_tx = 20;
    let probe_time = measure_write_time(&dir, changes_per_tx);
    eprintln!("Probe write time: {probe_time:?}");

    let mut model: BTreeMap<String, String> = BTreeMap::new();
    let mut fully_present = 0;
    let mut fully_absent = 0;
    let mut actual_kills = 0;

    let fractions = [0.0, 0.05, 0.15, 0.3, 0.5, 0.7, 0.9, 1.1];
    for (i, fraction) in fractions.iter().enumerate() {
        let iter = 1 + i as u64;
        let request = make_large_transaction(iter, changes_per_tx);

        let delay_nanos = (probe_time.as_nanos() as f64 * fraction) as u64;
        let delay = Duration::from_nanos(delay_nanos);

        let mut child = cli()
            .arg(&dir)
            .arg(&request)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();

        if !delay.is_zero() {
            std::thread::sleep(delay);
        }

        let alive_before_kill = child.try_wait().unwrap().is_none();
        if alive_before_kill {
            let kill_result = child.kill();
            assert!(kill_result.is_ok(), "kill failed at iteration {i}");
            actual_kills += 1;
        }
        drop(child.wait());

        let prefix = format!("tx{iter:03}/");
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
                "Partial state at iteration {i} (fraction {fraction}): {tx_keys_present}/{changes_per_tx} keys present"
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

#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "test helper: fractional delay calculation"
)]
#[test]
fn confirmed_transactions_survive_kills() {
    let dir = temp_dir("kill-confirmed");
    let output = cli().arg("create").arg(&dir).output().unwrap();
    assert!(output.status.success());

    let changes_per_tx = 20;
    let probe_time = measure_write_time(&dir, changes_per_tx);

    let mut model: BTreeMap<String, String> = BTreeMap::new();
    let mut actual_kills = 0;

    let fractions = [0.0, 0.1, 0.3, 0.5, 0.7, 0.9, 1.1];
    for (i, fraction) in fractions.iter().enumerate() {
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

        let write_req = make_large_transaction(100 + i as u64, changes_per_tx);
        let delay_nanos = (probe_time.as_nanos() as f64 * fraction) as u64;
        let delay = Duration::from_nanos(delay_nanos);

        let mut child = cli()
            .arg(&dir)
            .arg(&write_req)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();

        if !delay.is_zero() {
            std::thread::sleep(delay);
        }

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
        "Confirmed transactions survive kills: {actual_kills} actual kills, model entries verified"
    );
    assert!(actual_kills > 0, "No write process was ever killed alive");

    cleanup(&dir);
}
