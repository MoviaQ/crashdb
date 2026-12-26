use std::path::PathBuf;
use std::time::Duration;

use crashdb_bench::config::Config;
use crashdb_bench::engine::{Kind, key, value};
use crashdb_bench::stats::{Spread, percentile};
use crashdb_bench::{measure, report};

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
