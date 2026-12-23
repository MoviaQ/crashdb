//! Bramka dyskowa: jedyne miejsce w silniku, które dotyka plików.
//!
//! W działającej bazie za bramką stoi [`RealFs`]. W testach awarii
//! zastępuje ją udawany dysk w pamięci, [`SimDisk`](crate::sim::SimDisk).

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Component, Path, PathBuf};

#[cfg(not(unix))]
compile_error!("RealFs wspiera obecnie wyłącznie systemy Unix (Linux, macOS).");

/// Dostęp do plików bazy danych.
pub trait Disk {
    /// Uchwyt pliku zwracany przez [`Self::create`] i [`Self::open`].
    type File: DiskFile;

    /// Tworzy nowy plik w katalogu bazy i utrwala wpis w katalogu.
    ///
    /// Zwraca błąd, gdy plik już istnieje albo nazwa jest niepoprawna.
    /// W razie nieudanej synchronizacji katalogu implementacja próbuje
    /// usunąć nowo utworzony plik przed zwróceniem błędu.
    fn create(&self, name: &str) -> io::Result<Self::File>;

    /// Otwiera istniejący plik do odczytu i zapisu i utrwala wpis w katalogu.
    ///
    /// Program mógł zginąć w trakcie [`Self::create`], zanim wpis był trwały.
    fn open(&self, name: &str) -> io::Result<Self::File>;
}

/// Uchwyt pojedynczego pliku za bramką dyskową.
///
/// Każda operacja odczytu i zapisu dostaje jawny offset w bajtach, dzięki
/// czemu kod nie zależy od ukrytego kursora pliku.
pub trait DiskFile {
    /// Czyta bajty od pozycji `offset` do `buf`, zwracając liczbę przeczytanych bajtów.
    ///
    /// Może zwrócić mniej bajtów niż `buf.len()` także przed końcem pliku
    /// (krótki odczyt). Zwraca `0`, gdy `offset` wypada na końcu pliku lub poza nim.
    /// Aby przeczytać dokładnie `buf.len()` bajtów, użyj [`Self::read_exact_at`].
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize>;

    /// Czyta dokładnie `buf.len()` bajtów od pozycji `offset`, ponawiając krótkie odczyty.
    ///
    /// Zwraca błąd `UnexpectedEof`, gdy plik skończy się przed wypełnieniem `buf`.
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

    /// Zapisuje wszystkie bajty z `buf` od pozycji `offset`.
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<()>;

    /// Utrwala zapisane zmiany na nośniku (`F_FULLFSYNC` na macOS, `fsync` na innych).
    fn sync(&mut self) -> io::Result<()>;

    /// Ustawia długość pliku na `len` bajtów (skraca lub uzupełnia zerami).
    fn set_len(&mut self, len: u64) -> io::Result<()>;

    /// Zwraca bieżącą długość pliku w bajtach.
    fn len(&self) -> io::Result<u64>;

    /// Zwraca `true`, gdy plik ma długość 0 bajtów.
    fn is_empty(&self) -> io::Result<bool> {
        Ok(self.len()? == 0)
    }

    /// Zakłada wyłączną blokadę pliku do momentu zamknięcia uchwytu.
    ///
    /// Zwraca `Ok(true)`, gdy blokada została założona, `Ok(false)`, gdy trzyma
    /// ją już inny uchwyt lub proces, albo błąd dysku.
    fn try_lock(&mut self) -> io::Result<bool>;
}

/// Implementacja [`Disk`] oparta na prawdziwym katalogu systemu plików.
#[derive(Debug, Clone)]
pub struct RealFs {
    dir: PathBuf,
}

impl RealFs {
    /// Otwiera katalog bazy danych.
    ///
    /// Zwraca błąd, jeśli ścieżka nie istnieje albo nie jest katalogiem.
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
        Ok(RealFile { file })
    }

    fn open(&self, name: &str) -> io::Result<Self::File> {
        let path = self.resolve_path(name)?;
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        sync_dir(&self.dir)?;
        Ok(RealFile { file })
    }
}

/// Uchwyt prawdziwego pliku systemu operacyjnego.
#[derive(Debug)]
pub struct RealFile {
    file: File,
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
        sync_file(&self.file)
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
    // `Path::components()` pomija końcowe `/` i `/.`, a `Path` dopuszcza bajt NUL.
    // Odrzucamy je jawnie, żeby bramka realna i symulowana zgadzały się co do nazw.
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

#[cfg(target_os = "macos")]
fn sync_file(file: &File) -> io::Result<()> {
    use std::os::fd::AsRawFd;

    // Stała `F_FULLFSYNC` z `<sys/fcntl.h>` na macOS.
    // Wywołujemy ją bezpośrednio, bez cichego przejścia na zwykłe `fsync`.
    const F_FULLFSYNC: std::ffi::c_int = 51;

    #[expect(
        unsafe_code,
        reason = "macOS F_FULLFSYNC wymaga bezpośredniego wywołania fcntl bez cichego przejścia na fsync"
    )]
    unsafe extern "C" {
        fn fcntl(fd: std::ffi::c_int, cmd: std::ffi::c_int, ...) -> std::ffi::c_int;
    }

    #[expect(
        unsafe_code,
        reason = "macOS F_FULLFSYNC wymaga bezpośredniego wywołania fcntl na ważnym deskryptorze"
    )]
    // SAFETY: `file` pozostaje otwarty podczas wywołania, więc jego deskryptor jest ważny.
    let rc = unsafe { fcntl(file.as_raw_fd(), F_FULLFSYNC) };
    if rc == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn sync_file(file: &File) -> io::Result<()> {
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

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

        // Odczyt poza końcem pliku zwraca 0 bajtów.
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
