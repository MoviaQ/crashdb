use std::process::{Command, Stdio};
use std::time::Duration;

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

fn random_delay(seed: u64) -> Duration {
    let nanos = (seed % 50_000_000).saturating_add(1_000_000);
    Duration::from_nanos(nanos)
}

#[test]
fn kill_during_write_never_leaves_partial_state() {
    let dir = temp_dir("kill-write");
    let output = cli().arg("create").arg(&dir).output().unwrap();
    assert!(output.status.success());

    let mut confirmed_tx = 0_u64;
    let mut total_kills = 0;

    for i in 0..50_u64 {
        let key_prefix = format!("k{i}");
        let value = format!("v{i}");
        let request = format!(
            r#"{{"goal":"kill test {i}","changes":[{{"put":"{key_prefix}/a","value":"{value}"}},{{"put":"{key_prefix}/b","value":"{value}"}},{{"put":"{key_prefix}/c","value":"{value}"}}]}}"#
        );

        let mut child = cli()
            .arg(&dir)
            .arg(&request)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();

        let delay = random_delay(i + 1);
        std::thread::sleep(delay);

        drop(child.kill());
        drop(child.wait());
        total_kills += 1;

        let output = cli()
            .arg(&dir)
            .arg(format!(r#"{{"scan":{{"from":"{key_prefix}/"}}}}"#))
            .output()
            .unwrap();
        assert!(output.status.success());
        let stdout = String::from_utf8(output.stdout).unwrap();

        let has_a = stdout.contains(&format!("{key_prefix}/a"));
        let has_b = stdout.contains(&format!("{key_prefix}/b"));
        let has_c = stdout.contains(&format!("{key_prefix}/c"));

        if has_a || has_b || has_c {
            assert!(
                has_a && has_b && has_c,
                "Partial state detected for iteration {i}: a={has_a}, b={has_b}, c={has_c}. Output: {stdout}"
            );
            confirmed_tx += 1;
        }
    }

    eprintln!(
        "Kill test: {total_kills} kills, {confirmed_tx} transactions fully present, 0 partial states"
    );

    cleanup(&dir);
}

#[test]
fn confirmed_transactions_survive_kill() {
    let dir = temp_dir("kill-confirmed");
    let output = cli().arg("create").arg(&dir).output().unwrap();
    assert!(output.status.success());

    for i in 0..20_u64 {
        let key = format!("confirmed/{i}");
        let value = format!("value-{i}");
        let request = format!(
            r#"{{"goal":"confirmed {i}","changes":[{{"put":"{key}","value":"{value}"}}]}}"#
        );

        let output = cli().arg(&dir).arg(&request).output().unwrap();
        assert!(output.status.success());
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(stdout.contains("\"ok\":true"));

        let mut child = cli()
            .arg(&dir)
            .arg(r#"{"get":"confirmed/0"}"#)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(1));
        drop(child.kill());
        drop(child.wait());

        let output = cli()
            .arg(&dir)
            .arg(format!(r#"{{"get":"{key}"}}"#))
            .output()
            .unwrap();
        assert!(output.status.success());
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(
            stdout.contains(&value),
            "Confirmed transaction {i} lost after kill. Output: {stdout}"
        );
    }

    eprintln!("Confirmed transactions survive kill: 20/20");

    cleanup(&dir);
}
