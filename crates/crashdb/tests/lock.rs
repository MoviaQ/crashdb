use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crashdb::disk::{Disk, DiskFile, RealFs};
use crashdb::format::{Settings, WAL_ID_LEN};
use crashdb::sim::{Fault, SimDisk};
use crashdb::store::{DATA_FILE, LogPosition, Store, StoreError};

const NO_LOG: LogPosition = LogPosition {
    tx_id: 0,
    lsn: 0,
    wal_id: [0; WAL_ID_LEN],
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> std::io::Result<Self> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("crashdb-lock-{label}-{}-{id}", std::process::id()));
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        drop(std::fs::remove_dir_all(&self.0));
    }
}

#[test]
fn sim_file_lock_is_exclusive_idempotent_and_released_on_drop_and_crash() {
    let disk = SimDisk::new(1);
    let mut first = disk.create(DATA_FILE).unwrap();
    let mut second = disk.open(DATA_FILE).unwrap();

    assert!(first.try_lock().unwrap());
    assert!(first.try_lock().unwrap());
    assert!(!second.try_lock().unwrap());

    drop(first);
    assert!(second.try_lock().unwrap());

    disk.crash().unwrap();
    let restarted = disk.restart().unwrap();
    let mut after_crash = restarted.open(DATA_FILE).unwrap();
    assert!(after_crash.try_lock().unwrap());

    // Zamknięcie uchwytu sprzed awarii nie może zwolnić nowej blokady.
    drop(second);
    let mut third = restarted.open(DATA_FILE).unwrap();
    assert!(!third.try_lock().unwrap());

    drop(after_crash);
    assert!(third.try_lock().unwrap());
}

#[test]
fn sim_store_rejects_second_open_and_create_without_io_writes() {
    let disk = SimDisk::new(1);
    let mut store = Store::create(&disk, Settings::default(), NO_LOG).unwrap();
    store.insert(b"k", b"v").unwrap();
    store.checkpoint(NO_LOG).unwrap();

    let ops_before_open = disk.operations().unwrap();
    let open_err = Store::open(&disk).unwrap_err();
    assert!(matches!(open_err, StoreError::AlreadyOpen));
    assert_eq!(open_err.to_string(), "baza jest już otwarta");
    // Tylko open + try_lock, bez odczytu ani zapisu.
    assert_eq!(disk.operations().unwrap() - ops_before_open, 2);

    let ops_before_create = disk.operations().unwrap();
    let create_err = Store::create(&disk, Settings::default(), NO_LOG).unwrap_err();
    assert!(matches!(create_err, StoreError::AlreadyOpen));
    // Tylko create (AlreadyExists) + open + try_lock, bez odczytu ani zapisu.
    assert_eq!(disk.operations().unwrap() - ops_before_create, 3);

    drop(store);
    let mut reopened = Store::open(&disk).unwrap();
    assert_eq!(reopened.get(b"k").unwrap().as_deref(), Some(&b"v"[..]));
}

#[test]
fn sim_store_create_refuses_locked_unfinished_file() {
    let disk = SimDisk::new(1);
    let mut file = disk.create(DATA_FILE).unwrap();
    assert!(file.try_lock().unwrap());

    let ops_before = disk.operations().unwrap();
    let err = Store::create(&disk, Settings::default(), NO_LOG).unwrap_err();
    assert!(matches!(err, StoreError::AlreadyOpen));
    assert_eq!(disk.operations().unwrap() - ops_before, 3);
}

#[test]
fn sim_store_releases_lock_after_crash_and_propagates_lock_error() {
    let disk = SimDisk::new(1);
    let mut store = Store::create(&disk, Settings::default(), NO_LOG).unwrap();
    store.insert(b"a", b"1").unwrap();
    store.checkpoint(NO_LOG).unwrap();

    disk.crash().unwrap();
    let restarted = disk.restart().unwrap();
    let mut reopened = Store::open(&restarted).unwrap();
    assert_eq!(reopened.get(b"a").unwrap().as_deref(), Some(&b"1"[..]));
    drop(store);
    drop(reopened);

    // Błąd z try_lock przy otwarciu wraca jako StoreError::Io.
    let next_op = restarted.operations().unwrap().saturating_add(2);
    restarted
        .inject(next_op, Fault::Error(ErrorKind::PermissionDenied))
        .unwrap();
    let Err(StoreError::Io(err)) = Store::open(&restarted) else {
        panic!("oczekiwano błędu IO z try_lock");
    };
    assert_eq!(err.kind(), ErrorKind::PermissionDenied);

    // Błąd z try_lock przy tworzeniu nowego pliku wraca jako StoreError::Io.
    let fresh = SimDisk::new(2);
    fresh
        .inject(2, Fault::Error(ErrorKind::PermissionDenied))
        .unwrap();
    let Err(StoreError::Io(err)) = Store::create(&fresh, Settings::default(), NO_LOG) else {
        panic!("oczekiwano błędu IO z try_lock przy create");
    };
    assert_eq!(err.kind(), ErrorKind::PermissionDenied);
}

#[test]
fn real_file_rejects_second_open_and_create_until_closed() {
    let dir = TempDir::new("same-process").unwrap();
    let fs = RealFs::new(&dir.0).unwrap();
    let mut store = Store::create(&fs, Settings::default(), NO_LOG).unwrap();
    store.insert(b"key", b"value").unwrap();
    store.checkpoint(NO_LOG).unwrap();

    let before = std::fs::read(dir.0.join(DATA_FILE)).unwrap();

    let open_err = Store::open(&fs).unwrap_err();
    assert!(matches!(open_err, StoreError::AlreadyOpen));
    let create_err = Store::create(&fs, Settings::default(), NO_LOG).unwrap_err();
    assert!(matches!(create_err, StoreError::AlreadyOpen));

    assert_eq!(std::fs::read(dir.0.join(DATA_FILE)).unwrap(), before);

    drop(store);
    let mut reopened = Store::open(&fs).unwrap();
    assert_eq!(
        reopened.get(b"key").unwrap().as_deref(),
        Some(&b"value"[..])
    );
}

#[test]
fn real_file_lock_blocks_other_process_and_clears_after_sigkill() {
    if let Ok(dir) = std::env::var("CRASHDB_LOCK_HELPER_DIR") {
        let fs = RealFs::new(dir).unwrap();
        let mut store = Store::create(&fs, Settings::default(), NO_LOG).unwrap();
        store.insert(b"from", b"child").unwrap();
        store.checkpoint(NO_LOG).unwrap();
        println!("LOCKED");
        std::io::stdout().flush().unwrap();
        std::thread::sleep(Duration::from_secs(60));
        return;
    }

    let dir = TempDir::new("cross-process").unwrap();
    let exe = std::env::current_exe().unwrap();
    let mut child = Command::new(exe)
        .args([
            "--exact",
            "real_file_lock_blocks_other_process_and_clears_after_sigkill",
            "--nocapture",
        ])
        .env("CRASHDB_LOCK_HELPER_DIR", &dir.0)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();

    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let mut locked = false;
    while reader.read_line(&mut line).unwrap() > 0 {
        if line.trim() == "LOCKED" {
            locked = true;
            break;
        }
        line.clear();
    }
    assert!(locked, "child exited before acquiring lock");

    let fs = RealFs::new(&dir.0).unwrap();
    let before = std::fs::read(dir.0.join(DATA_FILE)).unwrap();

    let open_err = Store::open(&fs).unwrap_err();
    assert!(matches!(open_err, StoreError::AlreadyOpen));
    let create_err = Store::create(&fs, Settings::default(), NO_LOG).unwrap_err();
    assert!(matches!(create_err, StoreError::AlreadyOpen));
    assert_eq!(std::fs::read(dir.0.join(DATA_FILE)).unwrap(), before);

    child.kill().unwrap();
    let _status = child.wait().unwrap();

    let mut reopened = Store::open(&fs).unwrap();
    assert_eq!(
        reopened.get(b"from").unwrap().as_deref(),
        Some(&b"child"[..])
    );
}
