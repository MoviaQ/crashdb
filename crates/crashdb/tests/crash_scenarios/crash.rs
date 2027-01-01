use std::collections::BTreeMap;
use std::fmt;
use std::io::ErrorKind;

use crashdb::db::{Database, DbError, Options, Transaction};
use crashdb::format::Settings;
use crashdb::sim::SimDisk;
use crashdb::store::StoreError;

use crate::model::{
    Model, PlannedChange, PlannedTx, Rng, build_transaction, random_options, random_settings,
};
use crate::trace::{CrashMoment, Hit, Phase, TracingDisk, TracingFile};
use crate::verify::{verify_crash_state, verify_exact_model};
use crate::{TestResult, env_u64, format_seeds};

const DEFAULT_CRASH_SCENARIOS: u64 = 1_000;

#[derive(Debug, Default)]
struct CrashReport {
    scenarios: u64,
    seeds: Vec<u64>,
    hits: BTreeMap<CrashMoment, u64>,
    multi_crashes: u64,
    mark_warnings: u64,
}

impl CrashReport {
    fn record_hit(&mut self, moment: CrashMoment) {
        let entry = self.hits.entry(moment).or_insert(0);
        *entry = entry.saturating_add(1);
    }
}

impl fmt::Display for CrashReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "crash report: {} scenarios ({}), {} multi-crash startups, {} mark warnings, 0 errors",
            self.scenarios,
            format_seeds(&self.seeds),
            self.multi_crashes,
            self.mark_warnings
        )?;
        for moment in CrashMoment::ALL {
            let count = self.hits.get(&moment).copied().unwrap_or(0);
            writeln!(f, "  - {:52} {count}", moment.label())?;
        }
        Ok(())
    }
}

fn run_create_scenario(seed: u64, rng: &mut Rng, report: &mut CrashReport) -> TestResult {
    let settings = random_settings(rng);
    let options = random_options(rng);
    let disk = TracingDisk::new(SimDisk::new(seed));
    let skip = rng.up_to(11);
    disk.set_phase(Phase::Create)?;
    disk.arm(CrashMoment::CreateDatabase, skip)?;
    let _outcome = Database::create_with(&disk, settings, options.clone());
    let hit = disk.take_hit()?;
    if hit.is_none() {
        let fallback = TracingDisk::new(SimDisk::new(seed));
        fallback.set_phase(Phase::Create)?;
        fallback.arm(CrashMoment::CreateDatabase, 0)?;
        let _outcome = Database::create_with(&fallback, settings, options.clone());
        let fallback_hit = fallback.take_hit()?.ok_or("create crash did not trigger")?;
        return verify_created_after_crash(
            seed,
            &fallback,
            settings,
            options,
            fallback_hit,
            report,
        );
    }
    if let Some(hit) = hit {
        verify_created_after_crash(seed, &disk, settings, options, hit, report)?;
    }
    Ok(())
}

fn verify_created_after_crash(
    seed: u64,
    disk: &TracingDisk,
    settings: Settings,
    options: Options,
    hit: Hit,
    report: &mut CrashReport,
) -> TestResult {
    let ctx = format!("seed {seed}, {:?} op {}", hit.moment, hit.op_index);
    report.record_hit(hit.moment);
    let disk = disk.restart()?;
    disk.set_phase(Phase::Idle)?;
    let empty = Model::new(settings);
    let mut db = match Database::open_with(&disk, options.clone()) {
        Ok(db) => db,
        Err(DbError::Store(StoreError::Unfinished)) => {
            Database::create_with(&disk, settings, options)
                .map_err(|err| format!("{ctx}: retry create after Unfinished failed: {err}"))?
        }
        Err(DbError::Io(err) | DbError::Store(StoreError::Io(err)))
            if err.kind() == ErrorKind::NotFound =>
        {
            Database::create_with(&disk, settings, options)
                .map_err(|err| format!("{ctx}: retry create after NotFound failed: {err}"))?
        }
        Err(err) => return Err(format!("{ctx}: unexpected open error: {err}").into()),
    };
    verify_exact_model(&mut db, &empty, &ctx)?;
    let mut tx = Transaction::new("after create recovery");
    tx.put("first", "ok");
    let tx_id = db.commit(&tx)?;
    if tx_id != 1 {
        return Err(format!("{ctx}: expected tx_id 1 after create, got {tx_id}").into());
    }
    Ok(())
}

fn commit_tx(
    db: &mut Database<TracingFile>,
    disk: &TracingDisk,
    rng: &mut Rng,
    model: &mut Model,
    force_condition: bool,
) -> TestResult {
    let (tx, planned, expected_fail) = build_transaction(rng, model, true, force_condition);
    disk.set_phase(Phase::Commit)?;
    let result = db.commit(&tx);
    if expected_fail {
        if !matches!(result, Err(DbError::ConditionFailed { .. })) {
            return Err(format!("expected ConditionFailed, got {result:?}").into());
        }
        return Ok(());
    }
    let tx_id = result?;
    let expected_id = model.apply(&planned);
    if tx_id != expected_id {
        return Err(format!("expected tx_id {expected_id}, got {tx_id}").into());
    }
    Ok(())
}

fn trigger_checkpoint_crash(
    seed: u64,
    moment: CrashMoment,
    skip: usize,
    rng: &mut Rng,
    db: &mut Database<TracingFile>,
    disk: &TracingDisk,
    model: &mut Model,
) -> TestResult<Hit> {
    let (tx, planned, _) = build_transaction(rng, model, false, false);
    let checkpoint_tx_ok = db.commit(&tx)?;
    let expected_id = model.apply(&planned);
    if checkpoint_tx_ok != expected_id {
        return Err(
            format!("seed {seed}: expected tx {expected_id}, got {checkpoint_tx_ok}").into(),
        );
    }
    let mut tx_big = Transaction::new("grow tree for checkpoint");
    let mut planned_big = PlannedTx {
        goal: "grow tree for checkpoint".to_owned(),
        changes: Vec::new(),
    };
    let fill = u8::try_from(rng.range(1, 254)).unwrap_or(1);
    for i in 0..8_u32 {
        let key = format!("cp/{i:02}").into_bytes();
        let value = vec![fill.wrapping_add(u8::try_from(i).unwrap_or(0)); rng.range(128, 700)];
        tx_big.put(key.clone(), value.clone());
        planned_big.changes.push(PlannedChange {
            key,
            value: Some(value),
        });
    }
    let big_id = db.commit(&tx_big)?;
    let expected_big = model.apply(&planned_big);
    if big_id != expected_big {
        return Err(format!("seed {seed}: expected tx {expected_big}, got {big_id}").into());
    }
    disk.set_phase(Phase::Checkpoint)?;
    disk.arm(moment, skip)?;
    let _outcome = db.checkpoint();
    if let Some(hit) = disk.take_hit()? {
        return Ok(hit);
    }
    disk.set_phase(Phase::Checkpoint)?;
    disk.arm(moment, 0)?;
    let _outcome = db.checkpoint();
    disk.take_hit()?
        .ok_or_else(|| format!("seed {seed}: {moment:?} did not trigger").into())
}

fn trigger_recovery_crash(
    seed: u64,
    skip: usize,
    options: Options,
    disk: &TracingDisk,
) -> TestResult<(TracingDisk, Hit)> {
    let recovered_disk = disk.restart()?;
    recovered_disk.set_phase(Phase::Recovery)?;
    recovered_disk.arm(CrashMoment::DuringRecovery, skip)?;
    let _outcome = Database::open_with(&recovered_disk, options.clone());
    if let Some(hit) = recovered_disk.take_hit()? {
        return Ok((recovered_disk, hit));
    }
    let retry_disk = recovered_disk.restart()?;
    retry_disk.set_phase(Phase::Recovery)?;
    retry_disk.arm(CrashMoment::DuringRecovery, 0)?;
    let _outcome = Database::open_with(&retry_disk, options);
    let hit = retry_disk
        .take_hit()?
        .ok_or_else(|| format!("seed {seed}: DuringRecovery did not trigger"))?;
    Ok((retry_disk, hit))
}

fn trigger_in_memory_crash(
    seed: u64,
    rng: &mut Rng,
    db: &mut Database<TracingFile>,
    disk: &TracingDisk,
    model: &Model,
) -> TestResult<(Model, Hit)> {
    let (tx, planned, _) = build_transaction(rng, model, false, true);
    let hit = if rng.coin() {
        let op_index = disk.operations()?;
        disk.crash()?;
        Hit {
            moment: CrashMoment::ChangesInMemory,
            op_index,
            in_flight_synced: false,
        }
    } else {
        disk.set_phase(Phase::Commit)?;
        disk.arm(CrashMoment::ChangesInMemory, 0)?;
        let _outcome = db.commit(&tx);
        disk.take_hit()?
            .ok_or_else(|| format!("seed {seed}: changes-in-memory crash did not trigger"))?
    };
    Ok((model.with_applied(&planned), hit))
}

fn trigger_after_answer_crash(
    seed: u64,
    rng: &mut Rng,
    db: &mut Database<TracingFile>,
    disk: &TracingDisk,
    model: &mut Model,
) -> TestResult<Hit> {
    let (tx, planned, _) = build_transaction(rng, model, false, false);
    disk.set_phase(Phase::Commit)?;
    disk.disarm()?;
    let tx_id = db.commit(&tx)?;
    let expected_id = model.apply(&planned);
    if tx_id != expected_id {
        return Err(format!("seed {seed}: expected tx {expected_id}, got {tx_id}").into());
    }
    if !disk.mark_sync_pending()? {
        return Err(format!("seed {seed}: mark sync was not pending after commit").into());
    }
    let op_index = disk.operations()?;
    disk.crash()?;
    Ok(Hit {
        moment: CrashMoment::AfterAnswerBeforeMark,
        op_index,
        in_flight_synced: false,
    })
}

fn run_single_crash_scenario(
    seed: u64,
    moment: CrashMoment,
    report: &mut CrashReport,
) -> TestResult {
    let mut rng = Rng(seed ^ 0xA5A5_5A5A_1234_5678);
    if moment == CrashMoment::CreateDatabase {
        return run_create_scenario(seed, &mut rng, report);
    }

    let settings = random_settings(&mut rng);
    let options = random_options(&mut rng);
    let disk = TracingDisk::new(SimDisk::new(seed));
    let mut model = Model::new(settings);
    let mut db = Database::create_with(&disk, settings, options.clone())?;

    let warmup = rng.range(1, 6);
    for _ in 0..warmup {
        commit_tx(&mut db, &disk, &mut rng, &mut model, false)?;
    }

    let skip = match moment {
        CrashMoment::JournalWriteOrFsync | CrashMoment::CheckpointSuperblock => rng.up_to(1),
        CrashMoment::CheckpointWritingPages => rng.up_to(4),
        CrashMoment::CheckpointBeforeOrDuringJournalTruncate => rng.up_to(3),
        CrashMoment::DuringRecovery => rng.up_to(24),
        _ => 0,
    };

    let (active_disk, confirmed_before, in_flight_after, hit) = match moment {
        CrashMoment::ChangesInMemory => {
            let (after, hit) = trigger_in_memory_crash(seed, &mut rng, &mut db, &disk, &model)?;
            (disk, model, Some(after), hit)
        }
        CrashMoment::JournalWriteOrFsync
        | CrashMoment::AfterFsyncBeforeAnswer
        | CrashMoment::HalfwayThroughMark => {
            let (tx, planned, _) = build_transaction(&mut rng, &model, false, false);
            disk.set_phase(Phase::Commit)?;
            disk.arm(moment, skip)?;
            let _outcome = db.commit(&tx);
            let Some(hit) = disk.take_hit()? else {
                return Err(format!("seed {seed}: {moment:?} did not trigger").into());
            };
            let after = model.with_applied(&planned);
            (disk, model, Some(after), hit)
        }
        CrashMoment::AfterAnswerBeforeMark => {
            let hit = trigger_after_answer_crash(seed, &mut rng, &mut db, &disk, &mut model)?;
            (disk, model, None, hit)
        }
        CrashMoment::CheckpointWritingPages
        | CrashMoment::CheckpointSuperblock
        | CrashMoment::CheckpointBeforeOrDuringJournalTruncate => {
            let hit =
                trigger_checkpoint_crash(seed, moment, skip, &mut rng, &mut db, &disk, &mut model)?;
            (disk, model, None, hit)
        }
        CrashMoment::DuringRecovery => {
            let (tx, planned, _) = build_transaction(&mut rng, &model, false, false);
            disk.set_phase(Phase::Commit)?;
            disk.disarm()?;
            let _id = db.commit(&tx)?;
            let _expected = model.apply(&planned);
            drop(db);
            let (recovered_disk, hit) = trigger_recovery_crash(seed, skip, options.clone(), &disk)?;
            return finish_and_continue(
                seed,
                &recovered_disk,
                &mut rng,
                options,
                &model,
                None,
                hit,
                report,
            );
        }
        CrashMoment::CreateDatabase => {
            return Err("unreachable create moment".into());
        }
    };

    drop(db);
    finish_and_continue(
        seed,
        &active_disk,
        &mut rng,
        options,
        &confirmed_before,
        in_flight_after.as_ref(),
        hit,
        report,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "keeps crash verification state explicit without bundling throwaway context"
)]
fn finish_and_continue(
    seed: u64,
    disk: &TracingDisk,
    rng: &mut Rng,
    options: Options,
    before: &Model,
    after: Option<&Model>,
    hit: Hit,
    report: &mut CrashReport,
) -> TestResult {
    report.record_hit(hit.moment);
    let ctx = format!("seed {seed}, {:?} at op {}", hit.moment, hit.op_index);

    let disk = if hit.moment == CrashMoment::DuringRecovery && rng.coin() {
        let mid_disk = disk.restart()?;
        mid_disk.set_phase(Phase::Recovery)?;
        mid_disk.arm(CrashMoment::DuringRecovery, rng.up_to(2))?;
        if Database::open_with(&mid_disk, options.clone()).is_err()
            && mid_disk.take_hit()?.is_some()
        {
            report.multi_crashes = report.multi_crashes.saturating_add(1);
        }
        mid_disk.restart()?
    } else {
        disk.restart()?
    };

    disk.set_phase(Phase::Idle)?;
    disk.disarm()?;
    let mut db = Database::open_with(&disk, options.clone())
        .map_err(|err| format!("{ctx}: open after crash failed: {err}"))?;
    if db.mark_problem().is_some() {
        report.mark_warnings = report.mark_warnings.saturating_add(1);
    }

    let mut current = match hit.moment {
        CrashMoment::ChangesInMemory
        | CrashMoment::CheckpointWritingPages
        | CrashMoment::CheckpointSuperblock
        | CrashMoment::CheckpointBeforeOrDuringJournalTruncate
        | CrashMoment::AfterAnswerBeforeMark
        | CrashMoment::DuringRecovery => {
            verify_exact_model(&mut db, before, &ctx)?;
            before.clone()
        }
        CrashMoment::AfterFsyncBeforeAnswer => {
            let expected = after.ok_or_else(|| format!("{ctx}: missing expected after state"))?;
            verify_exact_model(&mut db, expected, &ctx)?;
            expected.clone()
        }
        CrashMoment::HalfwayThroughMark => {
            let expected = if hit.in_flight_synced {
                after.ok_or_else(|| format!("{ctx}: missing expected after state"))?
            } else {
                before
            };
            verify_exact_model(&mut db, expected, &ctx)?;
            expected.clone()
        }
        CrashMoment::JournalWriteOrFsync => verify_crash_state(&mut db, before, after, &ctx)?,
        CrashMoment::CreateDatabase => {
            return Err("create scenario entered finish_and_continue".into());
        }
    };

    let follow_ups = rng.range(1, 4);
    for _ in 0..follow_ups {
        commit_tx(&mut db, &disk, rng, &mut current, false)?;
    }

    if rng.coin() {
        let (tx, planned, _) = build_transaction(rng, &current, false, false);
        let next = current.with_applied(&planned);
        disk.set_phase(Phase::Commit)?;
        disk.arm(CrashMoment::JournalWriteOrFsync, 0)?;
        let _outcome = db.commit(&tx);
        if disk.take_hit()?.is_some() {
            report.multi_crashes = report.multi_crashes.saturating_add(1);
        }
        drop(db);
        let disk = disk.restart()?;
        disk.set_phase(Phase::Idle)?;
        disk.disarm()?;
        let mut db = Database::open_with(&disk, options.clone())
            .map_err(|err| format!("{ctx}: second reopen failed: {err}"))?;
        let recovered = verify_crash_state(&mut db, &current, Some(&next), &ctx)?;
        current = recovered;
        if db.mark_problem().is_some() {
            report.mark_warnings = report.mark_warnings.saturating_add(1);
        }
        drop(db);
        let mut reopened = Database::open_with(&disk, options)?;
        if reopened.mark_problem().is_some() {
            return Err(format!("{ctx}: mark problem persisted after repair").into());
        }
        verify_exact_model(&mut reopened, &current, &ctx)?;
    } else {
        db.checkpoint()?;
        drop(db);
        let mut reopened = Database::open_with(&disk, options)?;
        if reopened.mark_problem().is_some() {
            return Err(format!("{ctx}: mark problem persisted after checkpoint reopen").into());
        }
        verify_exact_model(&mut reopened, &current, &ctx)?;
    }
    Ok(())
}

#[cfg(feature = "test-breakage")]
pub(crate) fn run_single_scenario(seed: u64, moment: CrashMoment) -> TestResult {
    let mut report = CrashReport::default();
    run_single_crash_scenario(seed, moment, &mut report)
}

pub(crate) fn run_suite() -> TestResult {
    let mut report = CrashReport::default();
    if let Some(seed) = env_u64("CRASHDB_SEED")? {
        let moment = CrashMoment::from_index(seed);
        report.seeds.push(seed);
        report.scenarios = 1;
        run_single_crash_scenario(seed, moment, &mut report)?;
        eprint!("{report}");
        return Ok(());
    }

    let total = env_u64("CRASHDB_SCENARIOS")?.unwrap_or(DEFAULT_CRASH_SCENARIOS);
    if total < DEFAULT_CRASH_SCENARIOS {
        return Err(
            format!("expected at least {DEFAULT_CRASH_SCENARIOS} scenarios, got {total}").into(),
        );
    }
    for seed in 0..total {
        let moment = CrashMoment::from_index(seed);
        report.seeds.push(seed);
        report.scenarios = report.scenarios.saturating_add(1);
        run_single_crash_scenario(seed, moment, &mut report)?;
    }
    for moment in CrashMoment::ALL {
        let count = report.hits.get(&moment).copied().unwrap_or(0);
        if count == 0 {
            return Err(format!("crash moment never occurred: {}", moment.label()).into());
        }
    }
    eprint!("{report}");
    Ok(())
}
