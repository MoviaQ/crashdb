use std::fmt::Write;

use crate::config::Config;
use crate::engine::{Kind, Result};
use crate::measure::{Metric, Results};
use crate::stats::Spread;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Better {
    Higher,
    Lower,
}

struct Row {
    label: String,
    metric: Metric,
    better: Better,
    digits: usize,
}

fn rows(config: &Config) -> Vec<Row> {
    let row = |label: String, metric, better, digits| Row {
        label,
        metric,
        better,
        digits,
    };
    let mut rows = Vec::new();
    for &threads in &config.threads {
        let plural = if threads == 1 { "" } else { "s" };
        let named = |what: &str| format!("{what}, {threads} thread{plural}");
        rows.push(row(
            named("commits/s"),
            Metric::Commits(threads),
            Better::Higher,
            0,
        ));
        rows.push(row(
            named("commit p50 ms"),
            Metric::CommitP50(threads),
            Better::Lower,
            2,
        ));
        rows.push(row(
            named("commit p99 ms"),
            Metric::CommitP99(threads),
            Better::Lower,
            2,
        ));
    }
    rows.extend([
        row("point reads/s".to_owned(), Metric::Reads, Better::Higher, 0),
        row("full scan ms".to_owned(), Metric::Scan, Better::Lower, 2),
        row(
            "startup ms (open and first read)".to_owned(),
            Metric::Startup,
            Better::Lower,
            2,
        ),
        row(
            "load ms (batches of 1000)".to_owned(),
            Metric::Load,
            Better::Lower,
            0,
        ),
    ]);
    rows
}

fn spread(results: &Results, kind: Kind, metric: Metric) -> Result<Spread> {
    let values: Vec<f64> = results
        .samples
        .iter()
        .filter(|sample| sample.kind == kind && sample.metric == metric)
        .map(|sample| sample.value)
        .collect();
    Spread::of(&values).ok_or_else(|| format!("no samples of {metric:?} for {kind:?}").into())
}

fn goal(out: &mut String, config: &Config, results: &Results) -> Result<()> {
    writeln!(
        out,
        "## Performance goal\n\nDecision 0011: with many writers at once, commit small transactions faster than SQLite at the same durability. Factors compare median commits per second.\n"
    )?;
    for &threads in config.threads.iter().filter(|&&threads| threads > 1) {
        let metric = Metric::Commits(threads);
        let ours = spread(results, Kind::Crashdb, metric)?;
        let sqlite = spread(results, Kind::Sqlite, metric)?;
        let ungrouped = spread(results, Kind::CrashdbUngrouped, metric)?;
        let verdict = if ours.min > sqlite.max {
            "reached"
        } else if ours.max < sqlite.min {
            "not reached"
        } else {
            "not decided (ranges overlap)"
        };
        writeln!(
            out,
            "- {threads} threads: {verdict}, {:.2}x SQLite; {:.2}x crashdb without grouping",
            ours.median / sqlite.median,
            ours.median / ungrouped.median
        )?;
    }
    writeln!(out)?;
    Ok(())
}

fn losses(out: &mut String, config: &Config, results: &Results) -> Result<()> {
    writeln!(
        out,
        "## Where crashdb loses\n\nMedians of `crashdb` (history on) against SQLite and LMDB with full sync. A difference is marked as noise when the ranges of the repetitions overlap.\n"
    )?;
    let mut lost = 0_u32;
    for row in rows(config) {
        let ours = spread(results, Kind::Crashdb, row.metric)?;
        for other in [Kind::Sqlite, Kind::Lmdb] {
            let theirs = spread(results, other, row.metric)?;
            let factor = match row.better {
                Better::Higher => theirs.median / ours.median,
                Better::Lower => ours.median / theirs.median,
            };
            if factor <= 1.0 {
                continue;
            }
            let noise = if ours.min <= theirs.max && theirs.min <= ours.max {
                " (ranges overlap: noise)"
            } else {
                ""
            };
            writeln!(
                out,
                "- {}: {factor:.2}x worse than {}{noise}",
                row.label,
                other.name()
            )?;
            lost = lost.saturating_add(1);
        }
    }
    if lost == 0 {
        writeln!(out, "- nowhere in this run")?;
    }
    Ok(())
}

fn breakdown(out: &mut String, results: &Results) -> Result<()> {
    writeln!(
        out,
        "\n## Where crashdb spends its time\n\nOne extra run of `crashdb` with every disk call timed. `data.mark sync request` only hands the sync to a background thread. The row outside timed disk calls is what is left of the total: it holds engine work, thread coordination, the timer itself and the background sync of the mark.\n"
    )?;
    for profile in &results.profiles {
        writeln!(
            out,
            "### {} ({:.1} ms in total)\n\n| part | calls | ms | share |\n|---|---:|---:|---:|",
            profile.operation, profile.millis
        )?;
        for part in &profile.parts {
            let share = part.millis / profile.millis * 100.0;
            if share >= 0.1 || part.name.contains("sync") || part.name.ends_with("read") {
                writeln!(
                    out,
                    "| {} | {} | {:.1} | {share:.1}% |",
                    part.name, part.calls, part.millis
                )?;
            }
        }
        writeln!(out)?;
    }
    Ok(())
}

pub fn render(config: &Config, results: &Results, machine: &str) -> Result<String> {
    let mut out = String::new();
    writeln!(
        out,
        "# Benchmark: crashdb, SQLite, LMDB\n\n## Setup\n\n{machine}\n\n- data: {} keys of 16 bytes with values of 100 bytes\n- commit runs: {} transactions of one overwrite of an existing key, split among the threads\n- point reads: {} keys in scattered order, one thread\n- repetitions: {}; every cell is `median (min–max)`\n- keys, values, and expected read answers are precomputed and checked outside the timed regions\n- each thread-count commit run starts from a freshly created, loaded, closed, and reopened database so rows do not share a growing state\n- `crashdb` and `crashdb, history off`: every thread calls commit itself and commits waiting at the same time share one `fsync`\n- the other databases: threads queue their transactions first-in first-out to one writer, nothing groups commits\n- latency of a commit includes waiting for the writer or for the group\n- before startup every database is closed the normal way; crashdb and SQLite then move their journal into the data file, so startup has no crash to recover from\n- startup and reads run with a warm operating system cache\n",
        config.keys, config.commits, config.reads, config.repetitions
    )?;
    for kind in Kind::ALL {
        writeln!(out, "- **{}**: {}", kind.name(), kind.settings())?;
    }
    write!(out, "\n## Results\n\n| measure |")?;
    for kind in Kind::ALL {
        write!(out, " {} |", kind.name())?;
    }
    writeln!(out, "\n|---|{}", "---:|".repeat(Kind::ALL.len()))?;
    for row in rows(config) {
        write!(out, "| {} |", row.label)?;
        for kind in Kind::ALL {
            let cell = spread(results, kind, row.metric)?;
            let digits = row.digits;
            write!(
                out,
                " {:.digits$} ({:.digits$}–{:.digits$}) |",
                cell.median, cell.min, cell.max
            )?;
        }
        writeln!(out)?;
    }
    writeln!(out)?;
    goal(&mut out, config, results)?;
    losses(&mut out, config, results)?;
    breakdown(&mut out, results)?;
    Ok(out)
}
