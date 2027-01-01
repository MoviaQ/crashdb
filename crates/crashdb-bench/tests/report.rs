use std::path::PathBuf;

use crashdb_bench::config::Config;
use crashdb_bench::engine::Kind;
use crashdb_bench::measure::{Metric, Part, Profile, Results, Sample};
use crashdb_bench::report;

fn config() -> Config {
    Config {
        threads: vec![1],
        ..Config::full(PathBuf::from("unused"))
    }
}

const METRICS: [Metric; 7] = [
    Metric::Commits(1),
    Metric::CommitP50(1),
    Metric::CommitP99(1),
    Metric::Reads,
    Metric::Scan,
    Metric::Startup,
    Metric::Load,
];

fn results(value: impl Fn(Kind, Metric) -> [f64; 2], parts: Vec<Part>) -> Results {
    let mut samples = Vec::new();
    for kind in Kind::ALL {
        for metric in METRICS {
            for value in value(kind, metric) {
                samples.push(Sample {
                    kind,
                    metric,
                    value,
                });
            }
        }
    }
    Results {
        samples,
        profiles: vec![Profile {
            operation: "startup",
            millis: 1000.0,
            parts,
        }],
    }
}

fn part(name: &str, millis: f64) -> Part {
    Part {
        name: name.to_owned(),
        calls: 3,
        millis,
    }
}

#[test]
fn losses_name_the_factor_and_mark_noise() {
    let measured = results(
        |kind, metric| match (kind, metric) {
            (Kind::Crashdb, Metric::Commits(1) | Metric::Scan) => [10.0, 10.0],
            (Kind::Sqlite, Metric::Commits(1)) => [20.0, 20.0],
            (Kind::Sqlite, Metric::Scan) => [5.0, 5.0],
            (Kind::Crashdb, Metric::Load) => [6.0, 10.0],
            (Kind::Sqlite, Metric::Load) => [4.0, 8.0],
            _ => [7.0, 7.0],
        },
        vec![part("x", 1000.0)],
    );
    let text = report::render(&config(), &measured, "machine").unwrap();
    let start = text.find("## Where crashdb loses").unwrap();
    let end = text.find("## Where crashdb spends").unwrap();
    let lines: Vec<_> = text[start..end]
        .lines()
        .filter(|line| line.starts_with("- "))
        .collect();
    assert_eq!(
        lines,
        [
            "- commits/s, 1 thread: 2.00x worse than SQLite",
            "- full scan ms: 2.00x worse than SQLite",
            "- full scan ms: 1.43x worse than LMDB, full sync",
            "- load ms (batches of 1000): 1.33x worse than SQLite (ranges overlap: noise)",
            "- load ms (batches of 1000): 1.14x worse than LMDB, full sync (ranges overlap: noise)",
        ]
    );
    assert!(
        text.contains(
            "| commits/s, 1 thread | 10 (10–10) | 7 (7–7) | 7 (7–7) | 20 (20–20) | 7 (7–7) |"
        ),
        "{text}"
    );
}

#[test]
fn the_goal_is_reached_only_when_every_repetition_beats_sqlite() {
    let config = Config {
        threads: vec![1, 8, 50, 64, 65, 66],
        ..config()
    };
    let mut measured = results(|_, _| [3.0, 3.0], vec![part("x", 1000.0)]);
    for kind in Kind::ALL {
        for (threads, ours, sqlite) in [
            (8, [30.0, 40.0], [10.0, 10.0]),
            (50, [8.0, 8.0], [10.0, 10.0]),
            (64, [9.0, 15.0], [10.0, 10.0]),
            (65, [10.0, 20.0], [10.0, 10.0]),
            (66, [5.0, 10.0], [10.0, 10.0]),
        ] {
            let values = match kind {
                Kind::Crashdb => ours,
                Kind::Sqlite => sqlite,
                _ => [5.0, 5.0],
            };
            for metric in [
                Metric::Commits(threads),
                Metric::CommitP50(threads),
                Metric::CommitP99(threads),
            ] {
                for value in values {
                    measured.samples.push(Sample {
                        kind,
                        metric,
                        value,
                    });
                }
            }
        }
    }
    let text = report::render(&config, &measured, "machine").unwrap();
    for line in [
        "- 8 threads: reached, 3.50x SQLite; 7.00x crashdb without grouping",
        "- 50 threads: not reached, 0.80x SQLite; 1.60x crashdb without grouping",
        "- 64 threads: not decided (ranges overlap), 1.20x SQLite; 2.40x crashdb without grouping",
        "- 65 threads: not decided (ranges overlap), 1.50x SQLite; 3.00x crashdb without grouping",
        "- 66 threads: not decided (ranges overlap), 0.75x SQLite; 1.50x crashdb without grouping",
    ] {
        assert!(text.contains(line), "missing {line:?} in:\n{text}");
    }
    assert!(!text.contains("- 1 threads"), "{text}");
}

#[test]
fn equal_results_are_not_a_loss() {
    let measured = results(|_, _| [3.0, 3.0], vec![part("x", 1000.0)]);
    let text = report::render(&config(), &measured, "machine").unwrap();
    assert!(text.contains("- nowhere in this run"), "{text}");
}

#[test]
fn breakdown_keeps_shares_from_a_tenth_of_a_percent_and_every_sync_and_read() {
    let parts = vec![
        part("big", 250.0),
        part("edge", 1.0),
        part("tiny", 0.5),
        part("a sync", 0.5),
        part("data.mark sync request", 0.1),
        part("data.mark sync check", 0.1),
        part("a read", 0.5),
    ];
    let measured = results(|_, _| [3.0, 3.0], parts);
    let text = report::render(&config(), &measured, "machine").unwrap();
    for line in [
        "| big | 3 | 250.0 | 25.0% |",
        "| edge | 3 | 1.0 | 0.1% |",
        "| a sync | 3 | 0.5 | 0.1% |",
        "| data.mark sync request | 3 | 0.1 | 0.0% |",
        "| data.mark sync check | 3 | 0.1 | 0.0% |",
        "| a read | 3 | 0.5 | 0.1% |",
    ] {
        assert!(text.contains(line), "missing {line} in:\n{text}");
    }
    assert!(!text.contains("| tiny |"), "{text}");
}

#[test]
fn a_missing_measurement_is_an_error() {
    let measured = Results {
        samples: Vec::new(),
        profiles: Vec::new(),
    };
    let error = report::render(&config(), &measured, "machine").unwrap_err();
    assert!(error.to_string().starts_with("no samples of "), "{error}");
}
