use std::error::Error;
use std::time::Instant;

use crashdb::db::{Database, Options, Transaction};
use crashdb::disk::{Disk, DiskFile, RealFile, RealFs};
use crashdb::format::Settings;
use crashdb::wal::WAL_FILE;

const MIB: u64 = 1024 * 1024;
const NEVER: Options = Options {
    cache_frames: 1024,
    checkpoint_bytes: u64::MAX,
    events: None,
};

fn fill(
    disk: &RealFs,
    db: &mut Database<RealFile>,
    next: &mut u64,
    bytes: u64,
) -> Result<u32, Box<dyn Error>> {
    let journal = disk.open(WAL_FILE)?;
    let mut commits = 0_u32;
    while journal.len()? < bytes {
        let mut tx = Transaction::new("measure");
        for _ in 0..100 {
            *next = next.wrapping_add(1);
            let key = next.wrapping_mul(0x9E37_79B9_7F4A_7C15) % 200_000;
            tx.put(format!("key/{key:06}"), vec![7; 400]);
        }
        let _tx = db.commit(&tx)?;
        commits = commits.saturating_add(1);
    }
    Ok(commits)
}

fn main() -> Result<(), Box<dyn Error>> {
    println!("journal MiB | commit ms | checkpoint ms | open ms");
    for size in [1_u32, 4, 16, 64] {
        let dir =
            std::env::temp_dir().join(format!("crashdb-checkpoint-{}-{size}", std::process::id()));
        std::fs::create_dir(&dir)?;
        let disk = RealFs::new(&dir)?;
        let mut db = Database::create_with(&disk, Settings::default(), NEVER)?;
        let mut next = 0;

        let started = Instant::now();
        let commits = fill(
            &disk,
            &mut db,
            &mut next,
            u64::from(size).saturating_mul(MIB),
        )?;
        let commit = started.elapsed().checked_div(commits).ok_or("no commits")?;

        let started = Instant::now();
        db.checkpoint()?;
        let checkpoint = started.elapsed();

        let _commits = fill(
            &disk,
            &mut db,
            &mut next,
            u64::from(size).saturating_mul(MIB),
        )?;
        drop(db);
        let started = Instant::now();
        let db = Database::open_with(&disk, NEVER)?;
        let open = started.elapsed();
        drop(db);
        std::fs::remove_dir_all(&dir)?;

        println!(
            "{size:11} | {:9.2} | {:13.0} | {:7.0}",
            commit.as_secs_f64() * 1e3,
            checkpoint.as_secs_f64() * 1e3,
            open.as_secs_f64() * 1e3,
        );
    }
    Ok(())
}
