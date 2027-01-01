use std::collections::BTreeSet;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use crashdb::db::{Database, DbError, Transaction};
use crashdb::shared::SharedDatabase;
use crashdb::sim::SimDisk;

use crate::model::{Model, Rng, build_transaction, random_options, random_settings};
use crate::trace::{CrashMoment, Phase, TracingDisk};
use crate::verify::{verify_exact_model, verify_one_of};
use crate::{TestResult, env_u64};

const SCENARIOS: u64 = 600;
const THREADED_SCENARIOS: u64 = 200;
const HANG_LIMIT: Duration = Duration::from_secs(30);
const WRITERS: u32 = 6;
const COMMITS_PER_WRITER: u32 = 6;

const MOMENTS: [CrashMoment; 4] = [
    CrashMoment::JournalWriteOrFsync,
    CrashMoment::AfterFsyncBeforeAnswer,
    CrashMoment::AfterAnswerBeforeMark,
    CrashMoment::HalfwayThroughMark,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Survived {
    Nothing,
    Beginning,
    Everything,
}

pub(crate) fn run_single_scenario(seed: u64, moment: CrashMoment) -> TestResult<Survived> {
    let mut rng = Rng(seed ^ 0x6A09_E667_F3BC_C908);
    let settings = random_settings(&mut rng);
    let options = random_options(&mut rng);
    let disk = TracingDisk::new(SimDisk::new(seed));
    let mut db = Database::create_with(&disk, settings, options.clone())?;
    let mut states = vec![Model::new(settings)];
    let context = format!("seed {seed}, group with {moment:?}");

    let mut group = Vec::new();
    let mut expected_ids = Vec::new();
    for _ in 0..rng.range(3, 8) {
        let current = states.last().ok_or("no state")?;
        let (tx, planned, refused) = build_transaction(&mut rng, current, true, true);
        group.push(tx);
        if refused {
            expected_ids.push(None);
        } else {
            let mut next = current.clone();
            expected_ids.push(Some(next.apply(&planned)));
            states.push(next);
        }
    }

    disk.set_phase(Phase::Commit)?;
    let armed = moment != CrashMoment::AfterAnswerBeforeMark;
    if armed {
        let skip = if moment == CrashMoment::JournalWriteOrFsync {
            rng.up_to(1)
        } else {
            0
        };
        disk.arm(moment, skip)?;
    }
    let answers = db.commit_group(&group);
    let hit = disk.take_hit()?;
    if !armed {
        let ids: Vec<Option<u64>> = answers
            .into_iter()
            .map(|answer| match answer {
                Ok(id) => Ok(Some(id)),
                Err(DbError::ConditionFailed { .. }) => Ok(None),
                Err(err) => Err(err),
            })
            .collect::<Result<_, _>>()?;
        if ids != expected_ids {
            return Err(format!(
                "{context}: group answer mismatch (actual {ids:?}, expected {expected_ids:?})"
            )
            .into());
        }
        disk.crash()?;
    }
    drop(db);

    let disk = disk.restart()?;
    let mut db = Database::open_with(&disk, options.clone())
        .map_err(|err| format!("{context}: open after crash failed: {err}"))?;
    let all = states.len().saturating_sub(1);
    let synced = !armed
        || moment == CrashMoment::AfterFsyncBeforeAnswer
        || hit.is_some_and(|hit| hit.in_flight_synced);
    let allowed: Vec<&Model> = if synced {
        states.iter().skip(all).collect()
    } else {
        states.iter().collect()
    };
    let found = verify_one_of(&mut db, &allowed, &context)?;
    let survived = if synced || (all > 0 && found == all) {
        Survived::Everything
    } else if found == 0 {
        Survived::Nothing
    } else {
        Survived::Beginning
    };

    let current = allowed.get(found).ok_or("no state")?;
    let (tx, planned, _) = build_transaction(&mut rng, current, false, false);
    let next = current.with_applied(&planned);
    let _id = db.commit(&tx)?;
    drop(db);
    let mut db = Database::open_with(&disk, options)?;
    verify_exact_model(&mut db, &next, &context)?;
    Ok(survived)
}

pub(crate) fn run_suite() -> TestResult {
    let mut seen = [0_u64; 3];
    for seed in 0..SCENARIOS {
        for moment in MOMENTS {
            let survived = run_single_scenario(seed, moment)?;
            if moment == CrashMoment::JournalWriteOrFsync {
                let slot = seen
                    .get_mut(match survived {
                        Survived::Nothing => 0,
                        Survived::Beginning => 1,
                        Survived::Everything => 2,
                    })
                    .ok_or("no slot")?;
                *slot = slot.saturating_add(1);
            }
        }
    }
    let [nothing, beginning, everything] = seen;
    eprintln!(
        "group report: {SCENARIOS} seeds at {} moments, 0 errors; torn group writes left nothing {nothing}, a beginning {beginning}, everything {everything}",
        MOMENTS.len()
    );
    if nothing == 0 || beginning == 0 {
        return Err("an interrupted group was never cut in the middle".into());
    }
    Ok(())
}

fn key(writer: u32, number: u32) -> Vec<u8> {
    format!("w{writer:02}/{number:02}").into_bytes()
}

fn threaded_scenario(seed: u64) -> TestResult<bool> {
    let mut rng = Rng(seed ^ 0xBB67_AE85_84CA_A73B);
    let options = random_options(&mut rng);
    let disk = TracingDisk::new(SimDisk::new(seed));
    let db = SharedDatabase::new(Database::create_with(
        &disk,
        crashdb::format::Settings::default(),
        options.clone(),
    )?);
    disk.crash_after(u64::try_from(rng.range(1, 160))?)?;
    let confirmed: Vec<u32> = std::thread::scope(|scope| {
        let writers: Vec<_> = (0..WRITERS)
            .map(|writer| {
                let db = &db;
                scope.spawn(move || {
                    (0..COMMITS_PER_WRITER)
                        .take_while(|&number| {
                            let mut tx = Transaction::new("threaded");
                            tx.put(key(writer, number), "v");
                            db.commit(tx).is_ok()
                        })
                        .fold(0_u32, |count, _| count.saturating_add(1))
                })
            })
            .collect();
        writers
            .into_iter()
            .map(|writer| writer.join().map_err(|_panic| "a writer panicked"))
            .collect::<Result<_, _>>()
    })?;
    drop(db);
    let crashed = confirmed.iter().any(|&count| count < COMMITS_PER_WRITER);
    disk.run_into_pending_crash()?;
    let disk = disk.restart()?;
    let mut db = Database::open_with(&disk, options)
        .map_err(|err| format!("seed {seed}: open after threaded crash failed: {err}"))?;
    db.check()?;
    let mut present = BTreeSet::new();
    let mut total = 0_u64;
    for (writer, &confirmed) in (0..WRITERS).zip(&confirmed) {
        let mut found = 0_u32;
        for number in 0..COMMITS_PER_WRITER {
            if db.get(&key(writer, number))?.is_some() {
                if found != number {
                    return Err(format!("seed {seed}: writer {writer} has a gap").into());
                }
                found = found.saturating_add(1);
                let _new = present.insert(key(writer, number));
            }
        }
        if found < confirmed || found > confirmed.saturating_add(1) {
            return Err(format!(
                "seed {seed}: writer {writer} was told {confirmed} commits, found {found}"
            )
            .into());
        }
        total = total.saturating_add(u64::from(found));
    }
    if db.last_tx() != total || u64::try_from(present.len())? != total {
        return Err(format!(
            "seed {seed}: last transaction {} but {total} keys survived",
            db.last_tx()
        )
        .into());
    }
    Ok(crashed)
}

pub(crate) fn run_threaded_suite() -> TestResult {
    within(HANG_LIMIT, threaded_suite)
}

fn within<T>(limit: Duration, body: impl FnOnce() -> T) -> T {
    let (done, finished) = mpsc::channel::<()>();
    let watchdog = std::thread::spawn(move || {
        if finished.recv_timeout(limit) == Err(RecvTimeoutError::Timeout) {
            eprintln!("a writer thread is still waiting after {limit:?}");
            std::process::abort();
        }
    });
    let result = body();
    drop(done);
    drop(watchdog.join());
    result
}

fn threaded_suite() -> TestResult {
    let seeds = match env_u64("CRASHDB_SEED")? {
        Some(seed) => seed..seed.saturating_add(1),
        None => 0..THREADED_SCENARIOS,
    };
    let count = seeds.end.saturating_sub(seeds.start);
    let mut crashed = 0_u64;
    for seed in seeds {
        crashed = crashed.saturating_add(u64::from(threaded_scenario(seed)?));
    }
    eprintln!(
        "threaded crash report: {count} scenarios with {WRITERS} writers, {crashed} cut short by a crash, 0 errors"
    );
    if crashed == 0 && count > 1 {
        return Err("no threaded scenario was interrupted".into());
    }
    Ok(())
}
