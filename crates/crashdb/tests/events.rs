#[path = "../examples/record/scenario.rs"]
mod scenario;

use std::io::{self, ErrorKind};
use std::sync::{Arc, Mutex, PoisonError};

use crashdb::db::{Condition, Database, DbError, Options, Transaction};
use crashdb::disk::{Disk, DiskFile};
use crashdb::events::EventLog;
use crashdb::format::Settings;
use crashdb::sim::{Fault, SimDisk, SimFile};

type Calls = Arc<Mutex<Vec<(String, &'static str)>>>;

struct Spy {
    disk: SimDisk,
    calls: Calls,
}

struct SpyFile {
    file: SimFile,
    name: String,
    calls: Calls,
}

impl SpyFile {
    fn note(&self, call: &'static str) {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((self.name.clone(), call));
    }
}

impl Spy {
    fn wrap(&self, name: &str, file: SimFile) -> SpyFile {
        SpyFile {
            file,
            name: name.to_owned(),
            calls: Arc::clone(&self.calls),
        }
    }
}

impl Disk for Spy {
    type File = SpyFile;

    fn create(&self, name: &str) -> io::Result<SpyFile> {
        Ok(self.wrap(name, self.disk.create(name)?))
    }

    fn open(&self, name: &str) -> io::Result<SpyFile> {
        Ok(self.wrap(name, self.disk.open(name)?))
    }
}

impl DiskFile for SpyFile {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.file.read_at(offset, buf)
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<()> {
        self.note("write");
        self.file.write_at(offset, buf)
    }

    fn sync(&mut self) -> io::Result<()> {
        self.note("sync");
        self.file.sync()
    }

    fn sync_soon(&mut self) -> io::Result<()> {
        self.note("sync");
        self.file.sync_soon()
    }

    fn check_sync(&self) -> io::Result<()> {
        self.file.check_sync()
    }

    fn set_len(&mut self, len: u64) -> io::Result<()> {
        self.note("truncate");
        self.file.set_len(len)
    }

    fn len(&self) -> io::Result<u64> {
        self.file.len()
    }

    fn try_lock(&mut self) -> io::Result<bool> {
        self.file.try_lock()
    }
}

fn recorded(log: &EventLog) -> Options {
    Options {
        cache_frames: 4,
        checkpoint_bytes: 2_000,
        events: Some(log.clone()),
    }
}

fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let (_before, after) = line.split_once(&format!("\"{name}\":\""))?;
    after.split_once('"').map(|(value, _rest)| value)
}

fn types(text: &str) -> Vec<&str> {
    text.lines()
        .filter_map(|line| field(line, "event"))
        .collect()
}

fn put(goal: &str, key: &[u8], value: &[u8]) -> Transaction {
    let mut tx = Transaction::new(goal);
    tx.put(key, value);
    tx
}

fn disk_events(text: &str) -> Vec<(String, &'static str)> {
    text.lines()
        .filter_map(|line| {
            let call = match field(line, "event")? {
                "journal_write" | "page_write" | "page_clear" | "superblock_write"
                | "mark_write" => "write",
                "sync" => "sync",
                "truncate" => "truncate",
                _ => return None,
            };
            Some((field(line, "file")?.to_owned(), call))
        })
        .collect()
}

#[test]
fn every_write_and_sync_has_an_event_in_the_same_order() {
    let spy = Spy {
        disk: SimDisk::new(7),
        calls: Calls::default(),
    };
    let log = EventLog::new();
    let mut db = Database::create_with(&spy, Settings::default(), recorded(&log)).unwrap();
    for number in 0..80_u32 {
        let value = vec![b'v'; 200];
        let tx = put("fill", format!("key{number:03}").as_bytes(), &value);
        let _tx = db.commit(&tx).unwrap();
    }
    let settings = Settings {
        history_len: 1,
        ..Settings::default()
    };
    db.set_settings(settings).unwrap();
    let _tx = db.commit(&put("last", b"a", b"b")).unwrap();
    drop(db);
    let db = Database::open_with(&spy, recorded(&log)).unwrap();
    db.close().unwrap();

    let calls = spy.calls.lock().unwrap().clone();
    assert_eq!(disk_events(&log.to_jsonl()), calls);
}

fn disk_calls_match_events(fault_at: u64, fault: Fault) -> bool {
    let spy = Spy {
        disk: SimDisk::new(11),
        calls: Calls::default(),
    };
    let log = EventLog::new();
    assert!(matches!(spy.disk.inject(fault_at, fault), Ok(())));
    let outcome =
        Database::create_with(&spy, Settings::default(), recorded(&log)).and_then(|mut db| {
            for number in 0..12_u32 {
                let value = vec![b'v'; 300];
                let _tx = db.commit(&put("fill", &number.to_le_bytes(), &value))?;
            }
            db.close()
        });
    assert_eq!(
        disk_events(&log.to_jsonl()),
        *spy.calls.lock().unwrap_or_else(PoisonError::into_inner),
        "fault at operation {fault_at}"
    );
    outcome.is_err()
}

#[test]
fn a_call_cut_by_a_crash_or_an_error_still_has_its_event() {
    for fault in [Fault::Crash, Fault::Error(ErrorKind::Other)] {
        let failures = (1..150)
            .filter(|fault_at| disk_calls_match_events(*fault_at, fault))
            .count();
        assert!(failures > 50, "only {failures} faults were hit");
    }
}

#[test]
fn starts_with_a_versioned_header_and_numbers_every_event() {
    let log = EventLog::new();
    let disk = SimDisk::new(1);
    let _db = Database::create_with(&disk, Settings::default(), recorded(&log)).unwrap();
    let text = log.to_jsonl();
    let mut lines = text.lines();
    assert_eq!(
        lines.next(),
        Some(r#"{"format":"crashdb-events","version":1}"#)
    );
    for (number, line) in (1..).zip(lines) {
        assert!(
            line.starts_with(&format!("{{\"n\":{number},\"event\":\"")),
            "{line}"
        );
        assert!(line.ends_with('}'), "{line}");
    }
}

#[test]
fn tells_what_a_transaction_did_and_why_one_was_refused() {
    let log = EventLog::new();
    let disk = SimDisk::new(2);
    let mut db = Database::create_with(&disk, Settings::default(), recorded(&log)).unwrap();
    let mut tx = put("say \"hi\"\n", b"k", &[0xff, 0x00]);
    tx.delete(b"gone");
    let _tx = db.commit(&tx).unwrap();
    let mut refused = Transaction::new("too late");
    refused.put_if(b"k", b"x", Condition::Absent);
    assert!(matches!(
        db.commit(&refused),
        Err(DbError::ConditionFailed { .. })
    ));

    let text = log.to_jsonl();
    for expected in [
        r#""event":"begin","tx":1,"goal":"say \"hi\"\n"}"#,
        r#""event":"change","tx":1,"key":"k","value":{"hex":"ff00"}}"#,
        r#""event":"change","tx":1,"key":"gone","value":null}"#,
        r#""event":"confirmed","tx":1}"#,
        r#""event":"refused","goal":"too late","reason":"condition failed"#,
    ] {
        assert!(text.contains(expected), "missing {expected} in\n{text}");
    }
    let types = types(&text);
    let at = |name: &str| types.iter().position(|found| *found == name).unwrap();
    assert!(at("begin") < at("journal_write"));
    assert!(at("journal_write") < at("confirmed"));
}

#[test]
fn does_not_call_a_commit_with_an_unknown_outcome_refused() {
    let log = EventLog::new();
    let disk = SimDisk::new(5);
    let mut db = Database::create_with(&disk, Settings::default(), recorded(&log)).unwrap();
    let _first = db.commit(&put("first", b"a", b"b")).unwrap();
    let next_write = disk.operations().unwrap().saturating_add(1);
    disk.inject(next_write, Fault::Error(ErrorKind::Other))
        .unwrap();
    assert!(matches!(
        db.commit(&put("lost?", b"k", b"v")),
        Err(DbError::CommitUnknown(_))
    ));
    let text = log.to_jsonl();
    assert!(
        text.contains(r#""event":"unknown","goal":"lost?""#),
        "{text}"
    );
    assert!(!types(&text).contains(&"refused"), "{text}");
}

#[test]
fn shows_the_cache_and_the_keys_of_written_pages() {
    let log = EventLog::new();
    let disk = SimDisk::new(3);
    let mut db = Database::create_with(&disk, Settings::default(), recorded(&log)).unwrap();
    for number in 0..60_u32 {
        let tx = put("fill", format!("key{number:02}").as_bytes(), &[b'v'; 300]);
        let _tx = db.commit(&tx).unwrap();
    }
    db.checkpoint().unwrap();
    let text = log.to_jsonl();
    assert!(types(&text).contains(&"page_load"));
    assert!(types(&text).contains(&"page_evict"));
    assert!(
        text.lines()
            .any(|line| line.contains(r#""event":"page_write""#)
                && line.contains(r#""kind":"leaf""#)
                && line.contains(r#""key59""#)),
        "{text}"
    );
    assert!(
        text.lines()
            .any(|line| line.contains(r#""kind":"internal""#))
    );
}

#[test]
fn records_a_crash_and_what_the_next_start_replays() {
    let log = EventLog::new();
    let disk = SimDisk::new(4);
    let mut db = Database::create_with(&disk, Settings::default(), recorded(&log)).unwrap();
    let _tx = db.commit(&put("survive", b"k", b"v")).unwrap();
    disk.crash().unwrap();
    log.crash();
    drop(db);
    let disk = disk.restart().unwrap();
    let _db = Database::open_with(&disk, recorded(&log)).unwrap();
    let text = log.to_jsonl();
    let tail: Vec<&str> = types(&text)
        .into_iter()
        .skip_while(|name| *name != "crash")
        .filter(|name| matches!(*name, "crash" | "open" | "replayed" | "open_end"))
        .collect();
    assert_eq!(tail, ["crash", "open", "replayed", "open_end"]);
}

#[test]
fn the_same_seed_gives_the_same_file() {
    for seed in 0..20 {
        let first = scenario::record(seed).unwrap();
        assert_eq!(first, scenario::record(seed).unwrap(), "seed {seed}");
        assert!(types(&first).contains(&"crash"), "seed {seed}");
    }
    assert_ne!(scenario::record(1).unwrap(), scenario::record(2).unwrap());
}
