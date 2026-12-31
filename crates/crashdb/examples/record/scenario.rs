use crashdb::db::{Database, DbError, Options, Transaction};
use crashdb::events::EventLog;
use crashdb::format::Settings;
use crashdb::sim::{Fault, SimDisk};

pub(crate) fn record(seed: u64) -> Result<String, DbError> {
    let log = EventLog::new();
    let options = Options {
        cache_frames: 4,
        checkpoint_bytes: 2_000,
        events: Some(log.clone()),
    };
    let disk = SimDisk::new(seed);
    let mut db = Database::create_with(&disk, Settings::default(), options.clone())?;
    let mut state = seed;
    let mut next = move |choices: u64| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (state >> 33).checked_rem(choices).unwrap_or(0)
    };
    let cut = disk
        .operations()?
        .saturating_add(10)
        .saturating_add(next(60));
    disk.inject(cut, Fault::Crash)?;
    for number in 0_u64.. {
        let mut transaction = Transaction::new(format!("step {number}"));
        let key = format!("account-{}", next(8));
        if next(5) == 0 {
            transaction.delete(key);
        } else {
            transaction.put(key, format!("balance {}", next(1_000)));
        }
        match db.commit(&transaction) {
            Ok(_) => {}
            Err(_) if disk.is_crashed()? => break,
            Err(err) => return Err(err),
        }
    }
    log.crash();
    drop(db);
    let disk = disk.restart()?;
    Database::open_with(&disk, options)?.close()?;
    Ok(log.to_jsonl())
}
