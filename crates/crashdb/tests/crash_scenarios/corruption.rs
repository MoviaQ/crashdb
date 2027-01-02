use std::collections::BTreeMap;
use std::fmt;

use crashdb::db::{Database, DbError, Options, Transaction};
use crashdb::disk::{Disk, DiskFile};
#[cfg(feature = "test-breakage")]
use crashdb::format::{CHECKSUM_SIZE, PAGE_HEADER_SIZE, Page, PageType, WAL_ID_LEN};
use crashdb::format::{Settings, Superblock};
use crashdb::history::{self, HistoryAnswer, HistoryEntry};
use crashdb::mark::{MARK_FILE, MarkProblem, SLOT_OFFSETS};
use crashdb::sim::{SimDisk, SimFile};
use crashdb::store::{DATA_FILE, StoreError};
#[cfg(feature = "test-breakage")]
use crashdb::wal::{CHECKSUM_LEN, Record};
use crashdb::wal::{RecordBody, WAL_FILE, decode_record};

use crate::model::{
    Model, PlannedChange, PlannedTx, Rng, build_transaction, random_options, random_settings,
};
use crate::verify::verify_exact_model;
use crate::{TestResult, env_u64, format_seeds};

const DEFAULT_CORRUPTION_SCENARIOS: u64 = 200;
const PAGE_BYTES: u64 = 4_096;

fn read_file_bytes(disk: &SimDisk, name: &str) -> TestResult<Vec<u8>> {
    let file = disk.open(name)?;
    let mut bytes = vec![0; usize::try_from(file.len()?)?];
    file.read_exact_at(0, &mut bytes)?;
    Ok(bytes)
}

fn write_file_bytes(disk: &SimDisk, name: &str, bytes: &[u8]) -> TestResult {
    let mut file = disk.open(name)?;
    file.set_len(0)?;
    file.write_at(0, bytes)?;
    file.sync()?;
    Ok(())
}

fn active_superblock(disk: &SimDisk) -> TestResult<Superblock> {
    let data = read_file_bytes(disk, DATA_FILE)?;
    let first = Superblock::decode(data.get(..4_096).ok_or("short data.db")?)?;
    let second = Superblock::decode(data.get(4_096..8_192).ok_or("short data.db")?)?;
    Ok(if first.generation > second.generation {
        first
    } else {
        second
    })
}

fn wal_record_offsets(disk: &SimDisk, journal: &[u8]) -> TestResult<Vec<(u64, usize)>> {
    let wal_id = active_superblock(disk)?.wal_id;
    let mut offset = 0_usize;
    let mut found = Vec::new();
    while offset < journal.len() {
        let slice = journal.get(offset..).ok_or("offset past journal end")?;
        let (record, len) = decode_record(slice, u64::try_from(offset)?, &wal_id)?;
        found.push((record.tx_id, offset));
        offset = offset.saturating_add(len);
    }
    Ok(found)
}

fn build_db_with_txs(seed: u64, count: u64) -> TestResult<(SimDisk, Model)> {
    let disk = SimDisk::new(seed);
    let settings = Settings::default();
    let options = Options {
        cache_frames: 8,
        checkpoint_bytes: 1_000_000,
        events: None,
    };
    let mut model = Model::new(settings);
    let mut db = Database::create_with(&disk, settings, options)?;
    for i in 0..count {
        let mut tx = Transaction::new(format!("tx {i}"));
        let key = format!("k/{i:02}").into_bytes();
        let value = format!("value-{i}").into_bytes();
        tx.put(key.clone(), value.clone());
        let id = db.commit(&tx)?;
        let expected = model.apply(&PlannedTx {
            goal: format!("tx {i}"),
            changes: vec![PlannedChange {
                key,
                value: Some(value),
            }],
        });
        if id != expected {
            return Err(format!("expected tx {expected}, got {id}").into());
        }
    }
    drop(db);
    Ok((disk, model))
}

fn capture_mark_slot(tx_count: u64) -> TestResult<Vec<u8>> {
    let (disk, _model) = build_db_with_txs(99, tx_count)?;
    let bytes = read_file_bytes(&disk, MARK_FILE)?;
    let second = usize::try_from(SLOT_OFFSETS[1])?;
    let slot_len = bytes
        .len()
        .checked_sub(second)
        .filter(|len| *len > 0)
        .ok_or("mark file missing second slot")?;
    Ok(bytes
        .get(..slot_len)
        .ok_or("mark file shorter than slot")?
        .to_vec())
}

fn mark_slot_len(file_len: u64) -> u64 {
    file_len.saturating_sub(SLOT_OFFSETS[1])
}

pub(crate) fn newer_superblock_after_journal_truncate_refuses_to_start() -> TestResult {
    let (disk, _model) = build_db_with_txs(10, 4)?;
    let mut db = Database::open(&disk)?;
    db.checkpoint()?;
    let mut tx = Transaction::new("after reopen");
    tx.put("z", "1");
    let _id = db.commit(&tx)?;
    db.checkpoint()?;
    let newest_slot = active_superblock(&disk)?.generation.saturating_add(1) % 2;
    drop(db);
    let start = newest_slot.saturating_mul(PAGE_BYTES);
    disk.corrupt(DATA_FILE, start..start.saturating_add(1))?;
    let err = Database::open(&disk)
        .err()
        .ok_or("database opened with corrupt newer superblock")?;
    if !matches!(
        err,
        DbError::ConfirmedDataLost {
            recovered: 4,
            confirmed: 5
        }
    ) {
        return Err(format!("unexpected error: {err}").into());
    }
    Ok(())
}

pub(crate) fn both_superblocks_refuse_to_start() -> TestResult {
    let (disk, _model) = build_db_with_txs(11, 2)?;
    disk.corrupt(DATA_FILE, 0..1)?;
    disk.corrupt(DATA_FILE, PAGE_BYTES..PAGE_BYTES.saturating_add(1))?;
    let err = Database::open(&disk)
        .err()
        .ok_or("database opened with both superblocks damaged")?;
    if !matches!(err, DbError::Store(StoreError::Superblock(_))) {
        return Err(format!("unexpected error: {err}").into());
    }
    Ok(())
}

fn is_damage(err: &StoreError) -> bool {
    matches!(
        err,
        StoreError::DamagedPage { .. }
            | StoreError::WrongPage { .. }
            | StoreError::PageNewerThanSuperblock { .. }
    )
}

fn check_history_scan_entry(key: &[u8], value: &[u8], model: &Model, ctx: &str) -> TestResult {
    let rest = key
        .strip_prefix(history::HISTORY_PREFIX)
        .ok_or_else(|| format!("{ctx}: unexpected reserved key {key:?}"))?;
    let slash = rest
        .iter()
        .position(|byte| *byte == b'/')
        .ok_or_else(|| format!("{ctx}: history key missing slash: {key:?}"))?;
    let tx_part = rest.get(..slash).ok_or("missing tx id")?;
    let idx_part = rest.get(slash.saturating_add(1)..).ok_or("missing index")?;
    if tx_part.len() != 20 || idx_part.len() != 4 {
        return Err(format!("{ctx}: malformed history key {key:?}").into());
    }
    let tx_id = std::str::from_utf8(tx_part)?.parse::<u64>()?;
    let index = std::str::from_utf8(idx_part)?.parse::<usize>()?;
    let record = model
        .history
        .iter()
        .find(|record| record.tx_id == tx_id)
        .ok_or_else(|| format!("{ctx}: history entry for unknown tx {tx_id}"))?;
    if index == 0 {
        let entry = HistoryEntry::decode_value(tx_id, value)?;
        if record.goal.is_empty() || entry.goal != record.goal || entry.commit_time == 0 {
            return Err(format!("{ctx}: wrong history header for tx {tx_id}: {entry:?}").into());
        }
    } else {
        let expected_key = record
            .keys
            .get(index.saturating_sub(1))
            .ok_or_else(|| format!("{ctx}: unexpected history index {index} for tx {tx_id}"))?;
        if value != expected_key.as_slice() {
            return Err(
                format!("{ctx}: wrong history marker for tx {tx_id}/{index}: {value:?}").into(),
            );
        }
    }
    Ok(())
}

fn never_returns_a_wrong_value(
    db: &mut Database<SimFile>,
    model: &Model,
    ctx: &str,
) -> TestResult<bool> {
    let mut found_damage = false;
    for (key, value) in &model.data {
        match db.get(key) {
            Ok(Some(found)) if found == *value => {}
            Err(DbError::Store(err)) if is_damage(&err) => found_damage = true,
            other => return Err(format!("{ctx}: wrong answer for {key:?}: {other:?}").into()),
        }
    }
    let mut last: Option<Vec<u8>> = None;
    let scan = match db.scan(..) {
        Ok(scan) => Some(scan),
        Err(DbError::Store(err)) if is_damage(&err) => {
            found_damage = true;
            None
        }
        Err(err) => return Err(format!("{ctx}: unexpected scan open error: {err}").into()),
    };
    if let Some(scan) = scan {
        for entry in scan {
            match entry {
                Ok((key, value)) => {
                    if let Some(prev) = &last
                        && prev >= &key
                    {
                        return Err(
                            format!("{ctx}: scan order violation: {prev:?} then {key:?}").into(),
                        );
                    }
                    last = Some(key.clone());
                    if history::is_reserved_key(&key) {
                        check_history_scan_entry(&key, &value, model, ctx)?;
                    } else if model.data.get(&key) != Some(&value) {
                        return Err(format!("{ctx}: scan returned wrong value for {key:?}").into());
                    }
                }
                Err(err) if is_damage(&err) => {
                    found_damage = true;
                    break;
                }
                Err(err) => return Err(format!("{ctx}: unexpected scan error: {err}").into()),
            }
        }
    }
    let mut latest: BTreeMap<&[u8], usize> = BTreeMap::new();
    for (idx, record) in model.history.iter().enumerate() {
        for key in &record.keys {
            let _old = latest.insert(key.as_slice(), idx);
        }
    }
    let mut history_keys: Vec<&[u8]> = model.touched_keys.iter().map(Vec::as_slice).collect();
    history_keys.push(b"never/touched");
    for key in history_keys {
        match db.history(key) {
            Ok(answer) => {
                let expected = latest
                    .get(key)
                    .copied()
                    .and_then(|idx| model.history.get(idx));
                match expected {
                    Some(record) if !record.goal.is_empty() => match answer {
                        HistoryAnswer::Found(entry)
                            if entry.tx_id == record.tx_id
                                && entry.goal == record.goal
                                && entry.commit_time > 0 => {}
                        other => {
                            return Err(format!(
                                "{ctx}: wrong history answer for {key:?}: {other:?}"
                            )
                            .into());
                        }
                    },
                    _ => {
                        if answer != HistoryAnswer::NotFound {
                            return Err(format!(
                                "{ctx}: unexpected history answer for {key:?}: {answer:?}"
                            )
                            .into());
                        }
                    }
                }
            }
            Err(DbError::Store(err)) if is_damage(&err) => found_damage = true,
            Err(err) => return Err(format!("{ctx}: unexpected history error: {err}").into()),
        }
    }
    Ok(found_damage)
}

pub(crate) fn damaged_tree_page_is_reported_when_it_is_needed() -> TestResult {
    let (disk, model) = build_db_with_txs(12, 3)?;
    let root = active_superblock(&disk)?.root_page_id;
    let start = root.saturating_mul(PAGE_BYTES);
    disk.corrupt(DATA_FILE, start..start.saturating_add(1))?;
    let mut db = Database::open(&disk)?;
    let answers = [db.get(b"unknown").map(|_| ()), db.check(), db.checkpoint()];
    for answer in answers {
        if !matches!(answer, Err(DbError::Store(StoreError::DamagedPage { page_id, .. })) if page_id == root)
        {
            return Err(format!("unexpected answer: {answer:?}").into());
        }
    }
    let mut tx = Transaction::new("after damage");
    tx.put("z", "1");
    let refused = db.commit(&tx);
    if !matches!(refused, Err(DbError::ReadOnly)) {
        return Err(format!("unexpected answer to a write: {refused:?}").into());
    }
    drop(db);
    let mut db = Database::open(&disk)?;
    if db.last_tx() != 3 {
        return Err("the journal lost transactions after a refused checkpoint".into());
    }
    for (key, value) in &model.data {
        if db.get(key)? != Some(value.clone()) {
            return Err(format!("committed key {key:?} missing from journal").into());
        }
    }
    let _damage = never_returns_a_wrong_value(&mut db, &model, "journal kept")?;
    Ok(())
}

pub(crate) fn confirmed_wal_record_refuses_to_start() -> TestResult {
    let (disk, _model) = build_db_with_txs(13, 4)?;
    let mut journal = read_file_bytes(&disk, WAL_FILE)?;
    let offsets = wal_record_offsets(&disk, &journal)?;
    let (_, tx2_start) = offsets
        .iter()
        .find(|(tx, _)| *tx == 2)
        .ok_or("missing tx 2")?;
    let byte = journal
        .get_mut(tx2_start.saturating_add(12))
        .ok_or("short record")?;
    *byte ^= 1;
    write_file_bytes(&disk, WAL_FILE, &journal)?;
    let err = Database::open(&disk)
        .err()
        .ok_or("database opened with corrupt confirmed WAL record")?;
    if !matches!(
        err,
        DbError::ConfirmedDataLost {
            recovered: 1,
            confirmed: 4
        }
    ) {
        return Err(format!("unexpected error: {err}").into());
    }
    Ok(())
}

pub(crate) fn detected_via_later_begin_confirmed_through() -> TestResult {
    let (disk, _model) = build_db_with_txs(14, 3)?;
    let wal_id = active_superblock(&disk)?.wal_id;
    let mut journal = read_file_bytes(&disk, WAL_FILE)?;
    let offsets = wal_record_offsets(&disk, &journal)?;
    let (_, tx2_start) = offsets
        .iter()
        .find(|(tx, _)| *tx == 2)
        .ok_or("missing tx 2")?;
    let (_, tx3_start) = offsets
        .iter()
        .find(|(tx, _)| *tx == 3)
        .ok_or("missing tx 3")?;
    let byte = journal
        .get_mut(tx2_start.saturating_add(12))
        .ok_or("short record")?;
    *byte ^= 1;
    let at = u64::try_from(*tx3_start)?;
    let slice = journal.get(*tx3_start..).ok_or("past end")?;
    let (mut record, len) = decode_record(slice, at, &wal_id)?;
    if let RecordBody::Begin {
        confirmed_through, ..
    } = &mut record.body
    {
        *confirmed_through = 2;
    }
    journal
        .get_mut(*tx3_start..tx3_start.saturating_add(len))
        .ok_or("past end")?
        .copy_from_slice(&record.encode(at, &wal_id)?);
    write_file_bytes(&disk, WAL_FILE, &journal)?;
    let slot_for_tx_1 = capture_mark_slot(1)?;
    write_file_bytes(&disk, MARK_FILE, &slot_for_tx_1)?;
    let err = Database::open(&disk)
        .err()
        .ok_or("database opened despite Begin.confirmed_through")?;
    if !matches!(
        err,
        DbError::ConfirmedDataLost {
            recovered: 1,
            confirmed: 2
        }
    ) {
        return Err(format!("unexpected error: {err}").into());
    }
    Ok(())
}

pub(crate) fn mark_starts_with_warning_and_repairs_mark() -> TestResult {
    let (disk, model) = build_db_with_txs(15, 3)?;
    disk.corrupt(MARK_FILE, 0..1)?;
    let [_, second_offset] = SLOT_OFFSETS;
    disk.corrupt(MARK_FILE, second_offset..second_offset.saturating_add(1))?;
    let mut db = Database::open(&disk)?;
    if db.mark_problem() != Some(MarkProblem::Damaged) {
        return Err(format!("expected MarkProblem::Damaged, got {:?}", db.mark_problem()).into());
    }
    verify_exact_model(&mut db, &model, "corrupt mark")?;
    drop(db);
    let mut reopened = Database::open(&disk)?;
    if reopened.mark_problem().is_some() {
        return Err("mark problem persisted after repair".into());
    }
    verify_exact_model(&mut reopened, &model, "repaired mark")
}

#[cfg(feature = "test-breakage")]
fn assert_zero_checksum(bytes: &[u8], len: usize) -> TestResult {
    let start = bytes.len().checked_sub(len).ok_or("short checksum")?;
    let checksum = bytes.get(start..).ok_or("missing checksum")?;
    if checksum.iter().any(|byte| *byte != 0) {
        return Err("checksum was not omitted".into());
    }
    Ok(())
}

#[cfg(feature = "test-breakage")]
pub(crate) fn checksum_encoding_scenario() -> TestResult {
    const SLOT_LEN: usize = 20;

    let page = Page::new(PageType::Leaf, 2, 0, 1);
    assert_zero_checksum(&page.encode(), CHECKSUM_SIZE)?;
    let superblock = Superblock::new(1, 2, 3, 0, 0, Settings::default(), [0; WAL_ID_LEN]);
    assert_zero_checksum(&superblock.encode(), CHECKSUM_SIZE)?;
    let record = Record {
        lsn: 1,
        tx_id: 1,
        body: RecordBody::Begin {
            goal: "checksum".to_owned(),
            confirmed_through: 0,
        },
    };
    let encoded = record.encode(0, &[0; WAL_ID_LEN])?;
    assert_zero_checksum(&encoded, CHECKSUM_LEN)?;

    let disk = SimDisk::new(17);
    let options = Options::default();
    let db = Database::create_with(&disk, Settings::default(), options.clone())?;
    drop(db);
    let mark = read_file_bytes(&disk, MARK_FILE)?;
    for offset in SLOT_OFFSETS {
        let start = usize::try_from(offset)?;
        let slot = mark
            .get(start..start.saturating_add(SLOT_LEN))
            .ok_or("short mark slot")?;
        assert_zero_checksum(slot, CHECKSUM_SIZE)?;
    }
    let db = Database::open_with(&disk, options)?;
    if db.mark_problem().is_some() {
        return Err("valid mark was reported as damaged".into());
    }
    drop(db);
    Ok(())
}

#[cfg(feature = "test-breakage")]
pub(crate) fn omitted_checksum_scenario() -> TestResult<bool> {
    let settings = Settings {
        require_goal: false,
        history_len: 0,
    };
    let options = Options {
        cache_frames: 8,
        checkpoint_bytes: 1_000_000,
        events: None,
    };
    let disk = SimDisk::new(16);
    let mut db = Database::create_with(&disk, settings, options.clone())?;
    let mut tx = Transaction::new("checksum scenario");
    tx.put(b"k".to_vec(), b"value".to_vec());
    let _tx_id = db.commit(&tx)?;
    db.checkpoint()?;
    drop(db);

    let root = active_superblock(&disk)?.root_page_id;
    let page_start = root.saturating_mul(PAGE_BYTES);
    let mut bytes = vec![0; usize::try_from(PAGE_BYTES)?];
    disk.open(DATA_FILE)?
        .read_exact_at(page_start, &mut bytes)?;
    let page = Page::decode(&bytes)?;
    let prefix_len = usize::from(page.body.first().copied().unwrap_or(0));
    if page.page_type != PageType::Leaf || page.entry_count != 1 || prefix_len != 1 {
        return Err("checksum scenario expected one leaf entry with a one-byte prefix".into());
    }
    let value_in_body = 1_usize.saturating_add(prefix_len).saturating_add(3);
    let value_offset = page_start.saturating_add(u64::try_from(
        PAGE_HEADER_SIZE.saturating_add(value_in_body),
    )?);
    disk.corrupt(DATA_FILE, value_offset..value_offset.saturating_add(1))?;

    match Database::open_with(&disk, options) {
        Err(_) => Ok(false),
        Ok(mut db) => match db.get(b"k") {
            Err(DbError::Store(StoreError::DamagedPage { .. })) => Ok(false),
            answer => Ok(answer?.as_deref() != Some(b"value".as_slice())),
        },
    }
}

fn overlaps_mark_slot(slot_len: u64, start: u64, end: u64) -> bool {
    SLOT_OFFSETS
        .into_iter()
        .any(|offset| start < offset.saturating_add(slot_len) && end > offset)
}

#[derive(Debug, Default)]
struct CorruptionReport {
    scenarios: u64,
    seeds: Vec<u64>,
    refused: u64,
    reported_later: u64,
    started_intact: u64,
    mark_warnings: u64,
}

impl fmt::Display for CorruptionReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "corruption report: {} scenarios ({}), {} refused, {} reported after the start, {} started intact, {} mark warnings, 0 silent corruptions",
            self.scenarios,
            format_seeds(&self.seeds),
            self.refused,
            self.reported_later,
            self.started_intact,
            self.mark_warnings
        )
    }
}

fn run_single_corruption_scenario(seed: u64, report: &mut CorruptionReport) -> TestResult {
    let mut rng = Rng(seed ^ 0x517C_C1B7_2722_0A95);
    let settings = random_settings(&mut rng);
    let options = random_options(&mut rng);
    let disk = SimDisk::new(seed);
    let mut model = Model::new(settings);
    let mut db = Database::create_with(&disk, settings, options.clone())?;

    let txs = rng.range(3, 10);
    for idx in 0..txs {
        let (tx, planned, _) = build_transaction(&mut rng, &model, false, false);
        let id = db.commit(&tx)?;
        let expected = model.apply(&planned);
        if id != expected {
            return Err(format!("seed {seed}: expected tx {expected}, got {id}").into());
        }
        if idx == txs / 2 && rng.coin() {
            db.checkpoint()?;
        }
    }
    drop(db);

    let candidates = [DATA_FILE, WAL_FILE, MARK_FILE];
    let target = candidates.get(rng.up_to(2)).copied().unwrap_or(DATA_FILE);
    let file_len = disk.open(target)?.len()?;
    let (file, len) = if file_len == 0 {
        (DATA_FILE, disk.open(DATA_FILE)?.len()?)
    } else {
        (target, file_len)
    };
    let slot_len = if file == MARK_FILE {
        mark_slot_len(len)
    } else {
        0
    };
    let (start, end) = if file == MARK_FILE && rng.coin() && slot_len > 0 {
        let base = if rng.coin() {
            SLOT_OFFSETS[1]
        } else {
            SLOT_OFFSETS[0]
        };
        let span = u64::try_from(rng.range(1, 8))?.min(slot_len);
        let max_offset = usize::try_from(slot_len.saturating_sub(span)).unwrap_or(0);
        let start = base.saturating_add(u64::try_from(rng.up_to(max_offset))?);
        (start, start.saturating_add(span))
    } else {
        let span = u64::try_from(rng.range(1, 16))?.min(len);
        let max_start = usize::try_from(len.saturating_sub(span)).unwrap_or(0);
        let start = u64::try_from(rng.up_to(max_start))?;
        (start, start.saturating_add(span))
    };
    disk.corrupt(file, start..end)?;

    let ctx = format!("corruption seed {seed}, file {file}, range {start}..{end}");
    match Database::open_with(&disk, options) {
        Ok(mut db) => {
            if file == MARK_FILE
                && overlaps_mark_slot(slot_len, start, end)
                && db.mark_problem().is_none()
            {
                return Err(format!("{ctx}: damaged mark slot was not reported").into());
            }
            if db.mark_problem().is_some() {
                report.mark_warnings = report.mark_warnings.saturating_add(1);
            }
            let read_damage = never_returns_a_wrong_value(&mut db, &model, &ctx)?;
            let checked = db.check();
            match checked {
                Err(DbError::Store(err)) if file == DATA_FILE && is_damage(&err) => {
                    report.reported_later = report.reported_later.saturating_add(1);
                }
                _ if read_damage => {
                    return Err(format!("{ctx}: a read found damage, check: {checked:?}").into());
                }
                _ => {
                    verify_exact_model(&mut db, &model, &ctx)?;
                    report.started_intact = report.started_intact.saturating_add(1);
                }
            }
        }
        Err(err) => {
            if file == MARK_FILE {
                return Err(format!("{ctx}: corrupt mark blocked startup: {err}").into());
            }
            report.refused = report.refused.saturating_add(1);
        }
    }
    Ok(())
}

pub(crate) fn run_suite() -> TestResult {
    let mut report = CorruptionReport::default();
    if let Some(seed) = env_u64("CRASHDB_SEED")? {
        report.seeds.push(seed);
        report.scenarios = 1;
        run_single_corruption_scenario(seed, &mut report)?;
        eprint!("{report}");
        return Ok(());
    }

    let total = env_u64("CRASHDB_CORRUPTION_SCENARIOS")?.unwrap_or(DEFAULT_CORRUPTION_SCENARIOS);
    for seed in 0..total {
        report.seeds.push(seed);
        report.scenarios = report.scenarios.saturating_add(1);
        run_single_corruption_scenario(seed, &mut report)?;
    }
    eprint!("{report}");
    Ok(())
}
