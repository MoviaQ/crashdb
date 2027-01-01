use std::path::Path;
use std::sync::mpsc;
use std::thread::ScopedJoinHandle;
use std::time::{Duration, Instant};

use crashdb::db::Database;
use crashdb::disk::RealFs;
use crashdb::format::Settings;

use crate::config::Config;
use crate::engine::{DirGuard, Engine, GroupWriter, Kind, Pair, Result, key, value};
use crate::stats::percentile;
use crate::timed::{Costs, Ledger, TimedDisk};

const LOAD_BATCH: usize = 1000;
const SCATTER_STRIDE: u64 = 7919;

#[derive(Debug)]
pub struct CommitRun {
    pub elapsed: Duration,
    pub latencies: Vec<Duration>,
}

pub fn commits(
    engine: &mut dyn Engine,
    threads: u64,
    total: u64,
    keys: u64,
    generation: u64,
) -> Result<CommitRun> {
    let first_value = generation.checked_mul(total).ok_or("too many commits")?;
    let step = usize::try_from(threads)?;
    let batches = commit_batches(first_value, step, threads, total, keys)?;
    let started = Instant::now();
    let latencies = match engine.group_writer() {
        Some(writer) => at_once(batches, writer)?,
        None => through_one_writer(batches, engine)?,
    };
    Ok(CommitRun {
        elapsed: started.elapsed(),
        latencies,
    })
}

fn commit_batches(
    first_value: u64,
    step: usize,
    threads: u64,
    total: u64,
    keys: u64,
) -> Result<Vec<Vec<Pair>>> {
    let mut batches = Vec::with_capacity(usize::try_from(threads)?);
    for first in 0..threads {
        let mut pairs = Vec::new();
        for number in (first..total).step_by(step) {
            let seed = first_value.checked_add(number).ok_or("too many commits")?;
            pairs.push((key(scattered(number, keys)?), value(seed)));
        }
        batches.push(pairs);
    }
    Ok(batches)
}

fn by_thread(pairs: Vec<Pair>, commit: impl Fn(Pair) -> Result<()>) -> Result<Vec<Duration>> {
    let mut latencies = Vec::with_capacity(pairs.len());
    for pair in pairs {
        let started = Instant::now();
        commit(pair)?;
        latencies.push(started.elapsed());
    }
    Ok(latencies)
}

fn at_once(batches: Vec<Vec<Pair>>, writer: &dyn GroupWriter) -> Result<Vec<Duration>> {
    std::thread::scope(|scope| {
        let workers = batches
            .into_iter()
            .map(|pairs| scope.spawn(move || by_thread(pairs, |pair| writer.commit(pair))))
            .collect();
        gather(workers)
    })
}

fn through_one_writer(batches: Vec<Vec<Pair>>, engine: &mut dyn Engine) -> Result<Vec<Duration>> {
    std::thread::scope(|scope| {
        let (requests, queue) = mpsc::channel::<(Pair, mpsc::Sender<()>)>();
        let workers = batches
            .into_iter()
            .map(|pairs| {
                let requests = requests.clone();
                scope.spawn(move || {
                    by_thread(pairs, |pair| {
                        let (done, answer) = mpsc::channel();
                        requests.send((pair, done))?;
                        Ok(answer.recv()?)
                    })
                })
            })
            .collect();
        drop(requests);
        for (pair, done) in queue {
            engine.write(&[pair])?;
            done.send(())?;
        }
        gather(workers)
    })
}

fn gather(workers: Vec<ScopedJoinHandle<'_, Result<Vec<Duration>>>>) -> Result<Vec<Duration>> {
    let mut all = Vec::new();
    for worker in workers {
        all.extend(
            worker
                .join()
                .map_err(|_panic| "a writer thread panicked")??,
        );
    }
    Ok(all)
}

fn scattered(number: u64, keys: u64) -> Result<u64> {
    number
        .wrapping_mul(SCATTER_STRIDE)
        .checked_rem(keys)
        .ok_or_else(|| "the benchmark needs at least one key".into())
}

fn load_pairs(keys: u64) -> Result<Vec<Pair>> {
    let mut pairs = Vec::with_capacity(usize::try_from(keys)?);
    for number in 0..keys {
        pairs.push((key(number), value(number)));
    }
    Ok(pairs)
}

fn load(engine: &mut dyn Engine, pairs: &[Pair]) -> Result<()> {
    for batch in pairs.chunks(LOAD_BATCH) {
        engine.write(batch)?;
    }
    Ok(())
}

fn read_plan(count: u64, keys: u64) -> Result<Vec<(u64, Pair)>> {
    let mut plan = Vec::with_capacity(usize::try_from(count)?);
    for number in 0..count {
        let wanted = scattered(number, keys)?;
        plan.push((wanted, (key(wanted), value(wanted))));
    }
    Ok(plan)
}

fn reads(engine: &mut dyn Engine, plan: &[(u64, Pair)]) -> Result<Duration> {
    let mut answers = Vec::with_capacity(plan.len());
    let started = Instant::now();
    for (_, (wanted_key, _)) in plan {
        answers.push(engine.get(wanted_key)?);
    }
    let elapsed = started.elapsed();
    for ((wanted, (_, expected)), answer) in plan.iter().zip(answers) {
        if answer.as_deref() != Some(expected.as_slice()) {
            return Err(format!("wrong value for key number {wanted}").into());
        }
    }
    Ok(elapsed)
}

fn scan(engine: &mut dyn Engine, keys: u64) -> Result<Duration> {
    let started = Instant::now();
    let scanned = engine.scan()?;
    let elapsed = started.elapsed();
    if scanned.entries != keys {
        return Err(format!("scan saw {} entries, wanted {keys}", scanned.entries).into());
    }
    Ok(elapsed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Metric {
    Load,
    Startup,
    Reads,
    Scan,
    Commits(u64),
    CommitP50(u64),
    CommitP99(u64),
}

#[derive(Debug, Clone, Copy)]
pub struct Sample {
    pub kind: Kind,
    pub metric: Metric,
    pub value: f64,
}

fn millis(time: Duration) -> f64 {
    time.as_secs_f64() * 1e3
}

fn per_second(count: u64, time: Duration) -> Result<f64> {
    Ok(f64::from(u32::try_from(count)?) / time.as_secs_f64())
}

fn fresh(dir: &Path) -> Result<()> {
    if dir.exists() {
        std::fs::remove_dir_all(dir)?;
    }
    std::fs::create_dir_all(dir)?;
    Ok(())
}

fn reset_loaded(dir: &Path, kind: Kind, pairs: &[Pair]) -> Result<()> {
    fresh(dir)?;
    let mut engine = kind.create(dir)?;
    load(engine.as_mut(), pairs)?;
    engine.close()
}

fn one(config: &Config, kind: Kind, samples: &mut Vec<Sample>) -> Result<()> {
    let pairs = load_pairs(config.keys)?;
    let first_key = key(0);
    let first_value = value(0);
    let plan = read_plan(config.reads, config.keys)?;
    let dir = config.dir.join("run");
    let guard = DirGuard::new(&dir);
    fresh(&dir)?;
    let mut record = |metric, value| {
        samples.push(Sample {
            kind,
            metric,
            value,
        });
    };

    let mut engine = kind.create(&dir)?;
    let started = Instant::now();
    load(engine.as_mut(), &pairs)?;
    record(Metric::Load, millis(started.elapsed()));
    engine.close()?;

    let started = Instant::now();
    let mut engine = kind.open(&dir)?;
    let found = engine.get(&first_key)?;
    record(Metric::Startup, millis(started.elapsed()));
    if found != Some(first_value) {
        return Err("the first key is wrong after a reopen".into());
    }

    let time = reads(engine.as_mut(), &plan)?;
    record(Metric::Reads, per_second(config.reads, time)?);
    record(Metric::Scan, millis(scan(engine.as_mut(), config.keys)?));
    engine.close()?;

    for &threads in &config.threads {
        reset_loaded(&dir, kind, &pairs)?;
        let mut engine = kind.open(&dir)?;
        let run = commits(engine.as_mut(), threads, config.commits, config.keys, 1)?;
        record(
            Metric::Commits(threads),
            per_second(config.commits, run.elapsed)?,
        );
        for (metric, percent) in [
            (Metric::CommitP50(threads), 50),
            (Metric::CommitP99(threads), 99),
        ] {
            let latency = percentile(&run.latencies, percent).ok_or("no commits")?;
            record(metric, millis(latency));
        }
        engine.close()?;
    }
    guard.remove()?;
    Ok(())
}

#[derive(Debug)]
pub struct Part {
    pub name: String,
    pub calls: u64,
    pub millis: f64,
}

#[derive(Debug)]
pub struct Profile {
    pub operation: &'static str,
    pub millis: f64,
    pub parts: Vec<Part>,
}

fn profile(operation: &'static str, elapsed: Duration, costs: Costs) -> Profile {
    let mut inside = Duration::ZERO;
    let mut parts: Vec<Part> = costs
        .into_iter()
        .map(|(name, cost)| {
            inside = inside.saturating_add(cost.time);
            Part {
                name,
                calls: cost.calls,
                millis: millis(cost.time),
            }
        })
        .collect();
    parts.push(Part {
        name: "outside timed disk calls (engine, thread coordination, timer, background sync)"
            .to_owned(),
        calls: 0,
        millis: millis(elapsed.saturating_sub(inside)),
    });
    parts.sort_by(|left, right| right.millis.total_cmp(&left.millis));
    Profile {
        operation,
        millis: millis(elapsed),
        parts,
    }
}

fn profiles(config: &Config) -> Result<Vec<Profile>> {
    let pairs = load_pairs(config.keys)?;
    let first_key = key(0);
    let plan = read_plan(config.reads, config.keys)?;
    let dir = config.dir.join("profile");
    let guard = DirGuard::new(&dir);
    fresh(&dir)?;
    let ledger = Ledger::default();
    let disk = TimedDisk {
        inner: RealFs::new(&dir)?,
        ledger: ledger.clone(),
    };
    let mut result = Vec::new();
    let mut measured = |operation, started: Instant| {
        result.push(profile(operation, started.elapsed(), ledger.take()));
    };

    let mut db = Database::create(&disk, Settings::default())?;
    let _creation = ledger.take();
    let started = Instant::now();
    load(&mut db, &pairs)?;
    measured("load", started);
    db.close()?;
    let _closing = ledger.take();

    let started = Instant::now();
    let mut db = Database::open(&disk)?;
    let _first = db.get(&first_key)?;
    measured("startup", started);

    let started = Instant::now();
    let _elapsed = reads(&mut db, &plan)?;
    measured("point reads", started);

    let started = Instant::now();
    let _elapsed = scan(&mut db, config.keys)?;
    measured("full scan", started);

    let started = Instant::now();
    let _run = commits(&mut db, 1, config.commits, config.keys, 1)?;
    measured("commits, 1 thread", started);

    drop(db);
    guard.remove()?;
    Ok(result)
}

#[derive(Debug)]
pub struct Results {
    pub samples: Vec<Sample>,
    pub profiles: Vec<Profile>,
}

pub fn all(config: &Config) -> Result<Results> {
    let mut samples = Vec::new();
    for repetition in 1..=config.repetitions {
        for kind in Kind::ALL {
            eprintln!(
                "repetition {repetition}/{}: {}",
                config.repetitions,
                kind.name()
            );
            one(config, kind, &mut samples)?;
        }
    }
    Ok(Results {
        samples,
        profiles: profiles(config)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Scanned;

    #[derive(Default)]
    struct Fake {
        batches: Vec<usize>,
        entries: u64,
    }

    impl Engine for Fake {
        fn write(&mut self, batch: &[Pair]) -> Result<()> {
            self.batches.push(batch.len());
            Ok(())
        }

        fn get(&mut self, _key: &[u8]) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }

        fn scan(&mut self) -> Result<Scanned> {
            std::thread::sleep(Duration::from_millis(2));
            Ok(Scanned {
                entries: self.entries,
                bytes: 0,
            })
        }
    }

    #[test]
    fn units_are_milliseconds_and_per_second() {
        assert!((millis(Duration::from_millis(1500)) - 1500.0).abs() < 1e-9);
        let rate = per_second(10, Duration::from_millis(500)).unwrap();
        assert!((rate - 20.0).abs() < 1e-9);
    }

    #[test]
    fn load_writes_full_batches_and_then_the_rest() {
        let mut engine = Fake::default();
        let pairs = load_pairs(2500).unwrap();
        load(&mut engine, &pairs).unwrap();
        assert_eq!(engine.batches, [1000, 1000, 500]);
    }

    #[test]
    fn a_wrong_read_or_a_short_scan_stops_the_benchmark() {
        let mut engine = Fake {
            entries: 4,
            ..Fake::default()
        };
        let plan = read_plan(1, 10).unwrap();
        let wrong = reads(&mut engine, &plan).unwrap_err().to_string();
        assert_eq!(wrong, "wrong value for key number 0");
        let short = scan(&mut engine, 5).unwrap_err().to_string();
        assert_eq!(short, "scan saw 4 entries, wanted 5");
        assert!(scan(&mut engine, 4).unwrap() >= Duration::from_millis(2));
    }

    #[test]
    fn reads_report_the_time_they_took() {
        let dir = std::env::temp_dir().join(format!("crashdb-bench-reads-{}", std::process::id()));
        fresh(&dir).unwrap();
        let mut engine = Kind::Sqlite.create(&dir).unwrap();
        let pairs = load_pairs(10).unwrap();
        load(engine.as_mut(), &pairs).unwrap();
        let plan = read_plan(10, 10).unwrap();
        assert!(reads(engine.as_mut(), &plan).unwrap() > Duration::ZERO);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn closing_crashdb_leaves_no_journal_to_replay() {
        let dir = std::env::temp_dir().join(format!("crashdb-bench-close-{}", std::process::id()));
        fresh(&dir).unwrap();
        let mut engine = Kind::Crashdb.create(&dir).unwrap();
        let pairs = load_pairs(10).unwrap();
        load(engine.as_mut(), &pairs).unwrap();
        let journal = dir.join("data.wal");
        assert!(std::fs::metadata(&journal).unwrap().len() > 0);
        engine.close().unwrap();
        assert_eq!(std::fs::metadata(&journal).unwrap().len(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn thread_runs_reset_to_a_fresh_loaded_database() {
        let dir = std::env::temp_dir().join(format!("crashdb-bench-reset-{}", std::process::id()));
        let pairs = load_pairs(20).unwrap();
        for threads in [1_u64, 4] {
            reset_loaded(&dir, Kind::Crashdb, &pairs).unwrap();
            let mut engine = Kind::Crashdb.open(&dir).unwrap();
            let _run = commits(engine.as_mut(), threads, 8, 20, 1).unwrap();
            engine.close().unwrap();
            let db = Database::open(&RealFs::new(&dir).unwrap()).unwrap();
            assert_eq!(db.last_tx(), 9, "threads={threads}");
            db.close().unwrap();
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn one_removes_the_run_directory_on_error() {
        let dir =
            std::env::temp_dir().join(format!("crashdb-bench-one-fail-{}", std::process::id()));
        let config = Config {
            dir: dir.clone(),
            keys: 0,
            reads: 0,
            commits: 1,
            threads: vec![1],
            repetitions: 1,
        };
        let mut samples = Vec::new();
        assert!(one(&config, Kind::Sqlite, &mut samples).is_err());
        assert!(!dir.join("run").exists());
        drop(std::fs::remove_dir_all(&dir));
    }
}
