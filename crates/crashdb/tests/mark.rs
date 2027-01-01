use std::collections::BTreeMap;
use std::error::Error;
use std::io::ErrorKind;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crashdb::checksum::crc32c;
use crashdb::db::{Database, DbError, Options, Transaction};
use crashdb::disk::{Disk, DiskFile};
use crashdb::format::{Settings, Superblock};
use crashdb::history::{self, HistoryEntry};
use crashdb::mark::{MARK_FILE, MarkProblem, SLOT_OFFSETS};
use crashdb::sim::{Fault, SimDisk, SimFile};
use crashdb::store::{DATA_FILE, StoreError};
use crashdb::wal::{RecordBody, WAL_FILE, decode_record};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

fn create(disk: &SimDisk) -> Result<Database<SimFile>, DbError> {
    Database::create(disk, Settings::default())
}

fn put(key: &str) -> Transaction {
    let mut tx = Transaction::new("test");
    tx.put(key, "value");
    tx
}

fn slot(confirmed_through: u64) -> Vec<u8> {
    let mut bytes = b"CRMK".to_vec();
    bytes.extend_from_slice(&1_u32.to_le_bytes());
    bytes.extend_from_slice(&confirmed_through.to_le_bytes());
    let checksum = crc32c(&bytes);
    bytes.extend_from_slice(&checksum.to_le_bytes());
    bytes
}

fn contents_of(disk: &SimDisk, name: &str) -> TestResult<Vec<u8>> {
    let file = disk.open(name)?;
    let mut bytes = vec![0; usize::try_from(file.len()?)?];
    file.read_exact_at(0, &mut bytes)?;
    Ok(bytes)
}

fn overwrite(disk: &SimDisk, name: &str, bytes: &[u8]) -> TestResult {
    let mut file = disk.open(name)?;
    file.set_len(0)?;
    file.write_at(0, bytes)?;
    file.sync()?;
    Ok(())
}

fn marked(disk: &SimDisk) -> TestResult<u64> {
    let bytes = contents_of(disk, MARK_FILE)?;
    let mut highest = None;
    for offset in SLOT_OFFSETS {
        let start = usize::try_from(offset)?;
        if let Some(found) = bytes.get(start..start.saturating_add(20)) {
            let value = u64::from_le_bytes(found.get(8..16).ok_or("short slot")?.try_into()?);
            if found == slot(value) {
                highest = highest.max(Some(value));
            }
        }
    }
    highest.ok_or_else(|| "no valid slot".into())
}

struct CountingDisk {
    inner: SimDisk,
    mark_syncs: Arc<AtomicUsize>,
    mark_writes: Arc<AtomicUsize>,
}

struct CountingFile {
    inner: SimFile,
    mark_syncs: Option<Arc<AtomicUsize>>,
    mark_writes: Option<Arc<AtomicUsize>>,
}

impl CountingDisk {
    fn new(inner: SimDisk) -> Self {
        Self {
            inner,
            mark_syncs: Arc::new(AtomicUsize::new(0)),
            mark_writes: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn file(&self, name: &str, inner: SimFile) -> CountingFile {
        let is_mark = name == MARK_FILE;
        CountingFile {
            inner,
            mark_syncs: is_mark.then(|| Arc::clone(&self.mark_syncs)),
            mark_writes: is_mark.then(|| Arc::clone(&self.mark_writes)),
        }
    }
}

impl Disk for CountingDisk {
    type File = CountingFile;

    fn create(&self, name: &str) -> std::io::Result<CountingFile> {
        Ok(self.file(name, self.inner.create(name)?))
    }

    fn open(&self, name: &str) -> std::io::Result<CountingFile> {
        Ok(self.file(name, self.inner.open(name)?))
    }
}

impl DiskFile for CountingFile {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read_at(offset, buf)
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> std::io::Result<()> {
        if let Some(writes) = &self.mark_writes {
            let _previous = writes.fetch_add(1, Ordering::SeqCst);
        }
        self.inner.write_at(offset, buf)
    }

    fn sync(&mut self) -> std::io::Result<()> {
        if let Some(syncs) = &self.mark_syncs {
            let _previous = syncs.fetch_add(1, Ordering::SeqCst);
        }
        self.inner.sync()
    }

    fn sync_soon(&mut self) -> std::io::Result<()> {
        self.inner.sync_soon()
    }

    fn check_sync(&self) -> std::io::Result<()> {
        self.inner.check_sync()
    }

    fn set_len(&mut self, len: u64) -> std::io::Result<()> {
        self.inner.set_len(len)
    }

    fn len(&self) -> std::io::Result<u64> {
        self.inner.len()
    }

    fn try_lock(&mut self) -> std::io::Result<bool> {
        self.inner.try_lock()
    }
}

fn rest_of(bytes: &[u8], offset: usize) -> TestResult<&[u8]> {
    Ok(bytes.get(offset..).ok_or("past the end")?)
}

fn record_offsets(disk: &SimDisk, journal: &[u8]) -> TestResult<Vec<(u64, usize)>> {
    let wal_id = wal_id_of(disk)?;
    let mut offset = 0;
    let mut found = Vec::new();
    while offset < journal.len() {
        let (record, len) =
            decode_record(rest_of(journal, offset)?, u64::try_from(offset)?, &wal_id)?;
        found.push((record.tx_id, offset));
        offset = offset.saturating_add(len);
    }
    Ok(found)
}

fn wal_id_of(disk: &SimDisk) -> TestResult<[u8; 16]> {
    let data = contents_of(disk, DATA_FILE)?;
    let first = Superblock::decode(data.get(..4096).ok_or("short file")?)?;
    let second = Superblock::decode(data.get(4096..8192).ok_or("short file")?)?;
    Ok(if first.generation > second.generation {
        first.wal_id
    } else {
        second.wal_id
    })
}

fn journal_with_damage(damaged: u64, mark: u64, later: Option<u64>) -> TestResult<SimDisk> {
    let disk = SimDisk::new(1);
    let mut db = create(&disk)?;
    for key in ["a", "b", "c"] {
        let _tx = db.commit(&put(key))?;
    }
    let mut journal = contents_of(&disk, WAL_FILE)?;
    let records = record_offsets(&disk, &journal)?;
    let (_, start) = records
        .iter()
        .find(|(tx, _)| *tx == damaged)
        .ok_or("no such transaction")?;
    let flipped = journal
        .get_mut(start.saturating_add(16))
        .ok_or("past the end")?;
    *flipped ^= 1;
    match later {
        None => journal.truncate(start.saturating_add(36)),
        Some(confirmed_through) => {
            let (_, begin) = records
                .iter()
                .find(|(tx, _)| *tx == damaged.saturating_add(1))
                .ok_or("no later transaction")?;
            let wal_id = wal_id_of(&disk)?;
            let at = u64::try_from(*begin)?;
            let (mut record, len) = decode_record(rest_of(&journal, *begin)?, at, &wal_id)?;
            if let RecordBody::Begin {
                confirmed_through: field,
                ..
            } = &mut record.body
            {
                *field = confirmed_through;
            }
            journal
                .get_mut(*begin..begin.saturating_add(len))
                .ok_or("past the end")?
                .copy_from_slice(&record.encode(at, &wal_id)?);
        }
    }
    overwrite(&disk, WAL_FILE, &journal)?;
    overwrite(&disk, MARK_FILE, &slot(mark))?;
    Ok(disk)
}

fn assert_refused(disk: &SimDisk, recovered: u64, confirmed: u64) -> TestResult {
    let journal = contents_of(disk, WAL_FILE)?;
    for _attempt in 0..2 {
        let err = Database::open(disk).err().ok_or("the database opened")?;
        assert!(
            matches!(
                err,
                DbError::ConfirmedDataLost { recovered: r, confirmed: c }
                    if r == recovered && c == confirmed
            ),
            "{err}"
        );
        assert_eq!(contents_of(disk, WAL_FILE)?, journal);
    }
    Ok(())
}

fn assert_starts_with(disk: &SimDisk, keys: &[&str], missing: &[&str]) -> TestResult {
    let mut db = Database::open(disk)?;
    for key in keys {
        assert!(db.get(key.as_bytes())?.is_some(), "{key} is missing");
    }
    for key in missing {
        assert!(db.get(key.as_bytes())?.is_none(), "{key} is present");
    }
    Ok(())
}

#[test]
fn an_unconfirmed_damaged_tail_is_skipped() {
    let disk = journal_with_damage(3, 2, None).unwrap();
    assert_starts_with(&disk, &["a", "b"], &["c"]).unwrap();
}

#[test]
fn a_mark_past_the_recovered_transactions_refuses_to_start() {
    let disk = journal_with_damage(3, 3, None).unwrap();
    assert_refused(&disk, 2, 3).unwrap();
}

#[test]
fn a_later_record_that_confirms_the_missing_one_refuses_to_start() {
    let disk = journal_with_damage(2, 1, Some(2)).unwrap();
    assert_refused(&disk, 1, 2).unwrap();
}

#[test]
fn a_later_record_of_the_same_group_does_not_refuse_the_start() {
    let disk = journal_with_damage(2, 1, Some(1)).unwrap();
    assert_starts_with(&disk, &["a"], &["b", "c"]).unwrap();
}

#[test]
fn a_damaged_newer_superblock_after_the_journal_was_cut_refuses_to_start() {
    let disk = SimDisk::new(1);
    let mut db = create(&disk).unwrap();
    let _tx = db.commit(&put("a")).unwrap();
    db.checkpoint().unwrap();
    let newest = db.superblock().generation.saturating_add(1) % 2;
    drop(db);
    let start = newest.saturating_mul(4096);
    disk.corrupt(DATA_FILE, start..start.saturating_add(1))
        .unwrap();
    assert_refused(&disk, 0, 1).unwrap();
}

#[test]
fn a_lost_journal_of_a_database_without_a_checkpoint_refuses_to_start() {
    let disk = SimDisk::new(1);
    let mut db = create(&disk).unwrap();
    let _tx = db.commit(&put("a")).unwrap();
    drop(db);
    overwrite(&disk, WAL_FILE, &[]).unwrap();
    assert_refused(&disk, 0, 1).unwrap();
}

#[test]
fn the_refusal_names_the_missing_transactions() {
    assert_eq!(
        DbError::ConfirmedDataLost {
            recovered: 5,
            confirmed: 7
        }
        .to_string(),
        "confirmed data is lost: transactions 6 to 7 cannot be recovered. The database was not opened."
    );
}

#[test]
fn the_mark_follows_commits_and_alternates_between_two_slots() {
    let disk = SimDisk::new(1);
    let mut db = create(&disk).unwrap();
    assert_eq!(marked(&disk).unwrap(), 0);
    for expected in 1..=4 {
        let _tx = db.commit(&put("a")).unwrap();
        assert_eq!(marked(&disk).unwrap(), expected);
    }
    let bytes = contents_of(&disk, MARK_FILE).unwrap();
    let second = usize::try_from(SLOT_OFFSETS[1]).unwrap();
    let mut both = [0, second].map(|at| bytes.get(at..at.saturating_add(20)).unwrap().to_vec());
    both.sort();
    assert_eq!(both, [slot(3), slot(4)]);
}

#[test]
fn closing_makes_the_mark_durable() {
    for seed in 0..50 {
        let disk = SimDisk::new(seed);
        let mut db = create(&disk).unwrap();
        let _tx = db.commit(&put("a")).unwrap();
        drop(db);
        disk.crash().unwrap();
        assert_eq!(marked(&disk.restart().unwrap()).unwrap(), 1, "seed {seed}");
    }
}

#[test]
fn opening_marks_a_recovered_transaction_as_confirmed() {
    let disk = SimDisk::new(1);
    let mut db = create(&disk).unwrap();
    let mark = disk.operations().unwrap() + 3;
    disk.inject(mark, Fault::Error(ErrorKind::Other)).unwrap();
    let _err = db.commit(&put("a")).unwrap_err();
    drop(db);
    assert_eq!(marked(&disk).unwrap(), 0);
    let db = Database::open(&disk).unwrap();
    assert_eq!(db.last_tx(), 1);
    drop(db);
    assert_eq!(marked(&disk).unwrap(), 1);
}

fn is_incomplete_creation_error(err: &DbError) -> bool {
    match err {
        DbError::Store(StoreError::Superblock(_) | StoreError::Unfinished) => true,
        DbError::Store(StoreError::Io(io_err)) | DbError::Io(io_err) => {
            io_err.kind() == ErrorKind::NotFound
        }
        _ => false,
    }
}

fn validate_plain_crash_history(
    history_entries: BTreeMap<Vec<u8>, Vec<u8>>,
    count: u64,
    context: &str,
) -> Result<(), String> {
    let mut grouped: BTreeMap<u64, BTreeMap<u32, Vec<u8>>> = BTreeMap::new();
    for (key, value) in history_entries {
        let rest = key
            .strip_prefix(history::HISTORY_PREFIX)
            .ok_or_else(|| format!("{context}: unexpected reserved key {key:?}"))?;
        let slash = rest
            .iter()
            .position(|byte| *byte == b'/')
            .ok_or_else(|| format!("{context}: history key missing slash: {key:?}"))?;
        let tx_part = rest.get(..slash).ok_or("missing tx id")?;
        let idx_part = rest.get(slash.saturating_add(1)..).ok_or("missing index")?;
        if tx_part.len() != 20 || idx_part.len() != 4 {
            return Err(format!("{context}: malformed history key {key:?}"));
        }
        let tx_id = std::str::from_utf8(tx_part)
            .map_err(|err| format!("{context}: bad tx utf8: {err}"))?
            .parse::<u64>()
            .map_err(|err| format!("{context}: bad tx id: {err}"))?;
        let index = std::str::from_utf8(idx_part)
            .map_err(|err| format!("{context}: bad index utf8: {err}"))?
            .parse::<u32>()
            .map_err(|err| format!("{context}: bad index: {err}"))?;
        if grouped
            .entry(tx_id)
            .or_default()
            .insert(index, value)
            .is_some()
        {
            return Err(format!("{context}: duplicate history key {key:?}"));
        }
    }
    if grouped.len() != usize::try_from(count).unwrap_or(usize::MAX) {
        return Err(format!(
            "{context}: expected {count} history transactions, found {}",
            grouped.len()
        ));
    }
    for tx_id in 1..=count {
        let entries = grouped
            .get(&tx_id)
            .ok_or_else(|| format!("{context}: missing history for tx {tx_id}"))?;
        let header_bytes = entries
            .get(&0)
            .ok_or_else(|| format!("{context}: missing header for tx {tx_id}"))?;
        let header = HistoryEntry::decode_value(tx_id, header_bytes)
            .map_err(|err| format!("{context}: bad history header: {err}"))?;
        if header.goal != "test" {
            return Err(format!(
                "{context}: unexpected goal {:?} for tx {tx_id}",
                header.goal
            ));
        }
        let expected_key = format!("key/{}", tx_id.saturating_sub(1)).into_bytes();
        if entries.len() != 2 || entries.get(&1) != Some(&expected_key) {
            return Err(format!(
                "{context}: unexpected history entries for tx {tx_id}: {entries:?}"
            ));
        }
    }
    Ok(())
}

fn check_plain_crash_open(
    reopened: Result<Database<SimFile>, DbError>,
    created: bool,
    confirmed: u64,
    total_commits: u64,
    context: &str,
) -> Result<(), String> {
    match reopened {
        Ok(mut db) => {
            db.check()
                .map_err(|err| format!("{context}: check failed: {err}"))?;
            let mut user = BTreeMap::new();
            let mut history_entries = BTreeMap::new();
            let mut last: Option<Vec<u8>> = None;
            let scan = db
                .scan(..)
                .map_err(|err| format!("{context}: scan failed: {err}"))?;
            for entry in scan {
                let (key, value) =
                    entry.map_err(|err| format!("{context}: scan item failed: {err}"))?;
                if let Some(prev) = &last
                    && prev >= &key
                {
                    return Err(format!(
                        "{context}: scan order violation: {prev:?} then {key:?}"
                    ));
                }
                last = Some(key.clone());
                if history::is_reserved_key(&key) {
                    let _old = history_entries.insert(key, value);
                } else {
                    let _old = user.insert(key, value);
                }
            }
            let count = db.last_tx();
            let allowed = if created {
                count == confirmed
                    || (confirmed < total_commits && count == confirmed.saturating_add(1))
            } else {
                count == 0
            };
            if !allowed {
                return Err(format!(
                    "{context}: unexpected tx count {count} (created={created}, confirmed={confirmed})"
                ));
            }
            let expected_user: BTreeMap<Vec<u8>, Vec<u8>> = (0..count)
                .map(|i| (format!("key/{i}").into_bytes(), b"value".to_vec()))
                .collect();
            if user != expected_user {
                return Err(format!(
                    "{context}: user state {user:?} does not match expected {expected_user:?}"
                ));
            }
            validate_plain_crash_history(history_entries, count, context)
        }
        Err(err) => {
            if !created && is_incomplete_creation_error(&err) {
                Ok(())
            } else {
                Err(format!(
                    "{context}: unexpected open error (created={created}, confirmed={confirmed}): {err}"
                ))
            }
        }
    }
}

#[test]
fn a_plain_crash_never_refuses_the_start() {
    const TOTAL_COMMITS: u64 = 12;
    let run = |disk: &SimDisk, created: &mut bool, confirmed: &mut u64| -> Result<(), DbError> {
        let options = Options {
            cache_frames: 8,
            checkpoint_bytes: 300,
            events: None,
        };
        let mut db = Database::create_with(disk, Settings::default(), options)?;
        *created = true;
        for i in 0..TOTAL_COMMITS {
            let _tx = db.commit(&put(&format!("key/{i}")))?;
            *confirmed = i.saturating_add(1);
        }
        Ok(())
    };
    let disk = SimDisk::new(0);
    run(&disk, &mut false, &mut 0).unwrap();
    for operation in 1..=disk.operations().unwrap() {
        for seed in 0..20 {
            let disk = SimDisk::new(seed);
            disk.inject(operation, Fault::Crash).unwrap();
            let mut created = false;
            let mut confirmed = 0;
            let _error = run(&disk, &mut created, &mut confirmed).unwrap_err();
            let disk = disk.restart().unwrap();
            let context = format!("operation {operation}, seed {seed}");
            check_plain_crash_open(
                Database::open(&disk),
                created,
                confirmed,
                TOTAL_COMMITS,
                &context,
            )
            .unwrap();
        }
    }
}

#[test]
fn plain_crash_checker_rejects_unexpected_errors_and_wrong_states() {
    assert!(
        check_plain_crash_open(Err(DbError::MissingJournal), true, 0, 12, "after create").is_err()
    );
    assert!(
        check_plain_crash_open(
            Err(DbError::ConfirmedDataLost {
                recovered: 0,
                confirmed: 1
            }),
            false,
            0,
            12,
            "lost during create"
        )
        .is_err()
    );
    assert!(
        check_plain_crash_open(
            Err(DbError::Io(std::io::Error::from(
                ErrorKind::PermissionDenied
            ))),
            false,
            0,
            12,
            "perm denied"
        )
        .is_err()
    );

    let disk = SimDisk::new(1);
    let mut db = create(&disk).unwrap();
    let _tx = db.commit(&put("key/0")).unwrap();
    let _tx = db.commit(&put("key/1")).unwrap();
    drop(db);
    assert!(check_plain_crash_open(Database::open(&disk), true, 0, 12, "two ahead").is_err());

    let disk = SimDisk::new(2);
    let mut db = create(&disk).unwrap();
    let _tx = db.commit(&put("wrong")).unwrap();
    drop(db);
    assert!(check_plain_crash_open(Database::open(&disk), true, 1, 12, "wrong key").is_err());
}

#[test]
fn a_missing_or_damaged_mark_is_reported_and_replaced() {
    for (damage, problem) in [
        (None, MarkProblem::Missing),
        (Some(vec![7_u8; 20]), MarkProblem::Damaged),
        (Some(Vec::new()), MarkProblem::Damaged),
    ] {
        let disk = SimDisk::new(1);
        let mut db = create(&disk).unwrap();
        assert_eq!(db.mark_problem(), None);
        let _tx = db.commit(&put("a")).unwrap();
        db.checkpoint().unwrap();
        drop(db);
        let disk = if let Some(bytes) = damage {
            overwrite(&disk, MARK_FILE, &bytes).unwrap();
            disk
        } else {
            let copy = SimDisk::new(2);
            for name in [DATA_FILE, WAL_FILE] {
                let mut file = copy.create(name).unwrap();
                file.write_at(0, &contents_of(&disk, name).unwrap())
                    .unwrap();
                file.sync().unwrap();
            }
            copy
        };
        let db = Database::open(&disk).unwrap();
        assert_eq!(db.mark_problem(), Some(problem));
        assert_eq!(marked(&disk).unwrap(), 1);
        drop(db);
        assert_eq!(Database::open(&disk).unwrap().mark_problem(), None);
    }
}

#[test]
fn create_refuses_a_directory_that_holds_only_a_mark() {
    let disk = SimDisk::new(1);
    let _mark = disk.create(MARK_FILE).unwrap();
    assert!(matches!(create(&disk), Err(DbError::AlreadyExists)));
}

#[test]
fn a_failed_background_sync_of_the_mark_stops_further_writes() {
    let disk = SimDisk::new(1);
    let mut db = create(&disk).unwrap();
    let before = disk.operations().unwrap();
    let _tx = db.commit(&put("a")).unwrap();
    let per_commit = disk.operations().unwrap().saturating_sub(before);
    disk.inject(
        disk.operations().unwrap().saturating_add(per_commit),
        Fault::Error(ErrorKind::Other),
    )
    .unwrap();
    let _tx = db.commit(&put("b")).unwrap();
    let before_c = disk.operations().unwrap();
    assert!(matches!(db.commit(&put("c")), Err(DbError::ReadOnly)));
    assert_eq!(
        disk.operations().unwrap(),
        before_c,
        "ReadOnly commit must not write to the journal"
    );
    assert!(matches!(db.commit(&put("d")), Err(DbError::ReadOnly)));
    drop(db);
    let mut reopened = Database::open(&disk).unwrap();
    assert_eq!(reopened.get(b"b").unwrap(), Some(b"value".to_vec()));
    assert_eq!(reopened.get(b"c").unwrap(), None);
}

#[test]
fn a_failed_background_sync_stops_a_checkpoint_before_it_writes() -> TestResult {
    let disk = SimDisk::new(1);
    let mut db = create(&disk)?;
    let before = disk.operations()?;
    let _tx = db.commit(&put("a"))?;
    let per_commit = disk.operations()?.saturating_sub(before);
    disk.inject(
        disk.operations()?.saturating_add(per_commit),
        Fault::Error(ErrorKind::Other),
    )?;
    let _tx = db.commit(&put("b"))?;
    let generation = db.superblock().generation;
    let before_checkpoint = disk.operations()?;
    assert!(matches!(db.checkpoint(), Err(DbError::ReadOnly)));
    assert_eq!(db.superblock().generation, generation);
    assert_eq!(disk.operations()?, before_checkpoint);
    assert!(matches!(db.commit(&put("c")), Err(DbError::ReadOnly)));
    Ok(())
}

#[test]
fn opening_a_damaged_mark_repairs_both_slots_with_one_sync() -> TestResult {
    let disk = SimDisk::new(1);
    let mut db = create(&disk)?;
    let _tx = db.commit(&put("a"))?;
    db.checkpoint()?;
    drop(db);
    overwrite(&disk, MARK_FILE, &[])?;

    let counted = CountingDisk::new(disk.clone());
    let db = Database::open(&counted)?;
    assert_eq!(db.mark_problem(), Some(MarkProblem::Damaged));
    assert_eq!(counted.mark_syncs.load(Ordering::SeqCst), 1);
    assert_eq!(counted.mark_writes.load(Ordering::SeqCst), 2);
    drop(db);

    let reopened = Database::open(&disk)?;
    assert_eq!(reopened.mark_problem(), None);
    Ok(())
}

#[test]
fn opening_a_mark_with_one_damaged_slot_rewrites_only_that_slot() -> TestResult {
    for damaged in SLOT_OFFSETS {
        let disk = SimDisk::new(1);
        let mut db = create(&disk)?;
        let _tx = db.commit(&put("a"))?;
        db.checkpoint()?;
        drop(db);
        let mut file = disk.open(MARK_FILE)?;
        file.write_at(damaged, &[0; 20])?;
        file.sync()?;
        drop(file);

        let counted = CountingDisk::new(disk.clone());
        let db = Database::open(&counted)?;
        assert_eq!(db.mark_problem(), Some(MarkProblem::Damaged));
        assert_eq!(counted.mark_syncs.load(Ordering::SeqCst), 1);
        assert_eq!(counted.mark_writes.load(Ordering::SeqCst), 1);
        assert_eq!(marked(&disk)?, 1);
        drop(db);

        let reopened = Database::open(&disk)?;
        assert_eq!(reopened.mark_problem(), None);
    }
    Ok(())
}

fn check_recreated_mark_open(
    reopened: Result<Database<SimFile>, DbError>,
    context: &str,
) -> Result<(), String> {
    let mut db = reopened.map_err(|err| format!("{context}: open failed: {err}"))?;
    db.check()
        .map_err(|err| format!("{context}: check failed: {err}"))?;
    let expected = match db.last_tx() {
        0 => BTreeMap::new(),
        1 => BTreeMap::from([(b"a".to_vec(), b"value".to_vec())]),
        other => {
            return Err(format!("{context}: unexpected last_tx {other}"));
        }
    };
    let expected_a = expected.get(b"a".as_slice()).cloned();
    if db
        .get(b"a")
        .map_err(|err| format!("{context}: get failed: {err}"))?
        != expected_a
    {
        return Err(format!("{context}: key 'a' does not match expected state"));
    }
    let mut user = BTreeMap::new();
    let scan = db
        .scan(..)
        .map_err(|err| format!("{context}: scan failed: {err}"))?;
    for entry in scan {
        let (key, value) = entry.map_err(|err| format!("{context}: scan item failed: {err}"))?;
        if !history::is_reserved_key(&key) {
            let _old = user.insert(key, value);
        }
    }
    if user != expected {
        return Err(format!("{context}: user state {user:?} != {expected:?}"));
    }
    Ok(())
}

#[test]
fn a_crash_while_recreating_a_missing_mark_never_refuses_the_start() {
    let source = SimDisk::new(1);
    let mut db = create(&source).unwrap();
    let _tx = db.commit(&put("a")).unwrap();
    let data = contents_of(&source, DATA_FILE).unwrap();
    let journal = contents_of(&source, WAL_FILE).unwrap();
    let unsynced_journal = |seed| {
        let disk = SimDisk::new(seed);
        let mut file = disk.create(DATA_FILE).unwrap();
        file.write_at(0, &data).unwrap();
        file.sync().unwrap();
        disk.create(WAL_FILE)
            .unwrap()
            .write_at(0, &journal)
            .unwrap();
        disk
    };
    let disk = unsynced_journal(0);
    let before = disk.operations().unwrap();
    drop(Database::open(&disk).unwrap());
    let steps = disk.operations().unwrap().saturating_sub(before);
    for step in 1..=steps {
        for seed in 0..40 {
            let disk = unsynced_journal(seed);
            disk.inject(
                disk.operations().unwrap().saturating_add(step),
                Fault::Crash,
            )
            .unwrap();
            let _error = Database::open(&disk).unwrap_err();
            let context = format!("step {step}, seed {seed}");
            check_recreated_mark_open(Database::open(&disk.restart().unwrap()), &context).unwrap();
        }
    }
}

#[test]
fn recreated_mark_checker_rejects_errors_and_wrong_state() {
    assert!(check_recreated_mark_open(Err(DbError::MissingJournal), "missing journal").is_err());
    assert!(check_recreated_mark_open(Err(DbError::ReadOnly), "read only").is_err());
    let disk = SimDisk::new(1);
    let mut db = create(&disk).unwrap();
    let _tx = db.commit(&put("wrong")).unwrap();
    drop(db);
    assert!(check_recreated_mark_open(Database::open(&disk), "wrong key").is_err());
    let disk = SimDisk::new(2);
    let mut db = create(&disk).unwrap();
    let _tx = db.commit(&put("a")).unwrap();
    let _tx = db.commit(&put("b")).unwrap();
    drop(db);
    assert!(check_recreated_mark_open(Database::open(&disk), "tx 2").is_err());
}

#[test]
fn a_mark_that_cannot_be_opened_is_not_treated_as_missing() {
    let prepare = || {
        let disk = SimDisk::new(1);
        drop(create(&disk).unwrap());
        disk
    };
    let disk = prepare();
    let before = disk.operations().unwrap();
    drop(Database::open(&disk).unwrap());
    let steps = disk.operations().unwrap().saturating_sub(before);
    for step in 1..=steps {
        let disk = prepare();
        disk.inject(
            disk.operations().unwrap().saturating_add(step),
            Fault::Error(ErrorKind::PermissionDenied),
        )
        .unwrap();
        match Database::open(&disk) {
            Ok(db) => assert!(
                matches!(
                    db.mark_problem(),
                    None | Some(MarkProblem::Unreadable(ErrorKind::PermissionDenied))
                ),
                "step {step}"
            ),
            Err(DbError::Io(err)) => {
                assert_eq!(err.kind(), ErrorKind::PermissionDenied, "step {step}");
            }
            Err(_) => {}
        }
    }
}
