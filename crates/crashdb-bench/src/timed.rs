use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crashdb::disk::{Disk, DiskFile};

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Cost {
    pub(crate) calls: u64,
    pub(crate) time: Duration,
}

pub(crate) type Costs = BTreeMap<String, Cost>;

#[derive(Debug, Clone, Default)]
pub(crate) struct Ledger(Arc<Mutex<Costs>>);

impl Ledger {
    pub(crate) fn take(&self) -> Costs {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn timed<T>(&self, file: &str, call: &str, work: impl FnOnce() -> T) -> T {
        let started = Instant::now();
        let result = work();
        let elapsed = started.elapsed();
        let mut costs = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let cost = costs.entry(format!("{file} {call}")).or_default();
        cost.calls = cost.calls.saturating_add(1);
        cost.time = cost.time.saturating_add(elapsed);
        result
    }
}

pub(crate) struct TimedDisk<D> {
    pub(crate) inner: D,
    pub(crate) ledger: Ledger,
}

impl<D: Disk> TimedDisk<D> {
    fn wrap(&self, name: &str, file: D::File) -> TimedFile<D::File> {
        TimedFile {
            inner: file,
            name: name.to_owned(),
            ledger: self.ledger.clone(),
        }
    }
}

impl<D: Disk> Disk for TimedDisk<D> {
    type File = TimedFile<D::File>;

    fn create(&self, name: &str) -> io::Result<Self::File> {
        let file = self
            .ledger
            .timed(name, "create", || self.inner.create(name))?;
        Ok(self.wrap(name, file))
    }

    fn open(&self, name: &str) -> io::Result<Self::File> {
        let file = self.ledger.timed(name, "open", || self.inner.open(name))?;
        Ok(self.wrap(name, file))
    }
}

pub(crate) struct TimedFile<F> {
    inner: F,
    name: String,
    ledger: Ledger,
}

impl<F: DiskFile> DiskFile for TimedFile<F> {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.ledger
            .timed(&self.name, "read", || self.inner.read_at(offset, buf))
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<()> {
        self.ledger
            .timed(&self.name, "write", || self.inner.write_at(offset, buf))
    }

    fn sync(&mut self) -> io::Result<()> {
        self.ledger.timed(&self.name, "sync", || self.inner.sync())
    }

    fn sync_soon(&mut self) -> io::Result<()> {
        self.ledger
            .timed(&self.name, "sync request", || self.inner.sync_soon())
    }

    fn check_sync(&self) -> io::Result<()> {
        self.ledger
            .timed(&self.name, "sync check", || self.inner.check_sync())
    }

    fn set_len(&mut self, len: u64) -> io::Result<()> {
        self.ledger
            .timed(&self.name, "truncate", || self.inner.set_len(len))
    }

    fn len(&self) -> io::Result<u64> {
        self.ledger.timed(&self.name, "length", || self.inner.len())
    }

    fn try_lock(&mut self) -> io::Result<bool> {
        self.ledger
            .timed(&self.name, "lock", || self.inner.try_lock())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crashdb::disk::RealFs;

    #[test]
    fn every_call_reaches_the_file_and_is_counted() {
        let dir = std::env::temp_dir().join(format!("crashdb-bench-timed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        drop(std::fs::remove_file(dir.join("f")));
        let disk = TimedDisk {
            inner: RealFs::new(&dir).unwrap(),
            ledger: Ledger::default(),
        };
        let mut file = disk.create("f").unwrap();
        let mut other = disk.open("f").unwrap();

        file.write_at(0, b"abc").unwrap();
        file.sync().unwrap();
        file.check_sync().unwrap();
        file.sync_soon().unwrap();
        file.set_len(2).unwrap();
        assert_eq!(file.len().unwrap(), 2);
        let mut read = [0; 2];
        assert_eq!(file.read_at(0, &mut read).unwrap(), 2);
        assert_eq!(&read, b"ab");
        assert!(file.try_lock().unwrap());
        assert!(!other.try_lock().unwrap());

        let costs = disk.ledger.take();
        let calls: Vec<_> = costs
            .iter()
            .map(|(name, cost)| (name.as_str(), cost.calls))
            .collect();
        assert_eq!(
            calls,
            [
                ("f create", 1),
                ("f length", 1),
                ("f lock", 2),
                ("f open", 1),
                ("f read", 1),
                ("f sync", 1),
                ("f sync check", 1),
                ("f sync request", 1),
                ("f truncate", 1),
                ("f write", 1),
            ]
        );
        assert!(costs.values().any(|cost| cost.time > Duration::ZERO));
        assert!(disk.ledger.take().is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_background_sync_is_passed_on() {
        struct Failing;

        impl DiskFile for Failing {
            fn read_at(&self, _offset: u64, _buf: &mut [u8]) -> io::Result<usize> {
                Ok(0)
            }
            fn write_at(&mut self, _offset: u64, _buf: &[u8]) -> io::Result<()> {
                Ok(())
            }
            fn sync(&mut self) -> io::Result<()> {
                Ok(())
            }
            fn sync_soon(&mut self) -> io::Result<()> {
                Err(io::Error::other("soon"))
            }
            fn check_sync(&self) -> io::Result<()> {
                Err(io::Error::other("check"))
            }
            fn set_len(&mut self, _len: u64) -> io::Result<()> {
                Ok(())
            }
            fn len(&self) -> io::Result<u64> {
                Ok(0)
            }
            fn try_lock(&mut self) -> io::Result<bool> {
                Ok(false)
            }
        }

        let mut file = TimedFile {
            inner: Failing,
            name: "f".to_owned(),
            ledger: Ledger::default(),
        };
        assert!(file.sync_soon().is_err());
        assert!(file.check_sync().is_err());
    }
}
