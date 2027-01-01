use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use crashdb::wal::WAL_FILE;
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

fn cleanup(dir: &Path) {
    drop(std::fs::remove_dir_all(dir));
}

#[expect(
    clippy::panic,
    reason = "test helper: failure messages must stop the test"
)]
fn parse_ok(output: &Output, context: &str) -> Value {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "{context}: CLI exited with {}, stdout: {stdout}, stderr: {stderr}",
        output.status
    );
    let value: Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|err| panic!("{context}: invalid JSON {stdout:?}: {err}"));
    assert_eq!(
        value.get("ok").and_then(Value::as_bool),
        Some(true),
        "{context}: response not ok: {stdout}"
    );
    value
}

#[expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helper: scan must succeed and match the protocol"
)]
fn scan_prefix(dir: &Path, prefix: &str) -> BTreeMap<String, String> {
    let request = format!(r#"{{"scan":{{"from":"{prefix}"}}}}"#);
    let output = cli().arg(dir).arg(&request).output().unwrap();
    let value = parse_ok(&output, &format!("scan {prefix}"));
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
            let previous = map.insert(key.to_owned(), val.to_owned());
            assert!(previous.is_none(), "duplicate key {key} in scan");
        }
    }
    map
}

fn assert_success(output: &Output, context: &str) {
    assert!(
        output.status.success(),
        "{context}: CLI exited with {}, stdout: {}, stderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[expect(clippy::unwrap_used, reason = "test helper: check must run")]
fn assert_integrity(dir: &Path, context: &str) {
    let output = cli().arg(dir).arg("check").output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{context}: check failed: {stderr}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "OK\n",
        "{context}: unexpected check output"
    );
    assert!(stderr.is_empty(), "{context}: check warning: {stderr}");
}

const CHANGES_PER_TX: usize = 20;
const VALUE_LEN: usize = 500;

fn expected_transaction(prefix: &str, iter: u64) -> BTreeMap<String, String> {
    (0..CHANGES_PER_TX)
        .map(|j| {
            (
                format!("{prefix}{iter:03}/key{j:03}"),
                "x".repeat(VALUE_LEN),
            )
        })
        .collect()
}

fn make_large_transaction(prefix: &str, iter: u64) -> String {
    let parts: Vec<String> = (0..CHANGES_PER_TX)
        .map(|j| {
            format!(
                r#"{{"put":"{prefix}{iter:03}/key{j:03}","value":"{}"}}"#,
                "x".repeat(VALUE_LEN)
            )
        })
        .collect();
    format!(
        r#"{{"goal":"kill test {prefix}{iter}","changes":[{}]}}"#,
        parts.join(",")
    )
}

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, limit: u64) -> u64 {
        self.next_u64()
            .checked_rem(limit.max(1))
            .unwrap_or_default()
    }
}

fn wal_len(dir: &Path) -> u64 {
    std::fs::metadata(dir.join(WAL_FILE)).map_or(0, |meta| meta.len())
}

enum KillMoment {
    Immediate,
    AfterWriteStart { extra_micros: u64 },
}

#[derive(Debug)]
enum Outcome {
    Killed { write_started: bool },
    Completed(Output),
}

fn classify_kill_output(output: Output, write_started: bool) -> Result<Outcome, String> {
    if output.status.success() {
        return Ok(Outcome::Completed(output));
    }
    #[cfg(unix)]
    let killed_by_sigkill = {
        use std::os::unix::process::ExitStatusExt;
        output.status.signal() == Some(9)
    };
    #[cfg(not(unix))]
    let killed_by_sigkill = output.status.code().is_none();
    if killed_by_sigkill {
        Ok(Outcome::Killed { write_started })
    } else {
        Err(format!(
            "unexpected child exit status {}, stdout: {}, stderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ))
    }
}

#[expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "test helper: child process, pipes and exit status must match expected semantics"
)]
fn run_until_kill(dir: &Path, request: &str, moment: &KillMoment) -> Outcome {
    let before = wal_len(dir);
    let mut child = cli()
        .arg(dir)
        .arg(request)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut write_started = false;
    if let KillMoment::AfterWriteStart { extra_micros } = moment {
        for _ in 0..50_000 {
            if child.try_wait().unwrap().is_some() {
                break;
            }
            if wal_len(dir) > before {
                write_started = true;
                break;
            }
            std::thread::sleep(Duration::from_micros(50));
        }
        if write_started && *extra_micros > 0 {
            std::thread::sleep(Duration::from_micros(*extra_micros));
        }
    }
    if child.try_wait().unwrap().is_some() {
        let output = child.wait_with_output().unwrap();
        return Outcome::Completed(output);
    }
    child.kill().unwrap();
    let output = child.wait_with_output().unwrap();
    classify_kill_output(output, write_started).unwrap_or_else(|err| panic!("{err}"))
}

struct Report {
    kills: u32,
    write_phase_kills: u32,
    completed_early: u32,
    fully_present: u32,
    fully_absent: u32,
}

impl Report {
    fn new() -> Self {
        Self {
            kills: 0,
            write_phase_kills: 0,
            completed_early: 0,
            fully_present: 0,
            fully_absent: 0,
        }
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "test helper: counters stay far below the integer limits"
    )]
    fn apply(
        &mut self,
        outcome: Outcome,
        dir: &Path,
        iter: u64,
        expected: &BTreeMap<String, String>,
        committed: &mut BTreeMap<String, String>,
    ) {
        let prefix = format!("tx{iter:03}/");
        match outcome {
            Outcome::Completed(output) => {
                drop(parse_ok(&output, &format!("transaction {iter}")));
                self.completed_early += 1;
                let state = scan_prefix(dir, &prefix);
                assert_eq!(
                    state, *expected,
                    "transaction {iter} completed with wrong contents"
                );
                committed.extend(expected.clone());
            }
            Outcome::Killed { write_started } => {
                self.kills += 1;
                if write_started {
                    self.write_phase_kills += 1;
                }
                let state = scan_prefix(dir, &prefix);
                if state.is_empty() {
                    self.fully_absent += 1;
                } else {
                    assert_eq!(
                        state, *expected,
                        "transaction {iter} was partially visible or had wrong values"
                    );
                    self.fully_present += 1;
                    committed.extend(expected.clone());
                }
            }
        }
        assert_integrity(dir, &format!("transaction {iter}"));
        assert_eq!(
            scan_prefix(dir, "tx"),
            *committed,
            "confirmed state differs after transaction {iter}"
        );
    }

    fn assert_sufficient(&self, label: &str) -> Result<(), String> {
        if self.kills == 0 {
            return Err(format!("{label}: no process was killed while alive"));
        }
        if self.write_phase_kills == 0 {
            return Err(format!(
                "{label}: no process was killed during the journal write"
            ));
        }
        Ok(())
    }

    fn print(&self, label: &str) {
        eprintln!(
            "{label}: {} kills ({} during the journal write), {} completed before the kill, {} fully present, {} fully absent, 0 partial states; kill -9 terminates the process and does not simulate power loss",
            self.kills,
            self.write_phase_kills,
            self.completed_early,
            self.fully_present,
            self.fully_absent
        );
    }
}

fn kill_moments() -> Vec<KillMoment> {
    let mut rng = Rng(0x0036_0000_0000_0001);
    (0..16)
        .map(|_| match rng.below(3) {
            0 => KillMoment::Immediate,
            _ => KillMoment::AfterWriteStart {
                extra_micros: rng.below(500),
            },
        })
        .collect()
}

#[test]
fn kill_during_write_never_leaves_partial_state() {
    let dir = temp_dir("kill-write");
    let output = cli().arg("create").arg(&dir).output().unwrap();
    assert_success(&output, "create");

    let mut report = Report::new();
    let mut committed = BTreeMap::new();
    for (i, moment) in kill_moments().iter().enumerate() {
        let iter = 1 + u64::try_from(i).unwrap();
        let request = make_large_transaction("tx", iter);
        let expected = expected_transaction("tx", iter);
        let outcome = run_until_kill(&dir, &request, moment);
        report.apply(outcome, &dir, iter, &expected, &mut committed);
    }

    report.print("Kill test");
    assert_eq!(report.assert_sufficient("Kill test"), Ok(()));
    cleanup(&dir);
}

#[test]
fn confirmed_transactions_survive_kills() {
    let dir = temp_dir("kill-confirmed");
    let output = cli().arg("create").arg(&dir).output().unwrap();
    assert_success(&output, "create");

    let mut report = Report::new();
    let mut committed = BTreeMap::new();
    let mut confirmed = BTreeMap::new();
    for (i, moment) in kill_moments().iter().enumerate() {
        let confirmed_key = format!("confirmed/{i:03}");
        let confirmed_value = format!("value-{i:03}-{}", "y".repeat(200));
        let request = format!(
            r#"{{"goal":"confirmed {i}","changes":[{{"put":"{confirmed_key}","value":"{confirmed_value}"}}]}}"#
        );
        let output = cli().arg(&dir).arg(&request).output().unwrap();
        drop(parse_ok(&output, &format!("confirmed transaction {i}")));
        let _old = confirmed.insert(confirmed_key, confirmed_value);
        assert_eq!(
            scan_prefix(&dir, "confirmed/"),
            confirmed,
            "confirmed transaction {i} was not stored"
        );

        let iter = u64::try_from(100 + i).unwrap();
        let large = make_large_transaction("tx", iter);
        let expected = expected_transaction("tx", iter);
        let outcome = run_until_kill(&dir, &large, moment);
        report.apply(outcome, &dir, iter, &expected, &mut committed);
        assert_eq!(
            scan_prefix(&dir, "confirmed/"),
            confirmed,
            "confirmed transaction {i} was lost after a kill"
        );
    }

    report.print("Confirmed transactions survive kills");
    assert_eq!(
        report.assert_sufficient("Confirmed transactions survive kills"),
        Ok(())
    );
    cleanup(&dir);
}

#[test]
fn report_assert_sufficient_requires_kills_and_write_phase_kills() {
    let mut report = Report::new();
    assert!(
        report
            .assert_sufficient("empty")
            .unwrap_err()
            .contains("no process was killed while alive")
    );
    report.kills = 1;
    assert!(
        report
            .assert_sufficient("no write phase")
            .unwrap_err()
            .contains("journal write")
    );
    report.write_phase_kills = 1;
    assert_eq!(report.assert_sufficient("ok"), Ok(()));
}

#[cfg(unix)]
#[test]
fn classify_kill_output_distinguishes_completed_sigkill_and_errors() {
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;

    let make = |raw: i32| Output {
        status: ExitStatus::from_raw(raw),
        stdout: Vec::new(),
        stderr: Vec::new(),
    };
    assert!(matches!(
        classify_kill_output(make(0), false),
        Ok(Outcome::Completed(_))
    ));
    assert!(matches!(
        classify_kill_output(make(9), true),
        Ok(Outcome::Killed {
            write_started: true
        })
    ));
    assert!(
        classify_kill_output(make(1 << 8), true)
            .unwrap_err()
            .contains("unexpected child exit status")
    );
    assert!(
        classify_kill_output(make(15), true)
            .unwrap_err()
            .contains("unexpected child exit status")
    );
}
