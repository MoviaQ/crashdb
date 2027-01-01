use std::error::Error;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use crashdb::db::{Condition, Database, DbError, Transaction};
use crashdb::disk::{Disk, DiskFile};
use crashdb::format::Settings;
use crashdb::shared::SharedDatabase;
use crashdb::sim::{SimDisk, SimFile};
use crashdb::wal::{self, Found, RecordBody, WAL_FILE};

type TestResult = Result<(), Box<dyn Error>>;

const HANG_LIMIT: Duration = Duration::from_secs(30);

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
    assert!(watchdog.join().is_ok(), "the watchdog failed");
    result
}

#[derive(Default)]
struct Probe {
    wal_syncs: AtomicUsize,
    fail_wal_sync: AtomicBool,
    panic_wal_sync: AtomicBool,
    slow_wal_sync: AtomicBool,
}

#[derive(Clone)]
struct ProbeDisk {
    inner: SimDisk,
    probe: Arc<Probe>,
}

struct ProbeFile {
    inner: SimFile,
    probe: Option<Arc<Probe>>,
}

impl ProbeDisk {
    fn new() -> Self {
        Self {
            inner: SimDisk::new(7),
            probe: Arc::new(Probe::default()),
        }
    }

    fn file(&self, name: &str, inner: SimFile) -> ProbeFile {
        ProbeFile {
            inner,
            probe: (name == WAL_FILE).then(|| Arc::clone(&self.probe)),
        }
    }

    fn syncs(&self) -> usize {
        self.probe.wal_syncs.load(Ordering::SeqCst)
    }
}

impl Disk for ProbeDisk {
    type File = ProbeFile;

    fn create(&self, name: &str) -> io::Result<ProbeFile> {
        Ok(self.file(name, self.inner.create(name)?))
    }

    fn open(&self, name: &str) -> io::Result<ProbeFile> {
        Ok(self.file(name, self.inner.open(name)?))
    }
}

impl DiskFile for ProbeFile {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read_at(offset, buf)
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<()> {
        self.inner.write_at(offset, buf)
    }

    fn sync(&mut self) -> io::Result<()> {
        if let Some(probe) = &self.probe {
            let _earlier = probe.wal_syncs.fetch_add(1, Ordering::SeqCst);
            assert!(
                !probe.panic_wal_sync.load(Ordering::SeqCst),
                "injected panic in fsync"
            );
            if probe.slow_wal_sync.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(20));
            }
            if probe.fail_wal_sync.load(Ordering::SeqCst) {
                return Err(io::Error::other("injected fsync failure"));
            }
        }
        self.inner.sync()
    }

    fn sync_soon(&mut self) -> io::Result<()> {
        self.inner.sync_soon()
    }

    fn check_sync(&self) -> io::Result<()> {
        self.inner.check_sync()
    }

    fn set_len(&mut self, len: u64) -> io::Result<()> {
        self.inner.set_len(len)
    }

    fn len(&self) -> io::Result<u64> {
        self.inner.len()
    }

    fn try_lock(&mut self) -> io::Result<bool> {
        self.inner.try_lock()
    }
}

fn put(key: &str, value: &str) -> Transaction {
    let mut tx = Transaction::new("goal");
    tx.put(key, value);
    tx
}

fn put_if(key: &str, value: &str, condition: Condition) -> Transaction {
    let mut tx = Transaction::new("goal");
    tx.put_if(key, value, condition);
    tx
}

fn create(disk: &ProbeDisk) -> Result<Database<ProbeFile>, DbError> {
    Database::create(disk, Settings::default())
}

#[test]
fn a_group_shares_one_journal_sync_and_gets_numbers_in_order() -> TestResult {
    let disk = ProbeDisk::new();
    let mut db = create(&disk)?;
    let answers = db.commit_group(&[put("a", "1"), put("b", "2"), put("c", "3")]);
    let ids: Vec<u64> = answers.into_iter().collect::<Result<_, _>>()?;
    assert_eq!(ids, [1, 2, 3]);
    assert_eq!(disk.syncs(), 1);
    drop(db);
    let mut db = Database::open(&disk)?;
    assert_eq!(db.get(b"c")?, Some(b"3".to_vec()));
    assert_eq!(db.last_tx(), 3);
    Ok(())
}

#[test]
fn a_condition_sees_earlier_transactions_of_the_same_group() -> TestResult {
    let disk = ProbeDisk::new();
    let mut db = create(&disk)?;
    let mut answers = db
        .commit_group(&[
            put_if("a", "1", Condition::Absent),
            put_if("a", "other", Condition::Absent),
            put_if("a", "2", Condition::Value(b"1".to_vec())),
        ])
        .into_iter();
    assert!(matches!(answers.next(), Some(Ok(1))));
    let refused = answers.next();
    assert!(
        matches!(&refused, Some(Err(DbError::ConditionFailed { actual, .. })) if actual.as_deref() == Some(b"1".as_slice())),
        "{refused:?}"
    );
    assert!(matches!(answers.next(), Some(Ok(2))));
    assert_eq!(db.get(b"a")?, Some(b"2".to_vec()));
    Ok(())
}

#[test]
fn a_delete_earlier_in_the_group_is_seen_as_absent() -> TestResult {
    let disk = ProbeDisk::new();
    let mut db = create(&disk)?;
    let _id = db.commit(&put("a", "1"))?;
    let mut delete = Transaction::new("goal");
    delete.delete("a");
    let answers = db.commit_group(&[delete, put_if("a", "2", Condition::Absent)]);
    assert!(answers.iter().all(Result::is_ok), "{answers:?}");
    assert_eq!(db.get(b"a")?, Some(b"2".to_vec()));
    Ok(())
}

#[test]
fn a_refused_transaction_takes_no_number_and_writes_nothing() -> TestResult {
    let disk = ProbeDisk::new();
    let mut db = create(&disk)?;
    let answers = db.commit_group(&[put("_history/x", "1"), put("b", "2")]);
    assert!(matches!(
        answers.as_slice(),
        [Err(DbError::ReservedKey { .. }), Ok(1)]
    ));
    let answers = db.commit_group(&[put_if("b", "3", Condition::Absent)]);
    assert!(matches!(
        answers.as_slice(),
        [Err(DbError::ConditionFailed { .. })]
    ));
    assert_eq!(disk.syncs(), 1);
    assert_eq!(db.last_tx(), 1);
    Ok(())
}

#[test]
fn every_begin_of_a_group_names_the_last_transaction_synced_before_it() -> TestResult {
    let disk = ProbeDisk::new();
    let mut db = create(&disk)?;
    let _id = db.commit(&put("z", "0"))?;
    let answers = db.commit_group(&[put("a", "1"), put("b", "2")]);
    assert!(answers.iter().all(Result::is_ok), "{answers:?}");
    let journal_id = db.superblock().wal_id;
    let journal = disk.open(WAL_FILE)?;
    let mut seen = Vec::new();
    wal::scan(&journal, &journal_id, |found| {
        if let Found::Next(record) = found
            && let RecordBody::Begin {
                confirmed_through, ..
            } = record.body
        {
            seen.push((record.tx_id, confirmed_through));
        }
        Ok::<(), DbError>(())
    })?;
    assert_eq!(seen, [(1, 0), (2, 1), (3, 1)]);
    Ok(())
}

#[test]
fn a_failed_group_sync_confirms_nobody_and_hides_uncommitted_values() -> TestResult {
    let disk = ProbeDisk::new();
    let mut db = create(&disk)?;
    disk.probe.fail_wal_sync.store(true, Ordering::SeqCst);
    let answers = db.commit_group(&[
        put("a", "secret"),
        put("b", "2"),
        put_if("a", "3", Condition::Absent),
    ]);
    assert!(
        matches!(
            answers.as_slice(),
            [
                Err(DbError::CommitUnknown(_)),
                Err(DbError::CommitUnknown(_)),
                Err(DbError::ReadOnly)
            ]
        ),
        "{answers:?}"
    );
    assert_eq!(db.get(b"a")?, None);
    assert!(matches!(db.commit(&put("c", "1")), Err(DbError::ReadOnly)));
    Ok(())
}

#[test]
fn a_full_journal_is_checkpointed_between_groups() -> TestResult {
    let disk = ProbeDisk::new();
    let options = crashdb::db::Options {
        checkpoint_bytes: 1,
        ..crashdb::db::Options::default()
    };
    let mut db = Database::create_with(&disk, Settings::default(), options)?;
    let _id = db.commit(&put("a", "1"))?;
    let before = db.superblock().generation;
    let answers = db.commit_group(&[put("b", "2"), put("c", "3")]);
    assert!(answers.iter().all(Result::is_ok), "{answers:?}");
    assert_eq!(db.superblock().generation, before + 1);
    Ok(())
}

#[test]
fn threads_committing_at_once_share_syncs_and_lose_no_update() -> TestResult {
    within(HANG_LIMIT, || {
        let disk = ProbeDisk::new();
        let db = SharedDatabase::new(create(&disk)?);
        let _id = db.commit(put("counter", "0"))?;
        disk.probe.slow_wal_sync.store(true, Ordering::SeqCst);
        let before = disk.syncs();
        std::thread::scope(|scope| {
            for _ in 0..8 {
                let _writer = scope.spawn(|| {
                    for _ in 0..5 {
                        loop {
                            let Ok(Some(current)) = db.get(b"counter") else {
                                panic!("counter is missing");
                            };
                            let number: u32 = String::from_utf8_lossy(&current).parse().unwrap();
                            let next = (number + 1).to_string();
                            match db.commit(put_if("counter", &next, Condition::Value(current))) {
                                Ok(_) => break,
                                Err(DbError::ConditionFailed { .. }) => {}
                                Err(err) => panic!("{err}"),
                            }
                        }
                    }
                });
            }
        });
        assert_eq!(db.get(b"counter")?, Some(b"40".to_vec()));
        let before_puts = disk.syncs();
        std::thread::scope(|scope| {
            for writer in 0..16 {
                let db = &db;
                let _writer =
                    scope.spawn(move || db.commit(put(&format!("k{writer}"), "v")).unwrap());
            }
        });
        assert!(
            disk.syncs() - before_puts < 16,
            "no transactions were grouped"
        );
        assert!(disk.syncs() > before);
        assert_eq!(db.into_inner()?.last_tx(), 57);
        Ok(())
    })
}

#[test]
fn a_panic_in_the_leader_leaves_no_thread_waiting() -> TestResult {
    within(HANG_LIMIT, || {
        let disk = ProbeDisk::new();
        let db = SharedDatabase::new(create(&disk)?);
        disk.probe.panic_wal_sync.store(true, Ordering::SeqCst);
        let failed = std::thread::scope(|scope| {
            let writers: Vec<_> = (0..8)
                .map(|writer| {
                    let db = &db;
                    scope.spawn(move || db.commit(put(&format!("k{writer}"), "v")).is_err())
                })
                .collect();
            writers
                .into_iter()
                .map(|writer| writer.join().unwrap_or(true))
                .filter(|failed| *failed)
                .count()
        });
        assert_eq!(failed, 8);
        assert!(matches!(
            db.commit(put("late", "v")),
            Err(DbError::ReadOnly)
        ));
        assert!(matches!(db.get(b"k0"), Err(DbError::ReadOnly)));
        Ok(())
    })
}
