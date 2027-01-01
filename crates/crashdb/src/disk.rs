use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[cfg(not(unix))]
compile_error!("RealFs currently supports only Unix systems (Linux, macOS).");

pub trait Disk {
    type File: DiskFile;

    fn create(&self, name: &str) -> io::Result<Self::File>;

    fn open(&self, name: &str) -> io::Result<Self::File>;
}

pub trait DiskFile {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize>;

    fn read_exact_at(&self, mut offset: u64, mut buf: &mut [u8]) -> io::Result<()> {
        while !buf.is_empty() {
            match self.read_at(offset, buf) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "failed to fill whole buffer",
                    ));
                }
                Ok(n) => {
                    let n_u64 = u64::try_from(n)
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                    let buf_len = buf.len();
                    let Some((_, rest)) = buf.split_at_mut_checked(n) else {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("read_at returned {n} bytes for {buf_len}-byte buffer"),
                        ));
                    };
                    offset = offset.checked_add(n_u64).ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidInput, "read offset overflow")
                    })?;
                    buf = rest;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<()>;

    fn sync(&mut self) -> io::Result<()>;

    fn sync_soon(&mut self) -> io::Result<()>;

    fn check_sync(&self) -> io::Result<()>;

    fn set_len(&mut self, len: u64) -> io::Result<()>;

    fn len(&self) -> io::Result<u64>;

    fn is_empty(&self) -> io::Result<bool> {
        Ok(self.len()? == 0)
    }

    fn try_lock(&mut self) -> io::Result<bool>;
}

#[derive(Debug, Clone)]
pub struct RealFs {
    dir: PathBuf,
}

impl RealFs {
    pub fn new(dir: impl Into<PathBuf>) -> io::Result<Self> {
        let dir = dir.into();
        let meta = fs::metadata(&dir)?;
        if !meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                format!("path is not a directory: {}", dir.display()),
            ));
        }
        Ok(Self { dir })
    }

    fn resolve_path(&self, name: &str) -> io::Result<PathBuf> {
        let file_name = validate_file_name(name)?;
        Ok(self.dir.join(file_name))
    }
}

impl Disk for RealFs {
    type File = RealFile;

    fn create(&self, name: &str) -> io::Result<Self::File> {
        let path = self.resolve_path(name)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)?;
        if let Err(err) = sync_dir(&self.dir) {
            drop(file);
            if let Err(rm_err) = fs::remove_file(&path) {
                return Err(io::Error::new(
                    err.kind(),
                    format!("{err}; cleanup of {} also failed: {rm_err}", path.display()),
                ));
            }
            return Err(err);
        }
        Ok(RealFile::new(file))
    }

    fn open(&self, name: &str) -> io::Result<Self::File> {
        let path = self.resolve_path(name)?;
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        Ok(RealFile::new(file))
    }
}

#[derive(Debug)]
pub struct RealFile {
    file: File,
    flusher: Option<Flusher>,
}

impl RealFile {
    fn new(file: File) -> Self {
        Self {
            file,
            flusher: None,
        }
    }
}

const SYNC_DELAY: Duration = Duration::from_millis(500);

#[derive(Debug)]
struct Flusher {
    requests: Option<mpsc::Sender<()>>,
    syncing: Arc<Mutex<()>>,
    failure: Arc<Mutex<Option<io::Error>>>,
    thread: Option<JoinHandle<()>>,
}

impl Flusher {
    fn start(
        delay: Duration,
        sync: impl Fn() -> io::Result<()> + Send + 'static,
    ) -> io::Result<Self> {
        let (requests, received) = mpsc::channel::<()>();
        let failure = Arc::new(Mutex::new(None));
        let report = Arc::clone(&failure);
        let syncing = Arc::new(Mutex::new(()));
        let busy = Arc::clone(&syncing);
        let thread = thread::Builder::new()
            .name("crashdb-sync".to_owned())
            .spawn(move || {
                let mut failed = false;
                while received.recv().is_ok() {
                    let asked = Instant::now();
                    while let Some(left) = delay.checked_sub(asked.elapsed()) {
                        if received.recv_timeout(left) == Err(RecvTimeoutError::Disconnected) {
                            break;
                        }
                    }
                    let Ok(_running) = busy.lock() else {
                        break;
                    };
                    match sync() {
                        Ok(()) => {
                            failed = false;
                        }
                        Err(err) => {
                            failed = true;
                            if let Ok(mut slot) = report.lock() {
                                *slot = Some(err);
                            }
                        }
                    }
                }
                if failed && let Ok(_running) = busy.lock() {
                    match sync() {
                        Ok(()) => {
                            if let Ok(mut slot) = report.lock() {
                                *slot = None;
                            }
                        }
                        Err(err) => {
                            if let Ok(mut slot) = report.lock() {
                                *slot = Some(err);
                            }
                        }
                    }
                }
            })?;
        Ok(Self {
            requests: Some(requests),
            syncing,
            failure,
            thread: Some(thread),
        })
    }

    fn alone(&self, sync: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        let _running = self.syncing.lock().map_err(|err| poisoned(&err))?;
        self.check_published()?;
        sync()
    }

    fn check(&self) -> io::Result<()> {
        let _running = self.syncing.lock().map_err(|err| poisoned(&err))?;
        self.check_published()
    }

    fn check_published(&self) -> io::Result<()> {
        let mut failure = self.failure.lock().map_err(|err| poisoned(&err))?;
        failure.take().map_or(Ok(()), Err)
    }

    fn request(&self) -> io::Result<()> {
        let _running = self.syncing.lock().map_err(|err| poisoned(&err))?;
        self.check_published()?;
        self.requests
            .as_ref()
            .ok_or_else(stopped)?
            .send(())
            .map_err(|_closed| stopped())
    }
}

fn poisoned<T>(err: &PoisonError<T>) -> io::Error {
    io::Error::other(err.to_string())
}

fn stopped() -> io::Error {
    io::Error::other("the background sync thread stopped")
}

impl Drop for Flusher {
    fn drop(&mut self) {
        self.requests = None;
        if let Some(thread) = self.thread.take() {
            drop(thread.join());
        }
    }
}

impl DiskFile for RealFile {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        use std::os::unix::fs::FileExt;
        self.file.read_at(buf, offset)
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<()> {
        use std::os::unix::fs::FileExt;
        self.file.write_all_at(buf, offset)
    }

    fn sync(&mut self) -> io::Result<()> {
        match &self.flusher {
            Some(flusher) => flusher.alone(|| sync_file(&self.file)),
            None => sync_file(&self.file),
        }
    }

    fn sync_soon(&mut self) -> io::Result<()> {
        let flusher = if let Some(flusher) = self.flusher.take() {
            flusher
        } else {
            let file = self.file.try_clone()?;
            Flusher::start(SYNC_DELAY, move || sync_file(&file))?
        };
        self.flusher.insert(flusher).request()
    }

    fn check_sync(&self) -> io::Result<()> {
        match &self.flusher {
            Some(flusher) => flusher.check(),
            None => Ok(()),
        }
    }

    fn set_len(&mut self, len: u64) -> io::Result<()> {
        self.file.set_len(len)
    }

    fn len(&self) -> io::Result<u64> {
        Ok(self.file.metadata()?.len())
    }

    fn try_lock(&mut self) -> io::Result<bool> {
        match self.file.try_lock() {
            Ok(()) => Ok(true),
            Err(fs::TryLockError::WouldBlock) => Ok(false),
            Err(fs::TryLockError::Error(err)) => Err(err),
        }
    }
}

pub(crate) fn validate_file_name(name: &str) -> io::Result<&Path> {
    if name.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "file name must not be empty",
        ));
    }
    if name.contains('/') || name.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("file name must not contain '/' or NUL: {name:?}"),
        ));
    }
    let path = Path::new(name);
    let mut components = path.components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => Ok(path),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("file name must be a single normal segment: {name:?}"),
        )),
    }
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    let dir_file = File::open(dir)?;
    sync_file(&dir_file)
}

fn sync_file(file: &File) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        sync_file_macos(file)
    }
    #[cfg(not(target_os = "macos"))]
    {
        file.sync_all()
    }
}

#[cfg(target_os = "macos")]
fn sync_file_macos(file: &File) -> io::Result<()> {
    use std::os::fd::AsRawFd;

    const F_FULLFSYNC: std::ffi::c_int = 51;

    #[expect(
        unsafe_code,
        reason = "macOS F_FULLFSYNC requires a direct fcntl call without silently falling back to fsync"
    )]
    unsafe extern "C" {
        fn fcntl(fd: std::ffi::c_int, cmd: std::ffi::c_int, ...) -> std::ffi::c_int;
    }

    #[expect(
        unsafe_code,
        reason = "macOS F_FULLFSYNC requires a direct fcntl call on a valid descriptor"
    )]
    // SAFETY: `file` stays open during the call, so its descriptor is valid.
    let rc = unsafe { fcntl(file.as_raw_fd(), F_FULLFSYNC) };
    if rc == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "crashdb-disk-test-{}-{}-{id}",
                std::process::id(),
                label
            ));
            fs::create_dir(&path).expect("failed to create temp dir");
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            drop(fs::remove_dir_all(&self.path));
        }
    }

    fn counting(delay: Duration, fail: bool) -> (Flusher, Arc<AtomicU64>, mpsc::Receiver<()>) {
        let count = Arc::new(AtomicU64::new(0));
        let (done, synced) = mpsc::channel();
        let counter = Arc::clone(&count);
        let flusher = Flusher::start(delay, move || {
            let _before = counter.fetch_add(1, Ordering::SeqCst);
            done.send(()).map_err(io::Error::other)?;
            if fail {
                return Err(io::Error::from(io::ErrorKind::PermissionDenied));
            }
            Ok(())
        })
        .unwrap();
        (flusher, count, synced)
    }

    #[cfg(unix)]
    #[test]
    fn sync_file_rejects_a_pipe() {
        let (reader, _writer) = std::io::pipe().unwrap();
        let file = File::from(std::os::fd::OwnedFd::from(reader));
        assert!(sync_file(&file).is_err());
    }

    #[test]
    fn a_requested_sync_runs_in_the_background_after_the_delay() {
        let delay = Duration::from_millis(50);
        let (flusher, count, synced) = counting(delay, false);
        let asked = Instant::now();
        flusher.request().unwrap();
        synced.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(asked.elapsed() >= delay);
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn closing_runs_a_waiting_sync_at_once() {
        let (flusher, count, _synced) = counting(Duration::from_secs(3600), false);
        flusher.request().unwrap();
        flusher.request().unwrap();
        drop(flusher);
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn closing_retries_a_failed_background_sync_once() {
        let (flusher, count, synced) = counting(Duration::ZERO, true);
        flusher.request().unwrap();
        synced.recv_timeout(Duration::from_secs(10)).unwrap();
        drop(flusher);
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn check_waits_for_an_in_flight_sync_and_reports_its_failure() {
        let (started, running) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let flusher = Flusher::start(Duration::ZERO, move || {
            started.send(()).map_err(io::Error::other)?;
            let outcome = released.recv_timeout(Duration::from_secs(10));
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{outcome:?}"),
            ))
        })
        .unwrap();
        flusher.request().unwrap();
        running.recv_timeout(Duration::from_secs(10)).unwrap();
        let unblocker = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            release.send(()).unwrap();
        });
        let err = flusher.check().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        unblocker.join().unwrap();
    }

    #[test]
    fn a_request_waits_for_a_failing_sync_and_reports_it() {
        let (started, running) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let calls = AtomicU64::new(0);
        let flusher = Flusher::start(Duration::ZERO, move || {
            if calls.fetch_add(1, Ordering::SeqCst) != 0 {
                return Ok(());
            }
            started.send(()).map_err(io::Error::other)?;
            let outcome = released.recv_timeout(Duration::from_secs(10));
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{outcome:?}"),
            ))
        })
        .unwrap();
        flusher.request().unwrap();
        running.recv_timeout(Duration::from_secs(10)).unwrap();
        let unblocker = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            release.send(()).unwrap();
        });
        let err = flusher.request().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        unblocker.join().unwrap();
    }

    #[test]
    fn a_second_request_does_not_cut_the_delay_short() {
        let (flusher, count, synced) = counting(Duration::from_secs(3600), false);
        flusher.request().unwrap();
        flusher.request().unwrap();
        assert!(synced.recv_timeout(Duration::from_millis(200)).is_err());
        drop(flusher);
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_direct_sync_of_a_real_file_reports_a_failed_background_sync() {
        let dir = TempDir::new("reported");
        let mut file = RealFs::new(&dir.path).unwrap().create("data.mark").unwrap();
        let (flusher, _count, synced) = counting(Duration::ZERO, true);
        flusher.request().unwrap();
        synced.recv_timeout(Duration::from_secs(10)).unwrap();
        file.flusher = Some(flusher);
        let deadline = Instant::now() + Duration::from_secs(10);
        while file.sync().is_ok() {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
    }

    #[test]
    fn a_direct_sync_waits_for_the_background_one_and_reports_its_failure() {
        let (started, running) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let flusher = Flusher::start(Duration::ZERO, move || {
            started.send(()).map_err(io::Error::other)?;
            let outcome = released.recv_timeout(Duration::from_secs(10));
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{outcome:?}"),
            ))
        })
        .unwrap();
        flusher.request().unwrap();
        running.recv_timeout(Duration::from_secs(10)).unwrap();
        let unblocker = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            release.send(()).unwrap();
        });
        let err = flusher.alone(|| Ok(())).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        unblocker.join().unwrap();
    }

    #[test]
    fn a_request_waits_for_an_in_flight_sync_to_finish() {
        let (started, running) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let calls = AtomicU64::new(0);
        let finished = Arc::new(AtomicBool::new(false));
        let done = Arc::clone(&finished);
        let flusher = Flusher::start(Duration::ZERO, move || {
            if calls.fetch_add(1, Ordering::SeqCst) != 0 {
                return Ok(());
            }
            started.send(()).map_err(io::Error::other)?;
            let _outcome = released.recv_timeout(Duration::from_secs(10));
            done.store(true, Ordering::SeqCst);
            Ok(())
        })
        .unwrap();
        flusher.request().unwrap();
        running.recv_timeout(Duration::from_secs(10)).unwrap();
        let unblocker = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            release.send(()).unwrap();
        });
        flusher.request().unwrap();
        assert!(finished.load(Ordering::SeqCst));
        unblocker.join().unwrap();
    }

    #[test]
    fn a_failed_background_sync_is_reported_by_the_next_call() {
        let (flusher, _count, synced) = counting(Duration::ZERO, true);
        flusher.request().unwrap();
        synced.recv_timeout(Duration::from_secs(10)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let err = loop {
            if let Err(err) = flusher.check() {
                break err;
            }
            assert!(Instant::now() < deadline);
            thread::yield_now();
        };
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn a_real_file_syncs_soon_on_a_helper_thread() {
        let dir = TempDir::new("soon");
        let mut file = RealFs::new(&dir.path).unwrap().create("data.mark").unwrap();
        assert!(file.flusher.is_none());
        file.write_at(0, b"mark").unwrap();
        file.sync_soon().unwrap();
        file.sync_soon().unwrap();
        assert!(file.flusher.is_some());
        file.sync().unwrap();
    }

    #[test]
    fn create_write_sync_reopen_and_read() {
        let dir = TempDir::new("roundtrip");
        let fs = RealFs::new(&dir.path).unwrap();

        let mut file = fs.create("data.db").unwrap();
        assert_eq!(file.len().unwrap(), 0);
        assert!(file.is_empty().unwrap());

        file.write_at(0, b"hello crashdb").unwrap();
        assert_eq!(file.len().unwrap(), 13);
        assert!(!file.is_empty().unwrap());
        file.sync().unwrap();
        drop(file);

        let reopened = fs.open("data.db").unwrap();
        let mut buf = [0u8; 32];
        let n = reopened.read_at(0, &mut buf).unwrap();
        assert_eq!(n, 13);
        assert_eq!(&buf[..n], b"hello crashdb");

        assert_eq!(reopened.read_at(100, &mut buf).unwrap(), 0);
    }

    #[test]
    fn positional_write_and_truncate_and_extend() {
        let dir = TempDir::new("resize");
        let fs = RealFs::new(&dir.path).unwrap();
        let mut file = fs.create("data.wal").unwrap();

        file.write_at(0, b"abcdef").unwrap();
        file.write_at(2, b"XY").unwrap();

        let mut buf = [0u8; 6];
        assert_eq!(file.read_at(0, &mut buf).unwrap(), 6);
        assert_eq!(&buf, b"abXYef");

        file.set_len(4).unwrap();
        assert_eq!(file.len().unwrap(), 4);
        let mut short = [0u8; 6];
        assert_eq!(file.read_at(0, &mut short).unwrap(), 4);
        assert_eq!(&short[..4], b"abXY");

        file.set_len(8).unwrap();
        assert_eq!(file.len().unwrap(), 8);
        let mut extended = [1u8; 8];
        assert_eq!(file.read_at(0, &mut extended).unwrap(), 8);
        assert_eq!(&extended, b"abXY\0\0\0\0");
        file.sync().unwrap();
    }

    #[test]
    fn create_existing_file_fails_without_truncating() {
        let dir = TempDir::new("exists");
        let fs = RealFs::new(&dir.path).unwrap();

        let mut file = fs.create("data.db").unwrap();
        file.write_at(0, b"keep").unwrap();
        file.sync().unwrap();
        drop(file);

        let err = fs.create("data.db").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);

        let reopened = fs.open("data.db").unwrap();
        let mut buf = [0u8; 8];
        let n = reopened.read_at(0, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"keep");
    }

    #[test]
    fn open_missing_file_returns_not_found() {
        let dir = TempDir::new("missing");
        let fs = RealFs::new(&dir.path).unwrap();

        let err = fs.open("absent.db").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn real_fs_new_rejects_missing_or_file_path() {
        let dir = TempDir::new("bad-dir");
        let missing = dir.path.join("does-not-exist");
        assert_eq!(
            RealFs::new(&missing).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );

        let regular_file = dir.path.join("file.txt");
        fs::write(&regular_file, b"x").unwrap();
        assert_eq!(
            RealFs::new(&regular_file).unwrap_err().kind(),
            io::ErrorKind::NotADirectory
        );
    }

    #[test]
    fn rejects_invalid_file_names() {
        let dir = TempDir::new("bad-names");
        let fs = RealFs::new(&dir.path).unwrap();

        for bad in [
            "",
            ".",
            "..",
            "sub/data.db",
            "/tmp/data.db",
            "data.db/",
            "data.db/.",
            "a\0b",
        ] {
            assert_eq!(
                fs.create(bad).unwrap_err().kind(),
                io::ErrorKind::InvalidInput,
                "create accepted {bad:?}"
            );
            assert_eq!(
                fs.open(bad).unwrap_err().kind(),
                io::ErrorKind::InvalidInput,
                "open accepted {bad:?}"
            );
        }
    }

    struct FakeFile {
        data: Vec<u8>,
        max_chunk: usize,
        interrupts_left: std::cell::Cell<usize>,
        oversize: bool,
        fail_with: std::cell::Cell<Option<io::ErrorKind>>,
    }

    impl FakeFile {
        fn new(data: &[u8]) -> Self {
            Self {
                data: data.to_vec(),
                max_chunk: data.len(),
                interrupts_left: std::cell::Cell::new(0),
                oversize: false,
                fail_with: std::cell::Cell::new(None),
            }
        }
    }

    impl DiskFile for FakeFile {
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
            if let Some(kind) = self.fail_with.take() {
                return Err(io::Error::from(kind));
            }
            if self.oversize {
                return Ok(buf.len().saturating_add(1));
            }
            let left = self.interrupts_left.get();
            if left > 0 {
                self.interrupts_left.set(left.saturating_sub(1));
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            let start = usize::try_from(offset).unwrap_or(self.data.len());
            let remaining = self.data.len().saturating_sub(start);
            let n = buf.len().min(self.max_chunk).min(remaining);
            let end = start.saturating_add(n);
            buf[..n].copy_from_slice(&self.data[start..end]);
            Ok(n)
        }

        fn write_at(&mut self, _offset: u64, _buf: &[u8]) -> io::Result<()> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }

        fn sync(&mut self) -> io::Result<()> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }

        fn sync_soon(&mut self) -> io::Result<()> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }

        fn check_sync(&self) -> io::Result<()> {
            Ok(())
        }

        fn set_len(&mut self, _len: u64) -> io::Result<()> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }

        fn len(&self) -> io::Result<u64> {
            u64::try_from(self.data.len())
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
        }

        fn try_lock(&mut self) -> io::Result<bool> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
    }

    #[test]
    fn read_exact_at_handles_short_reads_and_eof() {
        let mut file = FakeFile::new(b"crashdb");
        file.max_chunk = 2;

        let mut buf = [0u8; 7];
        file.read_exact_at(0, &mut buf).unwrap();
        assert_eq!(&buf, b"crashdb");

        let mut too_long = [0u8; 8];
        let err = file.read_exact_at(0, &mut too_long).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn read_exact_at_retries_interrupted_and_propagates_errors() {
        let interrupted = FakeFile::new(b"retry");
        interrupted.interrupts_left.set(2);
        let mut buf = [0u8; 5];
        interrupted.read_exact_at(0, &mut buf).unwrap();
        assert_eq!(&buf, b"retry");

        let mut oversize = FakeFile::new(b"retry");
        oversize.oversize = true;
        assert_eq!(
            oversize.read_exact_at(0, &mut buf).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );

        let broken = FakeFile::new(b"retry");
        broken.fail_with.set(Some(io::ErrorKind::PermissionDenied));
        assert_eq!(
            broken.read_exact_at(0, &mut buf).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }
}
