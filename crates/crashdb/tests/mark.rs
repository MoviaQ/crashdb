use std::error::Error;
use std::io::ErrorKind;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crashdb::checksum::crc32c;
use crashdb::db::{Database, DbError, Options, Transaction};
use crashdb::disk::{Disk, DiskFile};
use crashdb::format::{Settings, Superblock};
use crashdb::mark::{MARK_FILE, MarkProblem, SLOT_OFFSETS};
use crashdb::sim::{Fault, SimDisk, SimFile};
use crashdb::store::DATA_FILE;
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

#[test]
fn a_plain_crash_never_refuses_the_start() {
    let run = |disk: &SimDisk, confirmed: &mut u64| -> Result<(), DbError> {
        let options = Options {
            cache_frames: 8,
            checkpoint_bytes: 300,
        };
        let mut db = Database::create_with(disk, Settings::default(), options)?;
        for i in 0..12_u64 {
            let _tx = db.commit(&put(&format!("key/{i}")))?;
            *confirmed = i.saturating_add(1);
        }
        Ok(())
    };
    let disk = SimDisk::new(0);
    run(&disk, &mut 0).unwrap();
    for operation in 1..=disk.operations().unwrap() {
        for seed in 0..20 {
            let disk = SimDisk::new(seed);
            disk.inject(operation, Fault::Crash).unwrap();
            let mut confirmed = 0;
            let _error = run(&disk, &mut confirmed).unwrap_err();
            let disk = disk.restart().unwrap();
            match Database::open(&disk) {
                Ok(mut db) => {
                    let found = db.scan(..).unwrap().count();
                    assert!(u64::try_from(found).unwrap() >= confirmed);
                }
                Err(err) => {
                    assert!(
                        confirmed == 0 && !matches!(err, DbError::ConfirmedDataLost { .. }),
                        "operation {operation}, seed {seed}: {err}"
                    );
                }
            }
        }
    }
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
            let reopened = Database::open(&disk.restart().unwrap());
            assert!(
                !matches!(reopened, Err(DbError::ConfirmedDataLost { .. })),
                "step {step}, seed {seed}"
            );
        }
    }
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
