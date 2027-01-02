use std::collections::BTreeMap;
use std::error::Error;
use std::io::ErrorKind;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crashdb::db::{Condition, Database, DbError, Limit, Options, Transaction};
use crashdb::disk::{Disk, DiskFile};
use crashdb::format::{Settings, Superblock};
use crashdb::history::{HistoryAnswer, HistoryEntry, header_key, is_reserved_key};
use crashdb::mark::MARK_FILE;
use crashdb::sim::{Fault, SimDisk, SimFile};
use crashdb::store::{DATA_FILE, StoreError};
use crashdb::tree::{MAX_KEY_LEN, MAX_VALUE_LEN};
use crashdb::wal::{
    self, MAX_GOAL_BYTES, MAX_GOAL_CHARS, MAX_TX_CHANGES, Record, RecordBody, WAL_FILE, WalError,
};

type Model = BTreeMap<Vec<u8>, Vec<u8>>;
type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const SMALL: Options = Options {
    cache_frames: 8,
    checkpoint_bytes: 600,
    events: None,
};

fn create(disk: &SimDisk) -> Result<Database<SimFile>, DbError> {
    Database::create(disk, Settings::default())
}

fn put(key: &str, value: &str) -> Transaction {
    let mut tx = Transaction::new("test");
    tx.put(key, value);
    tx
}

const MAX_SCAN_ENTRIES: usize = 200_000;

fn contents_limited<F: DiskFile>(db: &mut Database<F>, limit: usize) -> TestResult<Model> {
    db.check()?;
    let mut all = Model::new();
    let mut last: Option<Vec<u8>> = None;
    for entry in db.scan(..)? {
        let (key, value) = entry?;
        if let Some(previous) = &last
            && previous >= &key
        {
            return Err(format!("scan order violation: {previous:?} followed by {key:?}").into());
        }
        last = Some(key.clone());
        if all.len() >= limit {
            return Err(format!("scan exceeded limit of {limit} entries").into());
        }
        if !is_reserved_key(&key) {
            all.extend([(key, value)]);
        }
    }
    Ok(all)
}

fn contents<F: DiskFile>(db: &mut Database<F>) -> TestResult<Model> {
    contents_limited(db, MAX_SCAN_ENTRIES)
}

#[test]
fn contents_limited_rejects_exceeding_cap() {
    let disk = SimDisk::new(1);
    let mut db = create(&disk).unwrap();
    let mut tx = Transaction::new("three");
    tx.put("a", "1");
    tx.put("b", "2");
    tx.put("c", "3");
    let _tx = db.commit(&tx).unwrap();
    let err = contents_limited(&mut db, 2).unwrap_err();
    assert!(err.to_string().contains("exceeded limit of 2"));
}

fn value(db: &mut Database<SimFile>, key: &str) -> TestResult<Option<Vec<u8>>> {
    Ok(db.get(key.as_bytes())?)
}

fn restarted(disk: &SimDisk) -> std::io::Result<SimDisk> {
    if !disk.is_crashed()? {
        disk.crash()?;
    }
    disk.restart()
}

#[test]
fn committed_transactions_survive_a_crash_without_a_checkpoint() {
    let disk = SimDisk::new(1);
    let mut db = create(&disk).unwrap();
    assert_eq!(db.commit(&put("price/42", "69")).unwrap(), 1);
    let mut tx = Transaction::new("sale");
    tx.put("price/42", "59");
    tx.put("promo/42", "holiday");
    assert_eq!(db.commit(&tx).unwrap(), 2);

    let disk = restarted(&disk).unwrap();
    let mut db = Database::open(&disk).unwrap();
    assert_eq!(value(&mut db, "price/42").unwrap(), Some(b"59".to_vec()));
    assert_eq!(
        value(&mut db, "promo/42").unwrap(),
        Some(b"holiday".to_vec())
    );
    let mut tx = Transaction::new("clean up");
    tx.delete("promo/42");
    assert_eq!(db.commit(&tx).unwrap(), 3);
}

#[test]
fn opening_continues_a_healthy_journal_and_keeps_the_numbering() {
    let disk = SimDisk::new(1);
    let mut db = create(&disk).unwrap();
    let _tx = db.commit(&put("a", "1")).unwrap();
    let journal = journal_len(&disk).unwrap();
    drop(db);
    let mut db = Database::open(&disk).unwrap();
    assert_eq!(journal_len(&disk).unwrap(), journal);
    assert_eq!(db.last_tx(), 1);
    assert_eq!(db.commit(&put("b", "2")).unwrap(), 2);
    assert_eq!(journal_len(&disk).unwrap(), 2 * journal);
    drop(db);

    let mut db = Database::open(&restarted(&disk).unwrap()).unwrap();
    assert_eq!(db.last_tx(), 2);
    let expected = [("a", "1"), ("b", "2")].map(|(k, v)| (k.into(), v.into()));
    assert_eq!(contents(&mut db).unwrap(), Model::from(expected));
}

fn journal_len(disk: &SimDisk) -> std::io::Result<u64> {
    disk.open(WAL_FILE)?.len()
}

#[test]
fn closing_empties_the_journal_and_the_next_start_writes_nothing() {
    let disk = SimDisk::new(1);
    let mut db = create(&disk).unwrap();
    let _tx = db.commit(&put("a", "1")).unwrap();
    db.close().unwrap();
    assert_eq!(journal_len(&disk).unwrap(), 0);

    let mut db = Database::open(&Unwritable(disk)).unwrap();
    assert_eq!(db.get(b"a").unwrap(), Some(b"1".to_vec()));
    let superblock = *db.superblock();
    assert_eq!(superblock.checkpoint_tx_id, 1);
    assert_eq!(superblock.checkpoint_lsn, 3);
    db.close().unwrap();
}

struct Unwritable<T>(T);

fn refused<T>() -> std::io::Result<T> {
    Err(ErrorKind::ReadOnlyFilesystem.into())
}

impl<D: Disk> Disk for Unwritable<D> {
    type File = Unwritable<D::File>;

    fn create(&self, _name: &str) -> std::io::Result<Self::File> {
        refused()
    }

    fn open(&self, name: &str) -> std::io::Result<Self::File> {
        self.0.open(name).map(Unwritable)
    }
}

impl<F: DiskFile> DiskFile for Unwritable<F> {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read_at(offset, buf)
    }

    fn write_at(&mut self, _offset: u64, _buf: &[u8]) -> std::io::Result<()> {
        refused()
    }

    fn sync(&mut self) -> std::io::Result<()> {
        refused()
    }

    fn sync_soon(&mut self) -> std::io::Result<()> {
        refused()
    }

    fn check_sync(&self) -> std::io::Result<()> {
        self.0.check_sync()
    }

    fn set_len(&mut self, _len: u64) -> std::io::Result<()> {
        refused()
    }

    fn len(&self) -> std::io::Result<u64> {
        self.0.len()
    }

    fn try_lock(&mut self) -> std::io::Result<bool> {
        self.0.try_lock()
    }
}

#[test]
fn closing_after_a_disk_error_reports_it() {
    let disk = SimDisk::new(1);
    let mut db = create(&disk).unwrap();
    let next = disk.operations().unwrap() + 1;
    disk.inject(next, Fault::Error(ErrorKind::Other)).unwrap();
    let _err = db.commit(&put("a", "1")).unwrap_err();
    assert!(matches!(db.close(), Err(DbError::ReadOnly)));
}

#[test]
fn a_transaction_seen_after_a_failed_sync_survives_a_power_loss() {
    let mut seen = 0;
    for seed in 0..50 {
        let disk = SimDisk::new(seed);
        let mut db = create(&disk).unwrap();
        let sync = disk.operations().unwrap() + 2;
        disk.inject(sync, Fault::Error(ErrorKind::Other)).unwrap();
        assert!(matches!(
            db.commit(&put("a", "1")),
            Err(DbError::CommitUnknown(_))
        ));
        drop(db);
        let found = value(&mut Database::open(&disk).unwrap(), "a").unwrap();
        seen += u32::from(found.is_some());
        let mut db = Database::open(&restarted(&disk).unwrap()).unwrap();
        assert_eq!(value(&mut db, "a").unwrap(), found, "seed {seed}");
    }
    assert!(seen > 0);
}

#[test]
fn an_unfinished_transaction_is_removed_before_new_ones() {
    let disk = SimDisk::new(1);
    let mut db = create(&disk).unwrap();
    let _tx = db.commit(&put("a", "1")).unwrap();
    let whole = journal_len(&disk).unwrap();
    let _tx = db.commit(&put("lost", "2")).unwrap();
    let wal_id = db.superblock().wal_id;
    let mark_after_first = {
        let disk = SimDisk::new(1);
        let mut db = create(&disk).unwrap();
        let _tx = db.commit(&put("a", "1")).unwrap();
        drop(db);
        file_bytes(&disk, MARK_FILE).unwrap()
    };
    drop(db);
    let mut journal = file_bytes(&disk, WAL_FILE).unwrap();
    let second = usize::try_from(whole).unwrap();
    let (_begin, begin_len) = wal::decode_record(&journal[second..], whole, &wal_id).unwrap();
    journal.truncate(second + begin_len);
    for (name, bytes) in [(WAL_FILE, journal), (MARK_FILE, mark_after_first)] {
        let mut file = disk.open(name).unwrap();
        file.set_len(0).unwrap();
        file.write_at(0, &bytes).unwrap();
        file.sync().unwrap();
    }

    let mut db = Database::open(&disk).unwrap();
    assert_eq!(journal_len(&disk).unwrap(), 0);
    assert_eq!(db.last_tx(), 1);
    assert_eq!(db.commit(&put("b", "2")).unwrap(), 2);
    let mut db = Database::open(&restarted(&disk).unwrap()).unwrap();
    assert_eq!(value(&mut db, "lost").unwrap(), None);
    assert_eq!(value(&mut db, "b").unwrap(), Some(b"2".to_vec()));
}

fn file_bytes(disk: &SimDisk, name: &str) -> TestResult<Vec<u8>> {
    let file = disk.open(name)?;
    let mut bytes = vec![0; usize::try_from(file.len()?)?];
    file.read_exact_at(0, &mut bytes)?;
    Ok(bytes)
}

#[derive(Debug, PartialEq, Eq)]
enum Reopened {
    WithoutFailure,
    WithoutCrash,
    Crashed,
}

fn reopened_after_a_failed_checkpoint(
    seed: u64,
    failed: u64,
    crashed: u64,
) -> TestResult<Reopened> {
    let disk = SimDisk::new(seed);
    let mut db = create(&disk)?;
    let _tx = db.commit(&put("a", "1"))?;
    disk.inject(
        disk.operations()?.wrapping_add(failed),
        Fault::Error(ErrorKind::Other),
    )?;
    if db.checkpoint().is_ok() {
        return Ok(Reopened::WithoutFailure);
    }
    drop(db);

    let mut db = Database::open(&disk)?;
    disk.inject(disk.operations()?.wrapping_add(crashed), Fault::Crash)?;
    let confirmed = db.commit(&put("b", "2")).is_ok();
    let finished = db.checkpoint().is_ok() && db.commit(&put("c", "3")).is_ok();
    drop(db);
    if !disk.is_crashed()? {
        return Ok(Reopened::WithoutCrash);
    }

    let mut db = Database::open(&restarted(&disk)?)?;
    db.check()?;
    let context = format!("seed {seed}, failed {failed}, crashed {crashed}");
    assert_eq!(value(&mut db, "a")?, Some(b"1".to_vec()), "{context}");
    if confirmed {
        assert_eq!(value(&mut db, "b")?, Some(b"2".to_vec()), "{context}");
    }
    if finished {
        assert_eq!(value(&mut db, "c")?, Some(b"3".to_vec()), "{context}");
    }
    Ok(Reopened::Crashed)
}

#[test]
fn a_start_after_a_failed_checkpoint_loses_nothing_in_a_later_crash() {
    let mut crashes = 0;
    for seed in 0..10 {
        for failed in 1.. {
            let last = (1..)
                .map(|crashed| reopened_after_a_failed_checkpoint(seed, failed, crashed).unwrap())
                .inspect(|reopened| crashes += u32::from(*reopened == Reopened::Crashed))
                .find(|reopened| *reopened != Reopened::Crashed);
            if last == Some(Reopened::WithoutFailure) {
                break;
            }
        }
    }
    assert!(crashes > 500, "{crashes}");
}

#[test]
fn a_failed_condition_writes_nothing() {
    let disk = SimDisk::new(1);
    let mut db = create(&disk).unwrap();
    let _tx = db.commit(&put("price", "69")).unwrap();
    let journal = disk.open(WAL_FILE).unwrap().len().unwrap();

    let mut tx = Transaction::new("sale");
    tx.put("other", "x");
    tx.put_if("price", "59", Condition::Value(b"65".to_vec()));
    let err = db.commit(&tx).unwrap_err();
    assert!(matches!(
        &err,
        DbError::ConditionFailed { key, expected: Some(expected), actual: Some(actual) }
            if key == b"price" && expected == b"65" && actual == b"69"
    ));
    assert_eq!(value(&mut db, "other").unwrap(), None);
    assert_eq!(disk.open(WAL_FILE).unwrap().len().unwrap(), journal);

    let mut tx = Transaction::new("create");
    tx.put_if("price", "1", Condition::Absent);
    assert!(matches!(
        db.commit(&tx),
        Err(DbError::ConditionFailed { expected: None, .. })
    ));

    let mut tx = Transaction::new("remove");
    tx.delete_if("missing", Condition::Value(b"1".to_vec()));
    assert!(matches!(
        db.commit(&tx),
        Err(DbError::ConditionFailed { actual: None, .. })
    ));
}

#[test]
fn conditions_that_hold_are_applied_and_see_earlier_commits() {
    let disk = SimDisk::new(1);
    let mut db = create(&disk).unwrap();
    let mut tx = Transaction::new("create");
    tx.put_if("price", "69", Condition::Absent);
    let _tx = db.commit(&tx).unwrap();
    let mut tx = Transaction::new("sale");
    tx.put_if("price", "59", Condition::Value(b"69".to_vec()));
    let _tx = db.commit(&tx).unwrap();
    let mut tx = Transaction::new("remove");
    tx.delete_if("price", Condition::Value(b"59".to_vec()));
    let _tx = db.commit(&tx).unwrap();
    assert_eq!(value(&mut db, "price").unwrap(), None);
}

fn refusal(tx: &Transaction) -> TestResult<DbError> {
    let disk = SimDisk::new(1);
    let mut db = create(&disk)?;
    let err = db.commit(tx).err().ok_or("the transaction was accepted")?;
    assert!(disk.open(WAL_FILE)?.is_empty()?);
    assert_eq!(db.commit(&put("ok", "1"))?, 1);
    Ok(err)
}

fn over_limit(tx: &Transaction, limit: Limit, actual: usize) -> TestResult {
    let err = refusal(tx)?;
    assert!(
        matches!(&err, DbError::LimitExceeded { limit: l, actual: a } if *l == limit && *a == actual),
        "{err}"
    );
    Ok(())
}

#[test]
fn limits_are_refused_with_the_excess() {
    let mut tx = Transaction::new("test");
    tx.put(vec![b'k'; MAX_KEY_LEN + 1], "v");
    over_limit(&tx, Limit::KeyBytes, MAX_KEY_LEN + 1).unwrap();

    let mut tx = Transaction::new("test");
    tx.delete(vec![b'k'; MAX_KEY_LEN + 1]);
    over_limit(&tx, Limit::KeyBytes, MAX_KEY_LEN + 1).unwrap();

    let mut tx = Transaction::new("test");
    tx.put("k", vec![0; MAX_VALUE_LEN + 1]);
    over_limit(&tx, Limit::ValueBytes, MAX_VALUE_LEN + 1).unwrap();

    over_limit(
        &Transaction::new("a".repeat(MAX_GOAL_CHARS + 1)),
        Limit::GoalChars,
        MAX_GOAL_CHARS + 1,
    )
    .unwrap();
    over_limit(
        &Transaction::new("🦀".repeat(MAX_GOAL_BYTES / 4 + 1)),
        Limit::GoalBytes,
        MAX_GOAL_BYTES + 4,
    )
    .unwrap();

    let mut tx = Transaction::new("test");
    for i in 0..=MAX_TX_CHANGES {
        tx.put(format!("{i}"), "v");
    }
    over_limit(&tx, Limit::Changes, MAX_TX_CHANGES + 1).unwrap();

    let message = DbError::LimitExceeded {
        limit: Limit::KeyBytes,
        actual: MAX_KEY_LEN + 2,
    }
    .to_string();
    assert_eq!(
        message,
        "key has 130 bytes, the limit is 128 (2 over). Nothing was written."
    );
}

#[test]
fn the_largest_allowed_transaction_survives_a_crash() {
    let disk = SimDisk::new(1);
    let mut db = create(&disk).unwrap();
    let mut tx = Transaction::new("g".repeat(MAX_GOAL_CHARS));
    for i in 0..MAX_TX_CHANGES {
        tx.put(format!("{i:0MAX_KEY_LEN$}"), vec![1; MAX_VALUE_LEN]);
    }
    let _tx = db.commit(&tx).unwrap();
    let mut db = Database::open(&restarted(&disk).unwrap()).unwrap();
    assert_eq!(contents(&mut db).unwrap().len(), MAX_TX_CHANGES);
}

#[test]
fn a_transaction_without_changes_commits_and_records_its_goal() -> TestResult {
    let disk = SimDisk::new(1);
    let mut db = create(&disk)?;
    assert_eq!(db.commit(&put("a", "1"))?, 1);
    let empty = Transaction::new("no changes");
    assert_eq!(db.commit(&empty)?, 2);
    let model = Model::from([(b"a".to_vec(), b"1".to_vec())]);
    assert_eq!(contents(&mut db)?, model);
    let header = db
        .get(&header_key(2))?
        .ok_or("zero-change transaction did not store its history header")?;
    assert_eq!(HistoryEntry::decode_value(2, &header)?.goal, "no changes");
    let found = db.history(b"a")?;
    let HistoryAnswer::Found(entry) = found else {
        return Err(format!("history of changed key was lost: {found:?}").into());
    };
    assert_eq!((entry.tx_id, entry.goal.as_str()), (1, "test"));

    let mut reopened = Database::open(&restarted(&disk)?)?;
    assert_eq!(contents(&mut reopened)?, model);
    let header = reopened
        .get(&header_key(2))?
        .ok_or("zero-change history header was lost after reopening")?;
    assert_eq!(HistoryEntry::decode_value(2, &header)?.goal, "no changes");
    assert_eq!(reopened.commit(&put("b", "2"))?, 3);
    assert_eq!(
        contents(&mut reopened)?,
        Model::from([
            (b"a".to_vec(), b"1".to_vec()),
            (b"b".to_vec(), b"2".to_vec()),
        ])
    );
    Ok(())
}

#[test]
fn a_goal_at_the_byte_limit_commits_and_survives_a_crash() -> TestResult {
    let disk = SimDisk::new(1);
    let mut db = create(&disk)?;
    let goal = "🦀".repeat(MAX_GOAL_BYTES / 4);
    assert_eq!(goal.len(), MAX_GOAL_BYTES);
    assert!(goal.chars().count() <= MAX_GOAL_CHARS);
    let mut tx = Transaction::new(goal.clone());
    tx.put("key", "value");
    assert_eq!(db.commit(&tx)?, 1);

    let mut reopened = Database::open(&restarted(&disk)?)?;
    assert_eq!(value(&mut reopened, "key")?, Some(b"value".to_vec()));
    let found = reopened.history(b"key")?;
    let HistoryAnswer::Found(entry) = found else {
        return Err(format!("history entry missing: {found:?}").into());
    };
    assert_eq!(entry.goal, goal);
    Ok(())
}

#[test]
fn a_repeated_key_is_refused() {
    let mut tx = Transaction::new("test");
    tx.put("k", "1");
    tx.delete("k");
    assert!(matches!(refusal(&tx).unwrap(), DbError::DuplicateKey { key } if key == b"k"));
}

#[test]
fn goal_is_required_only_when_the_setting_says_so() {
    let mut tx = Transaction::new("");
    tx.put("k", "v");
    assert!(matches!(refusal(&tx).unwrap(), DbError::GoalRequired));

    let disk = SimDisk::new(1);
    let settings = Settings {
        require_goal: false,
        ..Settings::default()
    };
    let mut db = Database::create(&disk, settings).unwrap();
    assert_eq!(db.commit(&tx).unwrap(), 1);
}

#[test]
fn a_disk_error_during_commit_stops_further_writes() {
    for step in 1..=2 {
        let disk = SimDisk::new(step);
        let mut db = create(&disk).unwrap();
        let _tx = db.commit(&put("a", "1")).unwrap();
        disk.inject(
            disk.operations().unwrap() + step,
            Fault::Error(ErrorKind::Other),
        )
        .unwrap();
        assert!(matches!(
            db.commit(&put("b", "2")),
            Err(DbError::CommitUnknown(_))
        ));
        assert!(matches!(db.commit(&put("c", "3")), Err(DbError::ReadOnly)));
        assert!(matches!(db.checkpoint(), Err(DbError::ReadOnly)));
        assert_eq!(value(&mut db, "a").unwrap(), Some(b"1".to_vec()));
        assert_eq!(value(&mut db, "b").unwrap(), None);
    }
}

#[test]
fn a_failed_checkpoint_stops_further_writes() {
    let disk = SimDisk::new(1);
    let mut db = create(&disk).unwrap();
    let _tx = db.commit(&put("a", "1")).unwrap();
    disk.inject(
        disk.operations().unwrap() + 1,
        Fault::Error(ErrorKind::Other),
    )
    .unwrap();
    assert!(matches!(db.checkpoint(), Err(DbError::Store(_))));
    assert!(matches!(db.commit(&put("b", "2")), Err(DbError::ReadOnly)));
}

#[test]
fn create_refuses_an_existing_journal_even_with_an_empty_data_file() {
    let disk = SimDisk::new(1);
    let _journal = disk.create(WAL_FILE).unwrap();
    assert!(matches!(create(&disk), Err(DbError::AlreadyExists)));
    let _data = disk.create(DATA_FILE).unwrap();
    assert!(matches!(create(&disk), Err(DbError::AlreadyExists)));

    let disk = SimDisk::new(1);
    let db = create(&disk).unwrap();
    drop(db);
    assert!(matches!(create(&disk), Err(DbError::AlreadyExists)));
}

#[test]
fn a_missing_journal_of_a_used_database_is_refused() {
    let disk = SimDisk::new(1);
    let db = create(&disk).unwrap();
    let superblock = *db.superblock();
    drop(db);
    let mut db = Database::open(&disk).unwrap();
    let _tx = db.commit(&put("a", "1")).unwrap();
    db.checkpoint().unwrap();
    assert!(db.superblock().generation > superblock.generation);
    let copy = copy_of_the_data_file(&disk).unwrap();
    assert!(matches!(
        Database::open(&copy),
        Err(DbError::MissingJournal)
    ));
}

fn open_with_journal(
    records: &[(u64, u64, RecordBody)],
) -> TestResult<Result<Database<SimFile>, DbError>> {
    let disk = SimDisk::new(1);
    let wal_id = create(&disk)?.superblock().wal_id;
    let mut bytes = Vec::new();
    for (lsn, tx_id, body) in records {
        let record = Record {
            lsn: *lsn,
            tx_id: *tx_id,
            body: body.clone(),
        };
        let offset = u64::try_from(bytes.len())?;
        bytes.extend(record.encode(offset, &wal_id)?);
    }
    let mut file = disk.open(WAL_FILE)?;
    file.write_at(0, &bytes)?;
    file.sync()?;
    assert_eq!(wal::read(&file, &wal_id)?.records.len(), records.len());
    Ok(Database::open(&disk))
}

#[test]
fn a_journal_that_the_engine_could_not_have_written_is_refused() {
    let begin = || RecordBody::Begin {
        goal: String::new(),
        confirmed_through: 0,
    };
    let change = || RecordBody::Put {
        key: b"k".to_vec(),
        value: b"v".to_vec(),
    };
    let commit = |change_count| RecordBody::Commit {
        commit_time: 0,
        change_count,
    };
    let cases: [&[(u64, u64, RecordBody)]; 6] = [
        &[(2, 1, begin())],
        &[(1, 2, begin())],
        &[(1, 1, change())],
        &[(1, 1, begin()), (2, 1, begin())],
        &[(1, 1, begin()), (2, 2, change())],
        &[(1, 1, begin()), (2, 1, change()), (3, 1, commit(2))],
    ];
    for records in cases {
        assert!(
            matches!(
                open_with_journal(records).unwrap(),
                Err(DbError::InconsistentJournal { .. })
            ),
            "{records:?}"
        );
    }
    let mut db = open_with_journal(&[(1, 1, begin()), (2, 1, change())])
        .unwrap()
        .unwrap();
    assert_eq!(value(&mut db, "k").unwrap(), None);
}

#[test]
fn replay_rejects_reserved_history_keys() {
    let records = [
        (
            1,
            1,
            RecordBody::Begin {
                goal: "test".to_string(),
                confirmed_through: 0,
            },
        ),
        (
            2,
            1,
            RecordBody::Put {
                key: b"_history/evil".to_vec(),
                value: b"v".to_vec(),
            },
        ),
        (
            3,
            1,
            RecordBody::Commit {
                commit_time: 0,
                change_count: 1,
            },
        ),
    ];
    assert!(
        matches!(
            open_with_journal(&records).unwrap(),
            Err(DbError::InconsistentJournal { lsn: 3 })
        ),
        "{records:?}"
    );
}

#[test]
fn replay_rejects_duplicate_keys_in_one_transaction() {
    let records = [
        (
            1,
            1,
            RecordBody::Begin {
                goal: "test".to_string(),
                confirmed_through: 0,
            },
        ),
        (
            2,
            1,
            RecordBody::Put {
                key: b"k".to_vec(),
                value: b"v1".to_vec(),
            },
        ),
        (
            3,
            1,
            RecordBody::Put {
                key: b"k".to_vec(),
                value: b"v2".to_vec(),
            },
        ),
        (
            4,
            1,
            RecordBody::Commit {
                commit_time: 0,
                change_count: 2,
            },
        ),
    ];
    assert!(
        matches!(
            open_with_journal(&records).unwrap(),
            Err(DbError::InconsistentJournal { lsn: 4 })
        ),
        "{records:?}"
    );
}

#[test]
fn replay_rejects_empty_goal_when_required() {
    let records = [
        (
            1,
            1,
            RecordBody::Begin {
                goal: String::new(),
                confirmed_through: 0,
            },
        ),
        (
            2,
            1,
            RecordBody::Put {
                key: b"k".to_vec(),
                value: b"v".to_vec(),
            },
        ),
        (
            3,
            1,
            RecordBody::Commit {
                commit_time: 0,
                change_count: 1,
            },
        ),
    ];
    assert!(
        matches!(
            open_with_journal(&records).unwrap(),
            Err(DbError::InconsistentJournal { lsn: 3 })
        ),
        "{records:?}"
    );
}

#[test]
fn a_journal_with_more_changes_than_a_transaction_may_have_is_refused() {
    let mut records = vec![(
        1,
        1,
        RecordBody::Begin {
            goal: String::new(),
            confirmed_through: 0,
        },
    )];
    for i in 0..=u64::try_from(MAX_TX_CHANGES).unwrap() {
        records.push((
            i.saturating_add(2),
            1,
            RecordBody::Delete { key: b"k".to_vec() },
        ));
    }
    assert!(matches!(
        open_with_journal(&records).unwrap(),
        Err(DbError::InconsistentJournal { lsn: 1002 })
    ));
}

struct TrackingDisk<D> {
    inner: D,
    wal_written: Arc<AtomicBool>,
}

struct TrackingFile<F> {
    inner: F,
    is_wal: bool,
    wal_written: Arc<AtomicBool>,
}

impl<D: Disk> TrackingDisk<D> {
    fn new(inner: D) -> Self {
        Self {
            inner,
            wal_written: Arc::new(AtomicBool::new(false)),
        }
    }

    fn reset_wal_written(&self) {
        self.wal_written.store(false, Ordering::SeqCst);
    }

    fn wal_written(&self) -> bool {
        self.wal_written.load(Ordering::SeqCst)
    }
}

impl<D: Disk> Disk for TrackingDisk<D> {
    type File = TrackingFile<D::File>;

    fn create(&self, name: &str) -> std::io::Result<Self::File> {
        self.inner.create(name).map(|inner| TrackingFile {
            inner,
            is_wal: name == WAL_FILE,
            wal_written: Arc::clone(&self.wal_written),
        })
    }

    fn open(&self, name: &str) -> std::io::Result<Self::File> {
        self.inner.open(name).map(|inner| TrackingFile {
            inner,
            is_wal: name == WAL_FILE,
            wal_written: Arc::clone(&self.wal_written),
        })
    }
}

impl<F: DiskFile> DiskFile for TrackingFile<F> {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read_at(offset, buf)
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> std::io::Result<()> {
        if self.is_wal && !buf.is_empty() {
            self.wal_written.store(true, Ordering::SeqCst);
        }
        self.inner.write_at(offset, buf)
    }

    fn sync(&mut self) -> std::io::Result<()> {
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

#[derive(Default)]
struct Client {
    created: bool,
    confirmed: Model,
    in_flight: Option<Model>,
}

fn record_commit_outcome(
    client: &mut Client,
    next: Model,
    outcome: &Result<u64, DbError>,
    wal_written: bool,
) {
    match outcome {
        Ok(_) => {
            client.confirmed = next;
            client.in_flight = None;
        }
        Err(DbError::CommitUnknown(_)) if wal_written => {
            client.in_flight = Some(next);
        }
        Err(_) => {
            client.in_flight = None;
        }
    }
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

fn scenario(disk: &SimDisk, client: &mut Client) -> Result<(), DbError> {
    let tracked = TrackingDisk::new(disk.clone());
    let mut db = Database::create_with(&tracked, Settings::default(), SMALL)?;
    client.created = true;
    for round in 0..8_u32 {
        let mut tx = Transaction::new(format!("round {round}"));
        let mut next = client.confirmed.clone();
        for i in 0..4_u32 {
            let key = format!("key/{}", (round.wrapping_mul(3).wrapping_add(i)) % 11).into_bytes();
            if round.wrapping_add(i) % 5 == 4 {
                tx.delete(key.clone());
                let _old = next.remove(&key);
            } else {
                let value = format!("{round}/{i}/").repeat(20).into_bytes();
                tx.put(key.clone(), value.clone());
                next.extend([(key, value)]);
            }
        }
        tracked.reset_wal_written();
        let outcome = db.commit(&tx);
        record_commit_outcome(client, next, &outcome, tracked.wal_written());
        let _tx = outcome?;
        if round == 4 {
            drop(db);
            db = Database::open_with(&tracked, SMALL)?;
        }
    }
    Ok(())
}

fn verify(disk: &SimDisk, client: &Client, context: &str) -> TestResult {
    let mut db = match Database::open_with(disk, SMALL) {
        Ok(db) => db,
        Err(err) if !client.created && is_incomplete_creation_error(&err) => {
            create(disk).or_else(|_| Database::open(disk))?
        }
        Err(err) => return Err(format!("{context}: {err}").into()),
    };
    let found = contents(&mut db)?;
    let allowed = found == client.confirmed
        || (client.in_flight.is_some() && Some(&found) == client.in_flight.as_ref());
    if !allowed {
        return Err(format!(
            "{context}: state {found:?} matches neither confirmed {:?} nor allowed in_flight {:?}",
            client.confirmed, client.in_flight
        )
        .into());
    }
    let _tx = db.commit(&put("after", "1"))?;
    let mut db = Database::open(&restarted(disk)?)?;
    let mut expected = found;
    expected.extend([(b"after".to_vec(), b"1".to_vec())]);
    assert_eq!(contents(&mut db)?, expected, "{context}");
    Ok(())
}

#[test]
fn commit_outcome_and_verify_reject_disallowed_in_flight_states() {
    let mut client = Client::default();
    let next = Model::from([(b"k".to_vec(), b"v".to_vec())]);
    record_commit_outcome(&mut client, next.clone(), &Err(DbError::ReadOnly), true);
    assert!(client.in_flight.is_none());
    record_commit_outcome(
        &mut client,
        next.clone(),
        &Err(DbError::CommitUnknown(std::io::Error::other("before wal"))),
        false,
    );
    assert!(client.in_flight.is_none());
    record_commit_outcome(
        &mut client,
        next.clone(),
        &Err(DbError::CommitUnknown(std::io::Error::other("after wal"))),
        true,
    );
    assert_eq!(client.in_flight, Some(next));

    let disk = SimDisk::new(1);
    let mut db = create(&disk).unwrap();
    let _tx = db.commit(&put("extra", "1")).unwrap();
    drop(db);
    let strict_client = Client {
        created: true,
        confirmed: Model::new(),
        in_flight: None,
    };
    assert!(verify(&disk, &strict_client, "disallowed in_flight").is_err());
    assert!(!is_incomplete_creation_error(&DbError::MissingJournal));
    assert!(!is_incomplete_creation_error(&DbError::ConfirmedDataLost {
        recovered: 0,
        confirmed: 1
    }));
}

fn operations_of_the_scenario() -> TestResult<u64> {
    let disk = SimDisk::new(0);
    scenario(&disk, &mut Client::default())?;
    Ok(disk.operations()?)
}

fn fault_at_every_operation(fault: Fault) -> TestResult {
    for operation in 1..=operations_of_the_scenario()? {
        let disk = SimDisk::new(operation);
        let mut client = Client::default();
        disk.inject(operation, fault)?;
        let _outcome = scenario(&disk, &mut client);
        let disk = restarted(&disk)?;
        verify(&disk, &client, &format!("{fault:?} at {operation}"))?;
    }
    Ok(())
}

#[test]
fn a_crash_at_every_disk_operation_keeps_transactions_whole() {
    fault_at_every_operation(Fault::Crash).unwrap();
}

#[test]
fn an_error_at_every_disk_operation_keeps_transactions_whole() {
    fault_at_every_operation(Fault::Error(ErrorKind::Other)).unwrap();
}

#[test]
fn a_crash_during_recovery_keeps_transactions_whole() {
    let prepare = |seed| {
        let disk = SimDisk::new(seed);
        let mut db = create(&disk).unwrap();
        let mut client = Client {
            created: true,
            ..Client::default()
        };
        for i in 0..5 {
            let key = format!("key/{i}");
            let _tx = db.commit(&put(&key, "v")).unwrap();
            client.confirmed.extend([(key.into_bytes(), b"v".to_vec())]);
        }
        (restarted(&disk).unwrap(), client)
    };
    let (disk, _client) = prepare(0);
    let before = disk.operations().unwrap();
    drop(Database::open(&disk).unwrap());
    let recovery = disk.operations().unwrap() - before;

    for step in 1..=recovery {
        for seed in 0..8 {
            let (disk, client) = prepare(seed);
            disk.inject(disk.operations().unwrap() + step, Fault::Crash)
                .unwrap();
            let _error = Database::open(&disk).unwrap_err();
            let disk = restarted(&disk).unwrap();
            verify(
                &disk,
                &client,
                &format!("recovery step {step}, seed {seed}"),
            )
            .unwrap();
        }
    }
}

fn copy_of_the_data_file(disk: &SimDisk) -> TestResult<SimDisk> {
    let data = disk.open(DATA_FILE)?;
    let mut bytes = vec![0; usize::try_from(data.len()?)?];
    data.read_exact_at(0, &mut bytes)?;
    let copy = SimDisk::new(2);
    let mut file = copy.create(DATA_FILE)?;
    file.write_at(0, &bytes)?;
    file.sync()?;
    Ok(copy)
}

#[test]
fn a_new_database_without_a_journal_is_opened() {
    let disk = SimDisk::new(1);
    drop(create(&disk).unwrap());
    let copy = copy_of_the_data_file(&disk).unwrap();
    let mut db = Database::open(&copy).unwrap();
    assert_eq!(db.commit(&put("a", "1")).unwrap(), 1);
}

#[test]
fn a_disk_error_is_not_mistaken_for_a_missing_journal() {
    let disk = SimDisk::new(1);
    disk.inject(1, Fault::Error(ErrorKind::PermissionDenied))
        .unwrap();
    assert!(matches!(create(&disk), Err(DbError::Io(_))));

    let prepare = || {
        let disk = SimDisk::new(1);
        drop(create(&disk).unwrap());
        disk
    };
    let disk = prepare();
    let before = disk.operations().unwrap();
    drop(Database::open(&disk).unwrap());
    let steps = disk.operations().unwrap() - before;
    for step in 1..=steps {
        let disk = prepare();
        disk.inject(
            disk.operations().unwrap() + step,
            Fault::Error(ErrorKind::PermissionDenied),
        )
        .unwrap();
        if let Err(err) = Database::open(&disk) {
            assert!(!matches!(err, DbError::MissingJournal), "step {step}");
        }
    }
}

#[test]
fn check_reports_a_damaged_tree() {
    let disk = SimDisk::new(1);
    let mut db = create(&disk).unwrap();
    disk.corrupt(DATA_FILE, 8192..8193).unwrap();
    assert!(matches!(db.check(), Err(DbError::Store(_))));
}

#[test]
fn errors_keep_their_cause() {
    let io = || std::io::Error::other("cause");
    for err in [
        DbError::Io(io()),
        DbError::CommitUnknown(io()),
        DbError::Journal(WalError::BadMagic),
        DbError::Store(StoreError::Unfinished),
    ] {
        assert!(err.source().is_some(), "{err}");
    }
    assert!(DbError::ReadOnly.source().is_none());
}

#[test]
fn a_fault_during_history_cleanup_does_not_expose_partial_commit() {
    let settings = Settings {
        history_len: 1,
        ..Settings::default()
    };
    let options = Options {
        cache_frames: 1,
        ..Options::default()
    };
    let mut tx1 = Transaction::new("first");
    for i in 0..80_u32 {
        tx1.put(format!("k{i:03}"), "v".repeat(100));
    }
    let mut tx2 = Transaction::new("second");
    tx2.put("z1", "v1");
    tx2.put("z2", "v2");

    let mut saw_cleanup_fault = false;
    for step in 1..=20 {
        let trial_disk = SimDisk::new(1);
        let mut trial = Database::create_with(&trial_disk, settings, options.clone()).unwrap();
        let _tx1 = trial.commit(&tx1).unwrap();
        trial.checkpoint().unwrap();
        let start = trial_disk.operations().unwrap();
        trial_disk
            .inject(start + step, Fault::Error(ErrorKind::PermissionDenied))
            .unwrap();
        let Ok(err) = trial.commit(&tx2).map_or_else(Ok, |_| Err(())) else {
            break;
        };
        assert!(matches!(err, DbError::CommitUnknown(_)));
        assert!(matches!(
            trial.commit(&put("k4", "v4")),
            Err(DbError::ReadOnly)
        ));
        let z1 = value(&mut trial, "z1").unwrap();
        let z2 = value(&mut trial, "z2").unwrap();
        assert_eq!(
            z1.is_some(),
            z2.is_some(),
            "step {step}: partial transaction visible"
        );
        if z1.is_none() && step > 2 {
            saw_cleanup_fault = true;
            assert!(
                matches!(
                    trial.history(b"k000").unwrap(),
                    crashdb::history::HistoryAnswer::Found(_)
                ),
                "step {step}: history must match prior committed state"
            );
        }
    }
    assert!(
        saw_cleanup_fault,
        "expected at least one fault during apply"
    );
}

#[test]
fn a_fault_during_mark_advance_keeps_get_and_history_consistent() {
    let disk = SimDisk::new(1);
    let mut db = create(&disk).unwrap();
    let _tx1 = db.commit(&put("a", "1")).unwrap();
    let start = disk.operations().unwrap();
    disk.inject(start + 3, Fault::Error(ErrorKind::PermissionDenied))
        .unwrap();
    assert!(matches!(
        db.commit(&put("b", "2")),
        Err(DbError::CommitUnknown(_))
    ));
    assert!(matches!(db.commit(&put("c", "3")), Err(DbError::ReadOnly)));

    let b_in_memory = value(&mut db, "b").unwrap();
    let b_history = db.history(b"b").unwrap();
    assert_eq!(
        b_in_memory.is_some(),
        matches!(b_history, crashdb::history::HistoryAnswer::Found(_)),
        "get and history disagree after mark.advance failure"
    );

    drop(db);
    let mut reopened = Database::open(&disk).unwrap();
    assert_eq!(value(&mut reopened, "b").unwrap(), b_in_memory);
}

fn kept_after_failed_settings(seed: u64, failed: u64) -> TestResult<bool> {
    let disk = SimDisk::new(seed);
    let mut db = create(&disk)?;
    let _tx = db.commit(&put("a", "1"))?;
    db.close()?;
    let mut db = Database::open(&disk)?;
    let mut settings = db.superblock().settings;
    settings.history_len = settings.history_len.wrapping_add(1);
    disk.inject(
        disk.operations()?.wrapping_add(failed),
        Fault::Error(ErrorKind::Other),
    )?;
    if db.set_settings(settings).is_ok() {
        return Ok(false);
    }
    drop(db);

    let mut db = Database::open(&disk)?;
    let _tx = db.commit(&put("b", "2"))?;
    drop(db);
    let mut db = Database::open(&restarted(&disk)?)?;
    let context = format!("seed {seed}, failed {failed}");
    assert_eq!(value(&mut db, "a")?, Some(b"1".to_vec()), "{context}");
    assert_eq!(value(&mut db, "b")?, Some(b"2".to_vec()), "{context}");
    Ok(true)
}

#[test]
fn a_commit_after_a_failed_settings_change_survives_a_power_loss() {
    for seed in 0..50 {
        let passed = (1..100).find(|failed| !kept_after_failed_settings(seed, *failed).unwrap());
        assert!(passed.is_some_and(|first| first > 5), "{passed:?}");
    }
}

fn rewrite_newest_superblock_and_open(
    edit: impl FnOnce(&mut Superblock),
) -> TestResult<Result<Database<SimFile>, DbError>> {
    let disk = SimDisk::new(1);
    let db = create(&disk)?;
    assert_eq!(db.superblock().generation, 2);
    drop(db);
    let mut file = disk.open(DATA_FILE)?;
    let mut bytes = [0_u8; 4096];
    file.read_exact_at(4096, &mut bytes)?;
    let mut superblock = Superblock::decode(&bytes)?;
    edit(&mut superblock);
    file.write_at(4096, &superblock.encode())?;
    file.sync()?;
    drop(file);
    Ok(Database::open_with(&disk, Options::default()))
}

#[test]
fn open_with_refuses_a_superblock_whose_root_lies_outside_the_pages() -> TestResult {
    for root in [1, 3, 13] {
        let err = rewrite_newest_superblock_and_open(|superblock| {
            superblock.root_page_id = root;
        })?
        .unwrap_err();
        assert!(
            matches!(
                err,
                DbError::Store(StoreError::PageOutOfRange {
                    page_id,
                    page_count: 3
                }) if page_id == root
            ),
            "root {root}: {err:?}"
        );
    }
    Ok(())
}

#[test]
fn open_with_refuses_a_superblock_with_too_few_pages() -> TestResult {
    for page_count in [0, 2] {
        let err = rewrite_newest_superblock_and_open(|superblock| {
            superblock.page_count = page_count;
            superblock.root_page_id = 2;
        })?
        .unwrap_err();
        assert!(
            matches!(err, DbError::Store(StoreError::PageCountTooSmall { .. })),
            "page_count {page_count}: {err:?}"
        );
        assert_eq!(
            err.to_string(),
            format!(
                "storage error: the superblock has {page_count} pages, but a database needs at least 3"
            )
        );
    }
    Ok(())
}

#[test]
fn open_with_report_preserves_mark_problem_when_open_fails() {
    let disk = SimDisk::new(1);
    let mut db = create(&disk).unwrap();
    let _tx = db.commit(&put("a", "1")).unwrap();
    db.close().unwrap();

    let mut file = disk.open(DATA_FILE).unwrap();
    let mut buf = [0_u8; 4096];
    let last_page = (file.len().unwrap() / 4096) - 1;
    file.read_exact_at(last_page * 4096, &mut buf).unwrap();
    buf[100] ^= 1;
    file.write_at(last_page * 4096, &buf).unwrap();
    file.sync().unwrap();
    drop(file);

    let mut mark = disk.open(crashdb::mark::MARK_FILE).unwrap();
    mark.write_at(0, &[0_u8; 20]).unwrap();
    mark.sync().unwrap();
    drop(mark);

    let (err, problem) = Database::open_with_report(&disk, Options::default()).unwrap_err();
    assert!(
        matches!(err, DbError::Store(StoreError::DamagedPage { .. })),
        "{err:?}"
    );
    assert_eq!(problem, Some(crashdb::mark::MarkProblem::Damaged));
}

#[test]
fn point_reads_of_data_larger_than_the_cache_find_present_and_missing_keys() {
    let disk = SimDisk::new(1);
    let mut db = Database::create_with(&disk, Settings::default(), SMALL).unwrap();
    let mut model = Model::new();
    for batch in 0..20 {
        let mut tx = Transaction::new("fill");
        for number in 0..20 {
            let key = format!("key/{:05}", (batch * 20 + number) * 2).into_bytes();
            let value = vec![b'v'; 200];
            tx.put(key.clone(), value.clone());
            model.extend([(key, value)]);
        }
        let _tx_id = db.commit(&tx).unwrap();
    }
    db.checkpoint().unwrap();
    drop(db);
    let mut db = Database::open_with(&disk, SMALL).unwrap();
    assert!(
        db.superblock().page_count > 8 * 4,
        "the data fits in the cache"
    );
    for number in 0..802 {
        let key = format!("key/{:05}", (number * 397) % 802).into_bytes();
        assert_eq!(db.get(&key).unwrap(), model.get(&key).cloned());
    }
    for key in [&b""[..], b"a", b"key/", b"key/00000x", b"zzz"] {
        assert_eq!(db.get(key).unwrap(), None);
    }
}

#[test]
fn duplicate_key_check_handles_small_and_large_transactions() {
    let disk = SimDisk::new(1);
    let mut db = create(&disk).unwrap();
    for size in [16_usize, 17_usize] {
        let mut clean = Transaction::new("clean");
        for i in 0..size {
            clean.put(format!("s{size}-k{i:02}"), b"ok");
        }
        let _tx_id = db.commit(&clean).unwrap();

        let mut dup = Transaction::new("dup");
        for i in 0..size.saturating_sub(1) {
            dup.put(format!("d{size}-k{i:02}"), b"ok");
        }
        let repeated = format!("d{size}-k00").into_bytes();
        dup.put(repeated.clone(), b"again");
        assert!(matches!(
            db.commit(&dup),
            Err(DbError::DuplicateKey { key }) if key == repeated
        ));
    }
}

#[test]
fn replay_of_transactions_that_expire_history_matches_committed_state() {
    let disk = SimDisk::new(1);
    let settings = Settings {
        require_goal: true,
        history_len: 2,
    };
    let mut db = Database::create(&disk, settings).unwrap();
    for i in 1..=5_u8 {
        let mut tx = Transaction::new(format!("goal {i}"));
        tx.put(format!("k{i}"), vec![i; 8]);
        let _tx_id = db.commit(&tx).unwrap();
    }
    drop(db);

    let mut reopened = Database::open(&disk).unwrap();
    for i in 1..=5_u8 {
        assert_eq!(
            reopened.get(format!("k{i}").as_bytes()).unwrap(),
            Some(vec![i; 8])
        );
    }
    for i in 1..=3_u8 {
        assert_eq!(
            reopened.history(format!("k{i}").as_bytes()).unwrap(),
            crashdb::history::HistoryAnswer::NotFound
        );
    }
    for i in 4..=5_u8 {
        assert!(matches!(
            reopened.history(format!("k{i}").as_bytes()).unwrap(),
            crashdb::history::HistoryAnswer::Found(entry) if entry.goal == format!("goal {i}")
        ));
    }
}
