use std::collections::BTreeMap;
use std::error::Error;
use std::io::ErrorKind;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crashdb::db::{Condition, Database, DbError, Options, Transaction};
use crashdb::disk::{Disk, DiskFile};
use crashdb::format::Settings;
use crashdb::history::{self, HistoryAnswer, HistoryEntry};
use crashdb::sim::{Fault, SimDisk, SimFile};
use crashdb::wal::WAL_FILE;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const SMALL: Options = Options {
    cache_frames: 8,
    checkpoint_bytes: 600,
    events: None,
};

const NO_CHECKPOINT: Options = Options {
    cache_frames: 16,
    checkpoint_bytes: u64::MAX,
    events: None,
};

const HISTORY_LIMIT: u64 = 3;

fn limited_history() -> Settings {
    Settings {
        history_len: HISTORY_LIMIT,
        ..Settings::default()
    }
}

fn header(db: &mut Database<SimFile>, tx_id: u64) -> TestResult<Option<HistoryEntry>> {
    let key = history::header_key(tx_id);
    let Some(bytes) = db.get(&key)? else {
        return Ok(None);
    };
    Ok(Some(HistoryEntry::decode_value(tx_id, &bytes)?))
}

fn changed_keys(db: &mut Database<SimFile>, tx_id: u64) -> TestResult<Vec<Vec<u8>>> {
    let start = history::entry_key(tx_id, 1);
    let (_range_start, end) = history::tx_key_range(tx_id);
    let mut keys = Vec::new();
    for entry in db.scan(start.as_slice()..end.as_slice())? {
        let (_key, value) = entry?;
        keys.push(value);
    }
    Ok(keys)
}

fn stored_history(db: &mut Database<SimFile>) -> TestResult<Vec<(Vec<u8>, Vec<u8>)>> {
    let start = history::HISTORY_PREFIX;
    let mut entries = Vec::new();
    for entry in db.scan(start..)? {
        let (key, value) = entry?;
        if key.starts_with(start) {
            entries.push((key, value));
        }
    }
    Ok(entries)
}

fn found(answer: HistoryAnswer) -> TestResult<HistoryEntry> {
    match answer {
        HistoryAnswer::Found(entry) => Ok(entry),
        HistoryAnswer::NotFound => Err("history entry not found".into()),
    }
}

#[test]
fn a_transaction_with_a_goal_stores_its_time_goal_and_every_changed_key() -> TestResult {
    let disk = SimDisk::new(1);
    let mut db = Database::create(&disk, Settings::default())?;
    let mut tx = Transaction::new("holiday discount");
    tx.put("price/42", "59");
    tx.put("promo/42", "holiday");
    assert_eq!(db.commit(&tx)?, 1);

    let entry = found(db.history(b"price/42")?)?;
    assert_eq!(entry.tx_id, 1);
    assert_eq!(entry.goal, "holiday discount");
    assert!(entry.commit_time > 1_700_000_000);
    assert_eq!(header(&mut db, 1)?, Some(entry.clone()));
    assert_eq!(
        changed_keys(&mut db, 1)?,
        vec![b"price/42".to_vec(), b"promo/42".to_vec()]
    );
    assert_eq!(
        db.get(&history::entry_key(1, 1))?,
        Some(b"price/42".to_vec())
    );
    assert_eq!(
        db.get(&history::entry_key(1, 2))?,
        Some(b"promo/42".to_vec())
    );

    let mut tx = Transaction::new("remove promo");
    tx.delete("promo/42");
    assert_eq!(db.commit(&tx)?, 2);
    let entry = found(db.history(b"promo/42")?)?;
    assert_eq!(entry.tx_id, 2);
    assert_eq!(entry.goal, "remove promo");
    assert_eq!(changed_keys(&mut db, 2)?, vec![b"promo/42".to_vec()]);
    assert_eq!(found(db.history(b"price/42")?)?.tx_id, 1);
    assert_eq!(db.get(b"promo/42")?, None);
    assert!(db.get(&history::header_key(1))?.is_some());
    assert_eq!(found(db.history(b"price/42")?)?.goal, "holiday discount");
    db.check()?;
    Ok(())
}

#[test]
fn transactions_without_a_goal_have_no_history_and_a_missing_entry_has_an_explicit_answer()
-> TestResult {
    assert_eq!(
        HistoryAnswer::NotFound.to_string(),
        "No entry: the key was never changed, the change is older than the stored history, or it had no goal."
    );
    let disk = SimDisk::new(1);
    let settings = Settings {
        require_goal: false,
        ..Settings::default()
    };
    let mut db = Database::create(&disk, settings)?;
    let mut tx = Transaction::new("");
    tx.put("plain", "1");
    assert_eq!(db.commit(&tx)?, 1);
    assert_eq!(db.history(b"plain")?, HistoryAnswer::NotFound);
    assert!(header(&mut db, 1)?.is_none());
    assert_eq!(changed_keys(&mut db, 1)?, vec![b"plain".to_vec()]);

    let mut tx = Transaction::new("declared goal");
    tx.put("other", "2");
    assert_eq!(db.commit(&tx)?, 2);
    assert_eq!(db.history(b"plain")?, HistoryAnswer::NotFound);
    let entry = found(db.history(b"other")?)?;
    assert_eq!(entry.tx_id, 2);
    assert_eq!(entry.goal, "declared goal");
    assert!(header(&mut db, 1)?.is_none());
    assert_eq!(stored_history(&mut db)?.len(), 3);
    Ok(())
}

#[test]
fn reserved_history_keys_are_refused_without_writing_and_other_keys_are_allowed() -> TestResult {
    let disk = SimDisk::new(1);
    let mut db = Database::create(&disk, Settings::default())?;

    let mut cases = Vec::new();
    let mut tx = Transaction::new("forge header");
    tx.put("_history/00000000000000000001/0000", "fake");
    cases.push((tx, b"_history/00000000000000000001/0000".to_vec()));
    let mut tx = Transaction::new("forge entry");
    tx.put("_history/00000000000000000001/0001", "price/42");
    cases.push((tx, b"_history/00000000000000000001/0001".to_vec()));
    let mut tx = Transaction::new("delete history");
    tx.delete("_history/00000000000000000001/0000");
    cases.push((tx, b"_history/00000000000000000001/0000".to_vec()));
    let mut tx = Transaction::new("prefix itself");
    tx.delete("_history/");
    cases.push((tx, b"_history/".to_vec()));
    let mut tx = Transaction::new("conditional");
    tx.put_if("_history/x", "v", Condition::Absent);
    cases.push((tx, b"_history/x".to_vec()));

    for (tx, key) in cases {
        let err = db.commit(&tx).unwrap_err();
        assert!(
            matches!(&err, DbError::ReservedKey { key: actual } if *actual == key),
            "{err}"
        );
        assert!(err.to_string().contains("_history/"), "{err}");
        assert!(err.to_string().ends_with("Nothing was written."), "{err}");
        assert_eq!(db.get(&key)?, None);
    }
    assert_eq!(stored_history(&mut db)?, Vec::new());
    assert!(disk.open(WAL_FILE)?.is_empty()?);

    let mut tx = Transaction::new("allowed lookalikes");
    tx.put("_history", "not reserved");
    tx.put("_historyx", "also allowed");
    assert_eq!(db.commit(&tx)?, 1);
    assert_eq!(db.get(b"_history")?, Some(b"not reserved".to_vec()));
    assert_eq!(db.get(b"_historyx")?, Some(b"also allowed".to_vec()));
    Ok(())
}

#[test]
fn history_limit_drops_the_oldest_transactions_and_their_keys() -> TestResult {
    let disk = SimDisk::new(1);
    let mut db = Database::create(&disk, limited_history())?;
    for round in 1..=5_u32 {
        let mut tx = Transaction::new(format!("goal {round}"));
        tx.put(format!("key/{round}"), format!("value {round}"));
        tx.put("shared", format!("shared {round}"));
        assert_eq!(db.commit(&tx)?, u64::from(round));
    }

    for tx_id in 1..=2 {
        assert!(header(&mut db, tx_id)?.is_none());
        assert_eq!(changed_keys(&mut db, tx_id)?, Vec::<Vec<u8>>::new());
    }

    assert_eq!(db.history(b"key/1")?, HistoryAnswer::NotFound);
    assert_eq!(db.history(b"key/2")?, HistoryAnswer::NotFound);
    assert_eq!(found(db.history(b"key/3")?)?.tx_id, 3);
    assert_eq!(found(db.history(b"key/4")?)?.tx_id, 4);
    assert_eq!(found(db.history(b"key/5")?)?.tx_id, 5);
    let shared = found(db.history(b"shared")?)?;
    assert_eq!(shared.tx_id, 5);
    assert_eq!(shared.goal, "goal 5");
    for tx_id in 3..=5 {
        let entry = header(&mut db, tx_id)?.ok_or("missing header")?;
        assert_eq!(entry.tx_id, tx_id);
        assert_eq!(entry.goal, format!("goal {tx_id}"));
        assert_eq!(changed_keys(&mut db, tx_id)?.len(), 2);
    }
    assert_eq!(stored_history(&mut db)?.len(), 3 * 3);
    Ok(())
}

#[test]
fn zero_history_limit_disables_history_while_commit_still_works() -> TestResult {
    let disk = SimDisk::new(1);
    let settings = Settings {
        history_len: 0,
        ..Settings::default()
    };
    let mut db = Database::create(&disk, settings)?;
    let mut tx = Transaction::new("goal");
    tx.put("k", "v");
    assert_eq!(db.commit(&tx)?, 1);
    assert_eq!(db.get(b"k")?, Some(b"v".to_vec()));
    assert_eq!(db.history(b"k")?, HistoryAnswer::NotFound);
    assert_eq!(stored_history(&mut db)?, Vec::new());
    Ok(())
}

#[test]
fn unlimited_history_keeps_the_first_transaction_after_many_commits() -> TestResult {
    let disk = SimDisk::new(1);
    let settings = Settings {
        history_len: u64::MAX,
        ..Settings::default()
    };
    let mut db = Database::create(&disk, settings)?;
    for tx_id in 1..=6_u32 {
        let mut tx = Transaction::new(format!("goal {tx_id}"));
        tx.put(format!("key/{tx_id}"), "value");
        let _tx = db.commit(&tx)?;
    }
    let first = found(db.history(b"key/1")?)?;
    assert_eq!(first.tx_id, 1);
    assert_eq!(first.goal, "goal 1");
    for tx_id in 1..=6 {
        assert!(header(&mut db, tx_id)?.is_some());
        assert_eq!(changed_keys(&mut db, tx_id)?.len(), 1);
    }
    Ok(())
}

#[test]
fn a_transaction_with_1000_changes_has_every_key_in_history_and_survives_reopen() -> TestResult {
    let disk = SimDisk::new(1);
    let mut db = Database::create_with(&disk, Settings::default(), NO_CHECKPOINT)?;
    let mut tx = Transaction::new("bulk update");
    let mut expected = Vec::new();
    for index in 0..1000_u32 {
        let key = format!("key/{index:04}").into_bytes();
        tx.put(key.clone(), "v");
        expected.push(key);
    }
    assert_eq!(db.commit(&tx)?, 1);
    assert_eq!(changed_keys(&mut db, 1)?, expected);
    assert_eq!(found(db.history(&expected[0])?)?.goal, "bulk update");
    assert_eq!(found(db.history(&expected[999])?)?.tx_id, 1);
    assert_eq!(stored_history(&mut db)?.len(), 1001);
    db.check()?;
    drop(db);

    let mut db = Database::open_with(&disk, NO_CHECKPOINT)?;
    assert_eq!(changed_keys(&mut db, 1)?, expected);
    let entry = found(db.history(&expected[500])?)?;
    assert_eq!(entry.tx_id, 1);
    assert_eq!(entry.goal, "bulk update");
    assert_eq!(db.get(&expected[0])?, Some(b"v".to_vec()));
    Ok(())
}

fn raw_header(time: u64, goal: &[u8]) -> TestResult<Vec<u8>> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&history::HISTORY_FORMAT_VERSION.to_le_bytes());
    bytes.extend_from_slice(&time.to_le_bytes());
    bytes.extend_from_slice(&u16::try_from(goal.len())?.to_le_bytes());
    bytes.extend_from_slice(goal);
    Ok(bytes)
}

#[test]
fn history_format_round_trips_at_the_limits() -> TestResult {
    let entry = HistoryEntry {
        tx_id: 7,
        commit_time: 123,
        goal: "goal".to_owned(),
    };
    let bytes = entry.encode_value()?;
    assert_eq!(HistoryEntry::decode_value(7, &bytes)?, entry);
    assert_eq!(
        HistoryAnswer::Found(entry.clone()).to_string(),
        "changed in transaction 7 at unix time 123; goal declared by agent: \"goal\""
    );

    let empty = HistoryEntry {
        tx_id: 9,
        commit_time: 0,
        goal: String::new(),
    };
    let empty_bytes = empty.encode_value()?;
    assert_eq!(empty_bytes.len(), 14);
    assert_eq!(HistoryEntry::decode_value(9, &empty_bytes)?, empty);

    let boundary = HistoryEntry {
        tx_id: 7,
        commit_time: 1,
        goal: "é".repeat(500),
    };
    let boundary_bytes = boundary.encode_value()?;
    assert_eq!(boundary_bytes.len(), 1014);
    assert_eq!(HistoryEntry::decode_value(7, &boundary_bytes)?, boundary);

    let too_many_chars = HistoryEntry {
        tx_id: 7,
        commit_time: 1,
        goal: "a".repeat(501),
    };
    assert!(matches!(
        too_many_chars.encode_value().unwrap_err(),
        history::HistoryError::GoalTooManyChars { chars: 501 }
    ));
    let too_many_bytes = HistoryEntry {
        tx_id: 7,
        commit_time: 1,
        goal: "🦀".repeat(251),
    };
    assert!(matches!(
        too_many_bytes.encode_value().unwrap_err(),
        history::HistoryError::GoalTooLong { bytes: 1004 }
    ));
    Ok(())
}

#[test]
fn a_goal_less_overwrite_or_delete_hides_an_older_goal() -> TestResult {
    let disk = SimDisk::new(1);
    let settings = Settings {
        require_goal: false,
        ..Settings::default()
    };
    let mut db = Database::create(&disk, settings)?;
    let mut tx = Transaction::new("holiday discount");
    tx.put("price/42", "59");
    tx.put("other", "kept");
    assert_eq!(db.commit(&tx)?, 1);

    let mut tx = Transaction::new("");
    tx.put("price/42", "70");
    assert_eq!(db.commit(&tx)?, 2);
    assert_eq!(db.history(b"price/42")?, HistoryAnswer::NotFound);
    assert_eq!(found(db.history(b"other")?)?.tx_id, 1);
    assert!(header(&mut db, 2)?.is_none());
    assert_eq!(changed_keys(&mut db, 2)?, vec![b"price/42".to_vec()]);
    drop(db);

    let mut db = Database::open(&disk)?;
    assert_eq!(db.history(b"price/42")?, HistoryAnswer::NotFound);
    assert_eq!(found(db.history(b"other")?)?.tx_id, 1);
    assert_eq!(db.get(b"price/42")?, Some(b"70".to_vec()));

    let mut tx = Transaction::new("second sale");
    tx.put("price/42", "50");
    assert_eq!(db.commit(&tx)?, 3);
    let entry = found(db.history(b"price/42")?)?;
    assert_eq!(entry.tx_id, 3);
    assert_eq!(entry.goal, "second sale");

    let mut tx = Transaction::new("");
    tx.delete("price/42");
    assert_eq!(db.commit(&tx)?, 4);
    assert_eq!(db.history(b"price/42")?, HistoryAnswer::NotFound);
    assert_eq!(changed_keys(&mut db, 4)?, vec![b"price/42".to_vec()]);
    drop(db);

    let mut db = Database::open(&disk)?;
    assert_eq!(db.history(b"price/42")?, HistoryAnswer::NotFound);
    assert_eq!(found(db.history(b"other")?)?.tx_id, 1);
    assert_eq!(db.get(b"price/42")?, None);
    Ok(())
}

#[test]
fn history_format_reports_malformed_entries_and_messages() -> TestResult {
    let entry = HistoryEntry {
        tx_id: 7,
        commit_time: 123,
        goal: "goal".to_owned(),
    };
    let bytes = entry.encode_value()?;
    assert!(matches!(
        HistoryEntry::decode_value(7, &bytes[..13]).unwrap_err(),
        history::HistoryError::InvalidLength {
            expected: 14,
            actual: 13
        }
    ));
    let mut bad_version = bytes.clone();
    bad_version[0] = 2;
    assert!(matches!(
        HistoryEntry::decode_value(7, &bad_version).unwrap_err(),
        history::HistoryError::UnsupportedVersion {
            found: 2,
            supported: 1
        }
    ));
    let mut short = bytes.clone();
    let _last = short.pop();
    assert!(matches!(
        HistoryEntry::decode_value(7, &short).unwrap_err(),
        history::HistoryError::InvalidLength {
            expected: 18,
            actual: 17
        }
    ));
    let mut bad_utf8 = bytes.clone();
    let last = bad_utf8.len() - 1;
    bad_utf8[last] = 0xff;
    assert!(matches!(
        HistoryEntry::decode_value(7, &bad_utf8).unwrap_err(),
        history::HistoryError::InvalidUtf8
    ));

    let too_long_goal = raw_header(1, "a".repeat(1001).as_bytes())?;
    assert!(matches!(
        HistoryEntry::decode_value(7, &too_long_goal).unwrap_err(),
        history::HistoryError::GoalTooLong { bytes: 1001 }
    ));
    let too_many_decoded = raw_header(1, "a".repeat(501).as_bytes())?;
    assert!(matches!(
        HistoryEntry::decode_value(7, &too_many_decoded).unwrap_err(),
        history::HistoryError::GoalTooManyChars { chars: 501 }
    ));

    let messages = [
        (
            history::HistoryError::InvalidLength {
                expected: 14,
                actual: 13,
            },
            "history entry has 13 B, expected 14 B",
        ),
        (
            history::HistoryError::UnsupportedVersion {
                found: 2,
                supported: 1,
            },
            "unsupported history entry format version 2 (supported: 1)",
        ),
        (
            history::HistoryError::InvalidUtf8,
            "history goal is not valid UTF-8",
        ),
        (
            history::HistoryError::GoalTooLong { bytes: 1001 },
            "history goal has 1001 B, the limit is 1000 B",
        ),
        (
            history::HistoryError::GoalTooManyChars { chars: 501 },
            "history goal has 501 chars, the limit is 500",
        ),
    ];
    for (error, expected) in messages {
        assert_eq!(error.to_string(), expected);
    }
    Ok(())
}

fn restarted(disk: &SimDisk) -> std::io::Result<SimDisk> {
    if !disk.is_crashed()? {
        disk.crash()?;
    }
    disk.restart()
}

#[derive(Debug, Clone)]
struct ExpectedTx {
    goal: String,
    keys: Vec<Vec<u8>>,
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
struct Model {
    committed: Vec<ExpectedTx>,
    in_flight: Option<ExpectedTx>,
}

fn record_commit_outcome(
    model: &mut Model,
    next: ExpectedTx,
    outcome: &Result<u64, DbError>,
    wal_written: bool,
) {
    match outcome {
        Ok(_) => {
            model.committed.push(next);
            model.in_flight = None;
        }
        Err(DbError::CommitUnknown(_)) if wal_written => {
            model.in_flight = Some(next);
        }
        Err(_) => {
            model.in_flight = None;
        }
    }
}

fn scenario(disk: &SimDisk, model: &mut Model) -> Result<(), DbError> {
    let tracked = TrackingDisk::new(disk.clone());
    let mut db = Database::create_with(&tracked, limited_history(), SMALL)?;
    for round in 0..6_u32 {
        let goal = format!("round {round}");
        let mut tx = Transaction::new(goal.clone());
        let mut keys = Vec::new();
        for offset in 0..2_u32 {
            let index = round.wrapping_add(offset) % 5;
            let key = format!("key/{index}").into_bytes();
            if round % 3 == 2 && offset == 1 {
                tx.delete(key.clone());
            } else {
                tx.put(key.clone(), format!("value {round}/{offset}"));
            }
            keys.push(key);
        }
        tracked.reset_wal_written();
        let outcome = db.commit(&tx);
        record_commit_outcome(
            model,
            ExpectedTx { goal, keys },
            &outcome,
            tracked.wal_written(),
        );
        let _tx = outcome?;
    }
    Ok(())
}

#[derive(Debug)]
struct ActualTx {
    tx_id: u64,
    header: HistoryEntry,
    keys: Vec<Vec<u8>>,
}

fn snapshot(db: &mut Database<SimFile>) -> TestResult<Vec<ActualTx>> {
    let mut grouped: BTreeMap<u64, BTreeMap<u32, Vec<u8>>> = BTreeMap::new();
    let start = history::HISTORY_PREFIX;
    for entry in db.scan(start..)? {
        let (key, value) = entry?;
        let Some(rest) = key.strip_prefix(start) else {
            continue;
        };
        let slash = rest
            .iter()
            .position(|byte| *byte == b'/')
            .ok_or("history key without slash")?;
        let tx_part = rest.get(..slash).ok_or("missing tx part")?;
        let entry_part = rest.get(slash.saturating_add(1)..).ok_or("missing entry")?;
        if tx_part.len() != 20 || entry_part.len() != 4 {
            return Err(
                format!("unexpected history key {:?}", String::from_utf8_lossy(&key)).into(),
            );
        }
        let tx_id = std::str::from_utf8(tx_part)?.parse::<u64>()?;
        let index = std::str::from_utf8(entry_part)?.parse::<u32>()?;
        let old = grouped.entry(tx_id).or_default().insert(index, value);
        if old.is_some() {
            return Err("duplicate history entry".into());
        }
    }
    let mut out = Vec::new();
    let mut previous_time = 0_u64;
    for (tx_id, entries) in grouped {
        let header_bytes = entries.get(&0).ok_or("missing history header")?;
        let header = HistoryEntry::decode_value(tx_id, header_bytes)?;
        if header.commit_time < previous_time {
            return Err("history time went backwards".into());
        }
        previous_time = header.commit_time;
        let mut keys = Vec::new();
        let mut index = 1_u32;
        while let Some(value) = entries.get(&index) {
            keys.push(value.clone());
            index = index.checked_add(1).ok_or("index overflow")?;
        }
        if entries.len() != keys.len().saturating_add(1) {
            return Err("history entries are not contiguous".into());
        }
        out.push(ActualTx {
            tx_id,
            header,
            keys,
        });
    }
    Ok(out)
}

fn window(candidate: &[ExpectedTx], limit: u64) -> &[ExpectedTx] {
    let keep = usize::try_from(limit).unwrap_or(usize::MAX);
    let start = candidate.len().saturating_sub(keep);
    candidate.get(start..).unwrap_or(&[])
}

fn matches(actual: &[ActualTx], candidate: &[ExpectedTx]) -> bool {
    let expected = window(candidate, HISTORY_LIMIT);
    if actual.len() != expected.len() {
        return false;
    }
    let start_id = u64::try_from(candidate.len().saturating_sub(expected.len()))
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    actual
        .iter()
        .zip(expected)
        .enumerate()
        .all(|(offset, (seen, expected))| {
            let tx_id = u64::try_from(offset)
                .unwrap_or(u64::MAX)
                .saturating_add(start_id);
            seen.tx_id == tx_id
                && seen.header.tx_id == tx_id
                && seen.header.commit_time > 0
                && seen.header.goal == expected.goal
                && seen.keys == expected.keys
        })
}

fn check_queries(
    db: &mut Database<SimFile>,
    actual: &[ActualTx],
    candidate: &[ExpectedTx],
) -> TestResult {
    let expected = window(candidate, HISTORY_LIMIT);
    let mut latest: BTreeMap<Vec<u8>, usize> = BTreeMap::new();
    for (index, tx) in expected.iter().enumerate() {
        for key in &tx.keys {
            let _old = latest.insert(key.clone(), index);
        }
    }
    let mut all_keys: Vec<Vec<u8>> = candidate.iter().flat_map(|tx| tx.keys.clone()).collect();
    all_keys.sort();
    all_keys.dedup();
    all_keys.push(b"never/changed".to_vec());

    for key in all_keys {
        let answer = db.history(&key)?;
        if let Some(index) = latest.get(&key) {
            let tx = expected.get(*index).ok_or("missing expected transaction")?;
            let seen = actual.get(*index).ok_or("missing actual transaction")?;
            match answer {
                HistoryAnswer::Found(entry) => {
                    assert_eq!(
                        entry.tx_id,
                        seen.tx_id,
                        "{:?}",
                        String::from_utf8_lossy(&key)
                    );
                    assert_eq!(entry.commit_time, seen.header.commit_time);
                    assert_eq!(entry.goal, tx.goal);
                }
                HistoryAnswer::NotFound => {
                    return Err(
                        format!("missing history for {:?}", String::from_utf8_lossy(&key)).into(),
                    );
                }
            }
        } else {
            assert_eq!(answer, HistoryAnswer::NotFound);
        }
    }
    Ok(())
}

fn verify(disk: &SimDisk, model: &Model, context: &str) -> TestResult {
    let mut db =
        Database::open_with(disk, SMALL).map_err(|err| format!("{context}: open failed: {err}"))?;
    let actual = snapshot(&mut db)?;
    let with_flight = || {
        let mut candidate = model.committed.clone();
        if let Some(tx) = &model.in_flight {
            candidate.push(tx.clone());
        }
        candidate
    };
    let candidate = if matches(&actual, &model.committed) {
        model.committed.clone()
    } else if model.in_flight.is_some() {
        let extended = with_flight();
        if matches(&actual, &extended) {
            extended
        } else {
            return Err(format!(
                "{context}: history {actual:?} matches neither {} nor {}",
                model.committed.len(),
                extended.len()
            )
            .into());
        }
    } else {
        return Err(format!(
            "{context}: history {actual:?} does not match confirmed {} (in_flight disallowed)",
            model.committed.len()
        )
        .into());
    };
    check_queries(&mut db, &actual, &candidate).map_err(|err| format!("{context}: {err}").into())
}

#[test]
fn history_commit_outcome_and_verify_reject_disallowed_in_flight() -> TestResult {
    let mut model = Model::default();
    let next = ExpectedTx {
        goal: "g".to_owned(),
        keys: vec![b"k".to_vec()],
    };
    record_commit_outcome(&mut model, next.clone(), &Err(DbError::ReadOnly), true);
    assert!(model.in_flight.is_none());
    record_commit_outcome(
        &mut model,
        next.clone(),
        &Err(DbError::CommitUnknown(std::io::Error::other("before wal"))),
        false,
    );
    assert!(model.in_flight.is_none());
    record_commit_outcome(
        &mut model,
        next.clone(),
        &Err(DbError::CommitUnknown(std::io::Error::other("after wal"))),
        true,
    );
    assert!(model.in_flight.is_some());

    let disk = SimDisk::new(1);
    let mut db = Database::create_with(&disk, limited_history(), SMALL)?;
    let mut tx = Transaction::new("extra");
    tx.put("k", "v");
    let _tx = db.commit(&tx)?;
    drop(db);
    let strict = Model::default();
    assert!(verify(&disk, &strict, "disallowed in_flight").is_err());
    Ok(())
}

fn operations_of_scenario() -> TestResult<u64> {
    let disk = SimDisk::new(0);
    let mut model = Model::default();
    scenario(&disk, &mut model)?;
    Ok(disk.operations()?)
}

fn creation_operations() -> TestResult<u64> {
    let disk = SimDisk::new(0);
    let db = Database::create_with(&disk, limited_history(), SMALL)?;
    drop(db);
    Ok(disk.operations()?)
}

#[test]
fn a_crash_at_every_disk_operation_recovers_the_same_history() -> TestResult {
    for fault in [Fault::Crash, Fault::Error(ErrorKind::Other)] {
        let start = creation_operations()?.saturating_add(1);
        let total = operations_of_scenario()?;
        assert!(total > start);
        for operation in start..=total {
            let disk = SimDisk::new(0);
            disk.inject(operation, fault)?;
            let mut model = Model::default();
            let _outcome = scenario(&disk, &mut model);
            let disk = restarted(&disk)?;
            verify(&disk, &model, &format!("{fault:?} at {operation}"))?;
        }
    }
    Ok(())
}

fn prepare(seed: u64) -> TestResult<(SimDisk, Model)> {
    let disk = SimDisk::new(seed);
    let mut model = Model::default();
    scenario(&disk, &mut model)?;
    assert!(model.in_flight.is_none());
    Ok((disk, model))
}

#[test]
fn a_crash_during_recovery_keeps_history_identical() -> TestResult {
    let (disk, model) = prepare(0)?;
    let before_open = disk.operations()?;
    {
        let mut db = Database::open_with(&disk, SMALL)?;
        let actual = snapshot(&mut db)?;
        assert!(matches(&actual, &model.committed));
    }
    let baseline = disk.operations()?;
    let recovery_ops = baseline.saturating_sub(before_open);
    assert!(recovery_ops > 0);

    for step in 1..=recovery_ops {
        let (disk, model) = prepare(0)?;
        let next = disk.operations()?.saturating_add(step);
        disk.inject(next, Fault::Crash)?;
        let _err = Database::open_with(&disk, SMALL).unwrap_err();
        let disk = restarted(&disk)?;
        verify(&disk, &model, &format!("recovery step {step}"))?;
    }
    Ok(())
}

#[test]
fn history_errors_keep_their_cause_and_messages() -> TestResult {
    let disk = SimDisk::new(1);
    let mut db = Database::create(&disk, Settings::default())?;
    assert_eq!(db.history(b"missing")?, HistoryAnswer::NotFound);
    let error = HistoryEntry::decode_value(1, &[0; 2]).unwrap_err();
    let db_error = DbError::History(error);
    assert!(db_error.source().is_some());
    assert_eq!(
        db_error.to_string(),
        "history entry error: history entry has 2 B, expected 14 B"
    );
    let too_long = history::HistoryError::GoalTooLong { bytes: 1001 };
    assert_eq!(
        DbError::from(too_long).to_string(),
        "history entry error: history goal has 1001 B, the limit is 1000 B"
    );
    db.check()?;
    Ok(())
}

#[test]
fn lowering_history_len_purges_old_entries_from_scan_and_queries() -> TestResult {
    let disk = SimDisk::new(1);
    let mut db = Database::create(&disk, Settings::default())?;
    for round in 1..=6_u32 {
        let mut tx = Transaction::new(format!("goal {round}"));
        tx.put(format!("k{round}"), format!("v{round}"));
        assert_eq!(db.commit(&tx)?, u64::from(round));
    }

    db.set_settings(Settings {
        history_len: 2,
        ..Settings::default()
    })?;

    for tx_id in 1..=4 {
        assert!(header(&mut db, tx_id)?.is_none(), "tx {tx_id} header left");
        assert!(
            changed_keys(&mut db, tx_id)?.is_empty(),
            "tx {tx_id} keys left"
        );
        assert_eq!(
            db.history(format!("k{tx_id}").as_bytes())?,
            HistoryAnswer::NotFound
        );
    }
    for tx_id in 5..=6 {
        assert!(header(&mut db, tx_id)?.is_some(), "tx {tx_id} missing");
        assert_eq!(
            found(db.history(format!("k{tx_id}").as_bytes())?)?.tx_id,
            tx_id
        );
    }
    assert_eq!(stored_history(&mut db)?.len(), 2 * 2);
    db.check()?;
    Ok(())
}

#[test]
fn zeroing_history_len_hides_and_purges_existing_entries() -> TestResult {
    let disk = SimDisk::new(1);
    let mut db = Database::create(&disk, Settings::default())?;
    for round in 1..=3_u32 {
        let mut tx = Transaction::new(format!("goal {round}"));
        tx.put(format!("k{round}"), format!("v{round}"));
        assert_eq!(db.commit(&tx)?, u64::from(round));
    }

    db.set_settings(Settings {
        history_len: 0,
        ..Settings::default()
    })?;

    assert_eq!(stored_history(&mut db)?.len(), 0);
    for round in 1..=3_u32 {
        assert_eq!(
            db.history(format!("k{round}").as_bytes())?,
            HistoryAnswer::NotFound
        );
    }
    db.check()?;
    Ok(())
}

#[test]
fn failed_settings_checkpoint_leaves_settings_and_history_unchanged() -> TestResult {
    let original = Settings {
        history_len: 10,
        require_goal: true,
    };
    let next = Settings {
        history_len: 0,
        require_goal: false,
    };
    let mut saw_pre_commit_error = false;
    let mut saw_post_commit_error = false;

    for step in 1..=12_u64 {
        let disk = SimDisk::new(1);
        let mut db = Database::create(&disk, original)?;
        let mut tx = Transaction::new("keep me");
        tx.put("k", "v");
        assert_eq!(db.commit(&tx)?, 1);

        let start = disk.operations()?;
        disk.inject(start + step, Fault::Error(ErrorKind::PermissionDenied))?;
        if db.set_settings(next).is_ok() {
            break;
        }
        let settings = db.superblock().settings;
        let scan_len = stored_history(&mut db)?.len();
        if settings == original {
            saw_pre_commit_error = true;
            assert_eq!(found(db.history(b"k")?)?.tx_id, 1, "step {step}");
            assert_eq!(scan_len, 2, "step {step}");
        } else {
            saw_post_commit_error = true;
            assert_eq!(settings, next, "step {step}");
            assert_eq!(db.history(b"k")?, HistoryAnswer::NotFound, "step {step}");
            assert_eq!(scan_len, 0, "step {step}: restored purged history");
        }
        drop(db);
        let mut reopened = Database::open(&disk)?;
        let reopened_settings = reopened.superblock().settings;
        let reopened_scan = stored_history(&mut reopened)?.len();
        if reopened_settings == original {
            assert_eq!(reopened_scan, 2, "step {step}");
            assert_eq!(found(reopened.history(b"k")?)?.tx_id, 1, "step {step}");
        } else {
            assert_eq!(reopened_settings, next, "step {step}");
            assert_eq!(reopened_scan, 0, "step {step}");
            assert_eq!(
                reopened.history(b"k")?,
                HistoryAnswer::NotFound,
                "step {step}"
            );
        }
        if settings == next {
            assert_eq!(reopened_settings, next, "step {step}");
        }
    }
    assert!(saw_pre_commit_error);
    assert!(saw_post_commit_error);
    Ok(())
}

#[test]
fn recognizes_only_exact_history_header_keys() {
    assert!(history::is_header_key(&history::header_key(0)));
    assert!(history::is_header_key(&history::header_key(1)));
    assert!(history::is_header_key(&history::header_key(u64::MAX)));
    assert!(!history::is_header_key(&history::entry_key(1, 1)));
    assert!(!history::is_header_key(b"_history/1/0000"));
    assert!(!history::is_header_key(
        b"_history/0000000000000000001a/0000"
    ));
    assert!(!history::is_header_key(
        b"_history/000000000000000000001/0000"
    ));
    assert!(!history::is_header_key(b"other/00000000000000000001/0000"));
    assert!(!history::is_header_key(
        b"_history/00000000000000000001/0001"
    ));
    assert!(!history::is_header_key(
        b"_history/00000000000000000001/0000x"
    ));
}

#[test]
fn multi_page_history_purge_handles_boundaries_pending_entries_and_reuses_pages() -> TestResult {
    let options = Options {
        cache_frames: 4,
        ..Options::default()
    };
    let disk = SimDisk::new(42);
    let mut db = Database::create_with(&disk, Settings::default(), options.clone())?;
    let big_goal = "é".repeat(450);

    let mut setup = Transaction::new("setup");
    setup.put("A_before", "keep-before");
    setup.put("_history.", "keep-dot");
    setup.put("_history0", "keep-zero");
    setup.put("z_after", "keep-after");
    assert_eq!(db.commit(&setup)?, 1);

    let total_txs = 120_u64;
    let checkpoint_at = 100_u64;
    for round in 2..=total_txs {
        let mut tx = Transaction::new(format!("{big_goal}-{round:04}"));
        tx.put(format!("k{round:03}"), format!("v{round:03}"));
        tx.put(format!("m{round:03}"), format!("w{round:03}"));
        assert_eq!(db.commit(&tx)?, round);
        if round == checkpoint_at {
            db.checkpoint()?;
        }
    }
    let pages_before_purge = db.superblock().page_count;
    assert!(
        pages_before_purge > 25,
        "expected multi-page history, got {pages_before_purge} pages"
    );

    let kept_window = 15_u64;
    let first_kept = total_txs - kept_window + 1;
    db.set_settings(Settings {
        history_len: kept_window,
        ..Settings::default()
    })?;

    assert_eq!(db.get(b"A_before")?, Some(b"keep-before".to_vec()));
    assert_eq!(db.get(b"_history.")?, Some(b"keep-dot".to_vec()));
    assert_eq!(db.get(b"_history0")?, Some(b"keep-zero".to_vec()));
    assert_eq!(db.get(b"z_after")?, Some(b"keep-after".to_vec()));

    for tx_id in 1..first_kept {
        assert!(header(&mut db, tx_id)?.is_none(), "tx {tx_id} header left");
        assert!(
            changed_keys(&mut db, tx_id)?.is_empty(),
            "tx {tx_id} keys left"
        );
    }
    for tx_id in first_kept..=total_txs {
        assert!(header(&mut db, tx_id)?.is_some(), "tx {tx_id} missing");
        assert_eq!(changed_keys(&mut db, tx_id)?.len(), 2);
    }
    assert_eq!(
        stored_history(&mut db)?.len(),
        usize::try_from(kept_window)? * 3
    );
    db.check()?;

    let pages_after_purge = db.superblock().page_count;
    drop(db);
    let mut reopened = Database::open_with(&disk, options)?;
    assert_eq!(
        stored_history(&mut reopened)?.len(),
        usize::try_from(kept_window)? * 3
    );
    assert_eq!(reopened.get(b"A_before")?, Some(b"keep-before".to_vec()));
    assert_eq!(reopened.get(b"_history.")?, Some(b"keep-dot".to_vec()));
    assert_eq!(reopened.get(b"_history0")?, Some(b"keep-zero".to_vec()));
    assert_eq!(reopened.get(b"z_after")?, Some(b"keep-after".to_vec()));
    reopened.check()?;

    for round in (total_txs + 1)..=(total_txs + 25) {
        let mut tx = Transaction::new(format!("{big_goal}-{round:04}"));
        tx.put(format!("n{round:03}"), format!("v{round:03}"));
        assert_eq!(reopened.commit(&tx)?, round);
    }
    reopened.checkpoint()?;
    assert_eq!(
        reopened.superblock().page_count,
        pages_after_purge,
        "freed history pages were not reused: after purge {pages_after_purge}, after new writes {}",
        reopened.superblock().page_count
    );

    reopened.set_settings(Settings {
        history_len: 0,
        ..Settings::default()
    })?;
    assert_eq!(stored_history(&mut reopened)?.len(), 0);
    assert_eq!(reopened.get(b"_history.")?, Some(b"keep-dot".to_vec()));
    assert_eq!(reopened.get(b"_history0")?, Some(b"keep-zero".to_vec()));
    reopened.check()?;
    Ok(())
}

#[test]
fn failed_multi_page_history_purge_preserves_atomicity_and_rollback() -> TestResult {
    let original = Settings {
        history_len: 100,
        require_goal: true,
    };
    let next = Settings {
        history_len: 5,
        require_goal: false,
    };
    let big_goal = "é".repeat(450);
    let total_txs = 40_u64;
    let mut saw_pre_commit_error = false;
    let mut saw_post_commit_error = false;
    let options = Options {
        cache_frames: 4,
        ..Options::default()
    };

    for step in 1..=80_u64 {
        let disk = SimDisk::new(7);
        let mut db = Database::create_with(&disk, original, options.clone())?;
        for round in 1..=total_txs {
            let mut tx = Transaction::new(format!("{big_goal}-{round:04}"));
            tx.put(format!("k{round:03}"), format!("v{round:03}"));
            assert_eq!(db.commit(&tx)?, round);
            if round == 30 {
                db.checkpoint()?;
            }
        }
        let expected_before = stored_history(&mut db)?.len();
        assert_eq!(expected_before, usize::try_from(total_txs)? * 2);

        let start = disk.operations()?;
        disk.inject(start + step, Fault::Error(ErrorKind::PermissionDenied))?;
        if db.set_settings(next).is_ok() {
            break;
        }
        let settings = db.superblock().settings;
        let scan_len = stored_history(&mut db)?.len();
        if settings == original {
            saw_pre_commit_error = true;
            assert_eq!(scan_len, expected_before, "step {step}");
            assert_eq!(found(db.history(b"k001")?)?.tx_id, 1, "step {step}");
            assert_eq!(found(db.history(b"k040")?)?.tx_id, 40, "step {step}");
        } else {
            saw_post_commit_error = true;
            assert_eq!(settings, next, "step {step}");
            assert_eq!(scan_len, 5 * 2, "step {step}");
            assert_eq!(db.history(b"k001")?, HistoryAnswer::NotFound, "step {step}");
            assert_eq!(found(db.history(b"k040")?)?.tx_id, 40, "step {step}");
        }
        drop(db);

        let mut reopened = Database::open_with(&disk, options.clone())?;
        let reopened_settings = reopened.superblock().settings;
        let reopened_scan = stored_history(&mut reopened)?.len();
        if reopened_settings == original {
            assert_eq!(reopened_scan, expected_before, "step {step}");
            assert_eq!(found(reopened.history(b"k001")?)?.tx_id, 1, "step {step}");
        } else {
            assert_eq!(reopened_settings, next, "step {step}");
            assert_eq!(reopened_scan, 5 * 2, "step {step}");
            assert_eq!(
                reopened.history(b"k001")?,
                HistoryAnswer::NotFound,
                "step {step}"
            );
            assert_eq!(found(reopened.history(b"k040")?)?.tx_id, 40, "step {step}");
        }
        reopened.check()?;
    }
    assert!(saw_pre_commit_error);
    assert!(saw_post_commit_error);
    Ok(())
}

#[test]
fn zeroing_history_len_when_only_history_remains_leaves_empty_tree() -> TestResult {
    let disk = SimDisk::new(9);
    let mut db = Database::create(&disk, Settings::default())?;
    let mut tx1 = Transaction::new("insert");
    tx1.put("k", "v");
    assert_eq!(db.commit(&tx1)?, 1);
    let mut tx2 = Transaction::new("delete");
    tx2.delete("k");
    assert_eq!(db.commit(&tx2)?, 2);
    db.checkpoint()?;

    db.set_settings(Settings {
        history_len: 0,
        ..Settings::default()
    })?;
    let remaining: Vec<_> = db.scan(..)?.collect::<Result<_, _>>()?;
    assert_eq!(remaining.len(), 0);
    db.check()?;

    drop(db);
    let mut reopened = Database::open(&disk)?;
    let remaining: Vec<_> = reopened.scan(..)?.collect::<Result<_, _>>()?;
    assert_eq!(remaining.len(), 0);
    reopened.check()?;
    Ok(())
}

#[test]
fn history_key_builders_match_fixed_width_decimal_format_on_edges_and_random_values() {
    let tx_ids = [
        0_u64,
        1,
        9,
        10,
        99,
        100,
        999,
        1000,
        999_999,
        u64::from(u32::MAX),
        u64::from(u32::MAX).saturating_add(1),
        10_000_000_000_000_000_000,
        u64::MAX - 1,
        u64::MAX,
    ];
    let indices = [
        0_u32,
        1,
        9,
        10,
        99,
        100,
        999,
        1000,
        9999,
        10_000,
        u32::from(u16::MAX),
        1_000_000_000,
        u32::MAX - 1,
        u32::MAX,
    ];

    for tx_id in tx_ids {
        let expected_header = format!("_history/{tx_id:020}/0000").into_bytes();
        assert_eq!(history::header_key(tx_id), expected_header);
        assert_eq!(history::header_key(tx_id).len(), 34);

        let (start, end) = history::tx_key_range(tx_id);
        let expected_start = format!("_history/{tx_id:020}/").into_bytes();
        let expected_end = format!("_history/{tx_id:020}0").into_bytes();
        assert_eq!(start, expected_start);
        assert_eq!(end, expected_end);
        assert_eq!(start.len(), 30);
        assert_eq!(end.len(), 30);
        assert!(start < end);

        for index in indices {
            let expected_entry = format!("_history/{tx_id:020}/{index:04}").into_bytes();
            let actual = history::entry_key(tx_id, index);
            assert_eq!(actual, expected_entry, "tx_id={tx_id}, index={index}");
            assert!(actual > start);
            assert!(actual < end);
        }
    }

    let mut prev_header: Option<Vec<u8>> = None;
    for tx_id in tx_ids {
        let header = history::header_key(tx_id);
        if let Some(prev) = prev_header {
            assert!(prev < header, "tx_id={tx_id}");
        }
        prev_header = Some(header);
    }

    let mut prev_entry: Option<Vec<u8>> = None;
    for index in [0_u32, 1, 9, 10, 99, 100, 999, 1000, 9999] {
        let entry = history::entry_key(42, index);
        assert_eq!(entry.len(), 34);
        if let Some(prev) = prev_entry {
            assert!(prev < entry, "index={index}");
        }
        prev_entry = Some(entry);
    }

    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    let mut next_u64 = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for _ in 0..500 {
        let tx_id = next_u64();
        let index = u32::try_from(next_u64() & 0xFFFF_FFFF).unwrap_or(0);
        assert_eq!(
            history::header_key(tx_id),
            format!("_history/{tx_id:020}/0000").into_bytes()
        );
        assert_eq!(
            history::entry_key(tx_id, index),
            format!("_history/{tx_id:020}/{index:04}").into_bytes()
        );
        let (start, end) = history::tx_key_range(tx_id);
        assert_eq!(start, format!("_history/{tx_id:020}/").into_bytes());
        assert_eq!(end, format!("_history/{tx_id:020}0").into_bytes());
    }
}
