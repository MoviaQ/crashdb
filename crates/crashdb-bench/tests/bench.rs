use std::path::PathBuf;
use std::time::Duration;

use crashdb::db::Database;
use crashdb::disk::RealFs;
use crashdb_bench::config::Config;
use crashdb_bench::engine::{Kind, key, value};
use crashdb_bench::stats::{Spread, percentile};
use crashdb_bench::{cli, measure, report};

#[expect(clippy::unwrap_used, reason = "test helper: temp dir setup")]
fn temp_dir(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("crashdb-bench-test-{name}-{}", std::process::id()));
    drop(std::fs::remove_dir_all(&dir));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn tiny(name: &str) -> Config {
    Config {
        dir: temp_dir(name),
        keys: 50,
        reads: 20,
        commits: 16,
        threads: vec![1, 8],
        repetitions: 2,
    }
}

#[test]
fn spread_is_median_and_extremes() {
    let spread = Spread::of(&[5.0, 1.0, 9.0, 3.0, 4.0]).unwrap();
    assert_eq!((spread.min, spread.median, spread.max), (1.0, 4.0, 9.0));
    let even = Spread::of(&[1.0, 2.0, 4.0, 8.0]).unwrap();
    assert!((even.median - 3.0).abs() < f64::EPSILON);
    assert!(Spread::of(&[]).is_none());
}

#[test]
fn percentile_is_nearest_rank() {
    let times: Vec<Duration> = (1..=200).rev().map(Duration::from_millis).collect();
    assert_eq!(percentile(&times, 50), Some(Duration::from_millis(100)));
    assert_eq!(percentile(&times, 99), Some(Duration::from_millis(198)));
    assert_eq!(percentile(&times, 100), Some(Duration::from_millis(200)));
    assert_eq!(percentile(&[], 50), None);
}

#[test]
fn every_engine_keeps_the_same_data_across_a_reopen() {
    for kind in Kind::ALL {
        let dir = temp_dir(&format!("engine-{kind:?}"));
        let mut engine = kind.create(&dir).unwrap();
        let first: Vec<_> = (0..30).map(|n| (key(n), value(n))).collect();
        engine.write(&first).unwrap();
        engine.write(&[(key(7), value(99))]).unwrap();
        drop(engine);

        let mut engine = kind.open(&dir).unwrap();
        assert_eq!(engine.get(&key(7)).unwrap(), Some(value(99)), "{kind:?}");
        assert_eq!(engine.get(&key(8)).unwrap(), Some(value(8)), "{kind:?}");
        assert_eq!(engine.get(&key(1000)).unwrap(), None, "{kind:?}");
        let scanned = engine.scan().unwrap();
        assert_eq!(scanned.entries, 30, "{kind:?}");
        assert_eq!(
            scanned.bytes,
            30 * (key(0).len() + value(0).len()),
            "{kind:?}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn every_concurrent_commit_is_written() {
    for kind in Kind::ALL {
        let dir = temp_dir(&format!("threads-{kind:?}"));
        let mut engine = kind.create(&dir).unwrap();
        let run = measure::commits(engine.as_mut(), 8, 40, 100, 1).unwrap();
        assert_eq!(run.latencies.len(), 40, "{kind:?}");
        assert_eq!(engine.scan().unwrap().entries, 40, "{kind:?}");
        let before = engine.get(&key(0)).unwrap();
        let _second = measure::commits(engine.as_mut(), 8, 40, 100, 2).unwrap();
        assert_ne!(
            engine.get(&key(0)).unwrap(),
            before,
            "a run repeats old values: {kind:?}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn report_has_every_measurement_and_the_time_breakdown() {
    let config = tiny("report");
    let results = measure::all(&config).unwrap();
    let text = report::render(&config, &results, "test machine").unwrap();
    for part in [
        "test machine",
        "synchronous=FULL",
        "commits/s, 1 thread",
        "commits/s, 8 threads",
        "point reads/s",
        "full scan",
        "startup",
        "load",
        "Performance goal",
        "Where crashdb loses",
        "Where crashdb spends its time",
        "data.wal sync",
        "data.db read",
    ] {
        assert!(text.contains(part), "missing {part:?} in:\n{text}");
    }
    for kind in Kind::ALL {
        assert!(text.contains(kind.name()), "missing {kind:?}");
    }
    std::fs::remove_dir_all(&config.dir).unwrap();
}

#[test]
fn only_the_history_off_engine_turns_history_off() {
    for (kind, history_len) in [(Kind::Crashdb, 100_000), (Kind::CrashdbNoHistory, 0)] {
        let dir = temp_dir(&format!("history-{kind:?}"));
        drop(kind.create(&dir).unwrap());
        let db = Database::open(&RealFs::new(&dir).unwrap()).unwrap();
        assert_eq!(
            db.superblock().settings.history_len,
            history_len,
            "{kind:?}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn only_grouped_crashdb_takes_commits_from_many_threads_at_once() {
    for kind in Kind::ALL {
        let dir = temp_dir(&format!("group-{kind:?}"));
        let engine = kind.create(&dir).unwrap();
        assert_eq!(
            engine.group_writer().is_some(),
            matches!(kind, Kind::Crashdb | Kind::CrashdbNoHistory),
            "{kind:?}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn lmdb_has_room_for_more_than_its_default_map() {
    let dir = temp_dir("lmdb-map");
    let mut engine = Kind::Lmdb.create(&dir).unwrap();
    engine.write(&[(key(1), vec![1; 32 << 20])]).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn arguments_choose_the_size_and_the_report_file() {
    let parse =
        |arguments: &[&str]| cli::parse(arguments.iter().map(Into::into), PathBuf::from("data"));
    let (full, target) = parse(&[]).unwrap();
    assert_eq!(full, Config::full(PathBuf::from("data")));
    assert_eq!(target, None);
    let (quick, target) = parse(&["--quick", "out.md"]).unwrap();
    assert_eq!(
        quick,
        Config {
            dir: PathBuf::from("data"),
            keys: 2000,
            reads: 2000,
            commits: 100,
            threads: vec![1, 8, 50],
            repetitions: 2,
        }
    );
    assert_eq!(target, Some(PathBuf::from("out.md")));
    assert_eq!(
        parse(&["a.md", "b.md"]).unwrap_err().to_string(),
        cli::USAGE
    );
    assert_eq!(parse(&["--help"]).unwrap_err().to_string(), cli::USAGE);
}

#[test]
fn the_report_is_written_to_the_file_and_the_data_is_removed() {
    let config = tiny("execute");
    let target = config.dir.with_extension("md");
    cli::execute(&config, Some(&target)).unwrap();
    assert!(
        std::fs::read_to_string(&target)
            .unwrap()
            .contains("## Results")
    );
    assert!(!config.dir.exists());
    std::fs::remove_file(&target).unwrap();
}

#[test]
fn a_wrong_argument_fails_the_program_with_its_usage() {
    let dir = temp_dir("usage");
    std::fs::write(
        dir.join("target"),
        "a file, so a benchmark cannot start here",
    )
    .unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_crashdb-bench"))
        .arg("--nope")
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(text.contains(cli::USAGE), "{text}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn lmdb_settings_describe_the_system_they_run_on() {
    let full = Kind::Lmdb.settings();
    assert!(full.contains("map_size=1 GiB"), "{full}");
    assert_eq!(
        full.contains("`force_sync`"),
        cfg!(target_os = "macos"),
        "{full}"
    );
    let shipped = Kind::LmdbAsShipped.settings();
    assert!(shipped.contains("map_size=1 GiB"), "{shipped}");
    assert_eq!(
        shipped.contains("weaker"),
        cfg!(target_os = "macos"),
        "{shipped}"
    );
}

#[test]
fn execute_removes_the_data_directory_when_measurement_fails() {
    let config = Config {
        keys: 0,
        reads: 0,
        ..tiny("execute-fail")
    };
    let error = cli::execute(&config, None).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("the first key is wrong after a reopen"),
        "{error}"
    );
    assert!(!config.dir.exists(), "data directory was left behind");
}
