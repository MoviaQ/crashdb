#![expect(clippy::print_stdout, reason = "the example reports its measurement")]

use std::error::Error;
use std::path::Path;
use std::time::{Duration, Instant};

use crashdb::db::{Database, Options, Transaction};
use crashdb::disk::{Disk, RealFs};
use crashdb::events::EventLog;
use crashdb::format::Settings;
use crashdb::sim::SimDisk;

const ROUNDS: usize = 7;

fn run<D: Disk>(
    disk: &D,
    commits: u32,
    events: Option<EventLog>,
) -> Result<Duration, Box<dyn Error>> {
    let options = Options {
        events,
        ..Options::default()
    };
    let mut db = Database::create_with(disk, Settings::default(), options)?;
    let start = Instant::now();
    for number in 0..commits {
        let mut transaction = Transaction::new("measure the event journal");
        transaction.put(format!("key{number:08}"), [b'v'; 100]);
        let _tx = db.commit(&transaction)?;
    }
    Ok(start.elapsed())
}

fn median(mut times: Vec<Duration>) -> Option<Duration> {
    times.sort_unstable();
    times.get(times.len() / 2).copied()
}

fn main() -> Result<(), Box<dyn Error>> {
    let Some(dir) = std::env::args().nth(1) else {
        return Err("usage: events_cost <empty directory>".into());
    };
    for (label, recording) in [("off", false), ("on", true)] {
        let mut memory = Vec::new();
        let mut real = Vec::new();
        for round in 0..ROUNDS {
            let log = || recording.then(EventLog::new);
            memory.push(run(&SimDisk::new(1), 20_000, log())?);
            let path = Path::new(&dir).join(format!("{label}-{round}"));
            std::fs::create_dir_all(&path)?;
            real.push(run(&RealFs::new(&path)?, 300, log())?);
        }
        let (memory, real) = (median(memory), median(real));
        println!(
            "recording {label}: 20000 commits in memory {memory:?}, 300 commits on disk {real:?}"
        );
    }
    Ok(())
}
