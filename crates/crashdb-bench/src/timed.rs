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
