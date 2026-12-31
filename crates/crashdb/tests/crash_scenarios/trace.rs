use std::io;
use std::sync::{Arc, Mutex, MutexGuard};

use crashdb::disk::{Disk, DiskFile};
use crashdb::format::PAGE_SIZE;
use crashdb::mark::MARK_FILE;
use crashdb::sim::{Fault, SimDisk, SimFile};
use crashdb::store::DATA_FILE;
use crashdb::wal::WAL_FILE;

const FIRST_TREE_OFFSET: u64 = 8_192;
const _: () = assert!(PAGE_SIZE == 4_096);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum CrashMoment {
    CreateDatabase,
    ChangesInMemory,
    JournalWriteOrFsync,
    AfterFsyncBeforeAnswer,
    AfterAnswerBeforeMark,
    HalfwayThroughMark,
    CheckpointWritingPages,
    CheckpointSuperblock,
    CheckpointBeforeOrDuringJournalTruncate,
    DuringRecovery,
}

impl CrashMoment {
    pub(crate) const ALL: [Self; 10] = [
        Self::CreateDatabase,
        Self::ChangesInMemory,
        Self::JournalWriteOrFsync,
        Self::AfterFsyncBeforeAnswer,
        Self::AfterAnswerBeforeMark,
        Self::HalfwayThroughMark,
        Self::CheckpointWritingPages,
        Self::CheckpointSuperblock,
        Self::CheckpointBeforeOrDuringJournalTruncate,
        Self::DuringRecovery,
    ];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::CreateDatabase => "creating a new database",
            Self::ChangesInMemory => "changes still in memory",
            Self::JournalWriteOrFsync => "during journal write or before fsync ends",
            Self::AfterFsyncBeforeAnswer => "after fsync, before the answer",
            Self::AfterAnswerBeforeMark => "after the answer, before the mark",
            Self::HalfwayThroughMark => "halfway through writing the mark",
            Self::CheckpointWritingPages => "checkpoint: writing pages",
            Self::CheckpointSuperblock => "checkpoint: halfway through the superblock",
            Self::CheckpointBeforeOrDuringJournalTruncate => {
                "checkpoint: before or during journal truncation"
            }
            Self::DuringRecovery => "during recovery",
        }
    }

    pub(crate) fn from_index(index: u64) -> Self {
        let slot = usize::try_from(index % 10).unwrap_or(0);
        Self::ALL.get(slot).copied().unwrap_or(Self::CreateDatabase)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    Idle,
    Create,
    Commit,
    Checkpoint,
    Recovery,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpKind {
    Create,
    Open,
    Read,
    Write { offset: u64, len: u64 },
    Sync,
    SyncSoon,
    SetLen(u64),
    Len,
    TryLock,
}

#[derive(Debug, Clone, Copy)]
struct Target {
    moment: CrashMoment,
    skip: usize,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Hit {
    pub(crate) moment: CrashMoment,
    pub(crate) op_index: u64,
    pub(crate) in_flight_synced: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum CheckpointStage {
    #[default]
    None,
    InProgress,
    SuperblockWritten,
    SuperblockSynced,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum MarkSyncState {
    #[default]
    Idle,
    Pending,
    Synced,
}

#[derive(Debug, Default)]
struct TraceState {
    phase: Option<Phase>,
    target: Option<Target>,
    seen: usize,
    hit: Option<Hit>,
    checkpoint: CheckpointStage,
    mark_sync: MarkSyncState,
    wal_synced_in_commit: bool,
}

impl TraceState {
    fn reset_phase(&mut self, phase: Phase) {
        self.phase = Some(phase);
        self.checkpoint = if phase == Phase::Checkpoint {
            CheckpointStage::InProgress
        } else {
            CheckpointStage::None
        };
        self.wal_synced_in_commit = false;
    }

    fn classify_before(&mut self, file: &str, op: OpKind) -> Option<CrashMoment> {
        let phase = self.phase?;
        match phase {
            Phase::Idle => None,
            Phase::Create => Some(CrashMoment::CreateDatabase),
            Phase::Recovery => Some(CrashMoment::DuringRecovery),
            Phase::Commit | Phase::Checkpoint => self.classify_write_path(phase, file, op),
        }
    }

    fn classify_write_path(&mut self, phase: Phase, file: &str, op: OpKind) -> Option<CrashMoment> {
        if file == DATA_FILE {
            return match op {
                OpKind::Write { offset, .. } => {
                    if offset >= FIRST_TREE_OFFSET {
                        self.checkpoint = CheckpointStage::InProgress;
                        Some(CrashMoment::CheckpointWritingPages)
                    } else {
                        self.checkpoint = CheckpointStage::SuperblockWritten;
                        Some(CrashMoment::CheckpointSuperblock)
                    }
                }
                OpKind::Sync => match self.checkpoint {
                    CheckpointStage::SuperblockWritten => Some(CrashMoment::CheckpointSuperblock),
                    CheckpointStage::InProgress | CheckpointStage::SuperblockSynced => {
                        Some(CrashMoment::CheckpointWritingPages)
                    }
                    CheckpointStage::None => Some(CrashMoment::ChangesInMemory),
                },
                _ => match self.checkpoint {
                    CheckpointStage::SuperblockSynced => {
                        Some(CrashMoment::CheckpointBeforeOrDuringJournalTruncate)
                    }
                    CheckpointStage::InProgress | CheckpointStage::SuperblockWritten => {
                        Some(CrashMoment::CheckpointWritingPages)
                    }
                    CheckpointStage::None => Some(CrashMoment::ChangesInMemory),
                },
            };
        }
        if file == WAL_FILE {
            return match op {
                OpKind::SetLen(0) => Some(CrashMoment::CheckpointBeforeOrDuringJournalTruncate),
                OpKind::Write { len, .. } if len > 0 => {
                    self.checkpoint = CheckpointStage::None;
                    Some(CrashMoment::JournalWriteOrFsync)
                }
                OpKind::Sync => {
                    if self.checkpoint == CheckpointStage::SuperblockSynced {
                        Some(CrashMoment::CheckpointBeforeOrDuringJournalTruncate)
                    } else {
                        Some(CrashMoment::JournalWriteOrFsync)
                    }
                }
                _ => {
                    if self.checkpoint == CheckpointStage::SuperblockSynced {
                        Some(CrashMoment::CheckpointBeforeOrDuringJournalTruncate)
                    } else if phase == Phase::Commit {
                        Some(CrashMoment::ChangesInMemory)
                    } else {
                        None
                    }
                }
            };
        }
        if file == MARK_FILE {
            let superblock_synced = self.checkpoint == CheckpointStage::SuperblockSynced;
            return match op {
                OpKind::Write { .. } => {
                    if superblock_synced
                        && self.target.is_some_and(|t| {
                            t.moment == CrashMoment::CheckpointBeforeOrDuringJournalTruncate
                        })
                    {
                        Some(CrashMoment::CheckpointBeforeOrDuringJournalTruncate)
                    } else {
                        Some(CrashMoment::HalfwayThroughMark)
                    }
                }
                OpKind::Sync => {
                    if superblock_synced {
                        Some(CrashMoment::CheckpointBeforeOrDuringJournalTruncate)
                    } else {
                        Some(CrashMoment::HalfwayThroughMark)
                    }
                }
                OpKind::SyncSoon => Some(CrashMoment::AfterFsyncBeforeAnswer),
                _ => None,
            };
        }
        None
    }

    fn record_after_ok(&mut self, file: &str, op: OpKind) -> bool {
        if file == DATA_FILE
            && matches!(op, OpKind::Sync)
            && self.checkpoint == CheckpointStage::SuperblockWritten
        {
            self.checkpoint = CheckpointStage::SuperblockSynced;
        }
        if file == MARK_FILE {
            match op {
                OpKind::SyncSoon => self.mark_sync = MarkSyncState::Pending,
                OpKind::Sync => self.mark_sync = MarkSyncState::Synced,
                _ => {}
            }
        }
        if file == WAL_FILE
            && matches!(op, OpKind::Sync)
            && self.checkpoint != CheckpointStage::SuperblockSynced
        {
            self.wal_synced_in_commit = true;
            return true;
        }
        false
    }

    fn should_trigger_before(&mut self, moment: Option<CrashMoment>) -> bool {
        let (Some(target), Some(moment)) = (self.target, moment) else {
            return false;
        };
        if moment != target.moment || self.hit.is_some() {
            return false;
        }
        if self.seen == target.skip {
            true
        } else {
            self.seen = self.seen.saturating_add(1);
            false
        }
    }

    fn should_trigger_after_wal_sync(&mut self) -> bool {
        let Some(target) = self.target else {
            return false;
        };
        if target.moment != CrashMoment::AfterFsyncBeforeAnswer || self.hit.is_some() {
            return false;
        }
        if self.seen == target.skip {
            true
        } else {
            self.seen = self.seen.saturating_add(1);
            false
        }
    }
}

#[derive(Clone)]
pub(crate) struct TracingDisk {
    inner: SimDisk,
    state: Arc<Mutex<TraceState>>,
}

impl TracingDisk {
    pub(crate) fn new(inner: SimDisk) -> Self {
        Self {
            inner,
            state: Arc::new(Mutex::new(TraceState::default())),
        }
    }

    fn lock(&self) -> io::Result<MutexGuard<'_, TraceState>> {
        self.state
            .lock()
            .map_err(|err| io::Error::other(err.to_string()))
    }

    pub(crate) fn set_phase(&self, phase: Phase) -> io::Result<()> {
        self.lock()?.reset_phase(phase);
        Ok(())
    }

    pub(crate) fn arm(&self, moment: CrashMoment, skip: usize) -> io::Result<()> {
        let mut state = self.lock()?;
        state.target = Some(Target { moment, skip });
        state.seen = 0;
        state.hit = None;
        Ok(())
    }

    pub(crate) fn disarm(&self) -> io::Result<()> {
        let mut state = self.lock()?;
        state.target = None;
        state.seen = 0;
        Ok(())
    }

    pub(crate) fn take_hit(&self) -> io::Result<Option<Hit>> {
        Ok(self.lock()?.hit.take())
    }

    pub(crate) fn mark_sync_pending(&self) -> io::Result<bool> {
        let state = self.lock()?;
        Ok(state.mark_sync == MarkSyncState::Pending)
    }

    pub(crate) fn operations(&self) -> io::Result<u64> {
        self.inner.operations()
    }

    pub(crate) fn crash_after(&self, operations: u64) -> io::Result<()> {
        let at = self.inner.operations()?.saturating_add(operations);
        self.inner.inject(at, Fault::Crash)
    }

    pub(crate) fn run_into_pending_crash(&self) -> io::Result<()> {
        while !self.inner.is_crashed()? {
            match self.inner.open(WAL_FILE) {
                Ok(_) => {}
                Err(err) if self.inner.is_crashed()? => drop(err),
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }

    pub(crate) fn crash(&self) -> io::Result<()> {
        self.inner.crash()
    }

    fn before_op(&self, file: &str, op: OpKind) -> io::Result<()> {
        let (trigger, moment, intercept_before_wal, in_flight_synced) = {
            let mut state = self.lock()?;
            let moment = state.classify_before(file, op);
            let intercept = state
                .target
                .is_some_and(|t| t.moment == CrashMoment::ChangesInMemory)
                && state.hit.is_none()
                && file == WAL_FILE
                && matches!(op, OpKind::Write { .. });
            let trigger = !intercept && state.should_trigger_before(moment);
            (trigger, moment, intercept, state.wal_synced_in_commit)
        };
        if intercept_before_wal {
            let op_index = self.inner.operations()?;
            self.inner.crash()?;
            self.lock()?.hit = Some(Hit {
                moment: CrashMoment::ChangesInMemory,
                op_index,
                in_flight_synced: false,
            });
            return Err(io::Error::other("simulated crash before journal write"));
        }
        if trigger && let Some(moment) = moment {
            let next_op = self.inner.operations()?.saturating_add(1);
            self.inner.inject(next_op, Fault::Crash)?;
            self.lock()?.hit = Some(Hit {
                moment,
                op_index: next_op,
                in_flight_synced,
            });
        }
        Ok(())
    }

    fn after_ok(&self, file: &str, op: OpKind) -> io::Result<()> {
        let trigger = {
            let mut state = self.lock()?;
            if state.record_after_ok(file, op) {
                state.should_trigger_after_wal_sync()
            } else {
                false
            }
        };
        if trigger {
            let op_index = self.inner.operations()?;
            self.inner.crash()?;
            self.lock()?.hit = Some(Hit {
                moment: CrashMoment::AfterFsyncBeforeAnswer,
                op_index,
                in_flight_synced: true,
            });
            return Err(io::Error::other("simulated crash after fsync"));
        }
        Ok(())
    }

    pub(crate) fn restart(&self) -> io::Result<Self> {
        if !self.inner.is_crashed()? {
            self.inner.crash()?;
        }
        Ok(Self::new(self.inner.restart()?))
    }
}

impl Disk for TracingDisk {
    type File = TracingFile;

    fn create(&self, name: &str) -> io::Result<Self::File> {
        self.before_op(name, OpKind::Create)?;
        let inner = self.inner.create(name)?;
        self.after_ok(name, OpKind::Create)?;
        Ok(TracingFile {
            disk: self.clone(),
            name: name.to_owned(),
            inner,
        })
    }

    fn open(&self, name: &str) -> io::Result<Self::File> {
        self.before_op(name, OpKind::Open)?;
        let inner = self.inner.open(name)?;
        self.after_ok(name, OpKind::Open)?;
        Ok(TracingFile {
            disk: self.clone(),
            name: name.to_owned(),
            inner,
        })
    }
}

pub(crate) struct TracingFile {
    disk: TracingDisk,
    name: String,
    inner: SimFile,
}

impl DiskFile for TracingFile {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.disk.before_op(&self.name, OpKind::Read)?;
        let read = self.inner.read_at(offset, buf)?;
        self.disk.after_ok(&self.name, OpKind::Read)?;
        Ok(read)
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<()> {
        let len = u64::try_from(buf.len()).map_err(io::Error::other)?;
        self.disk
            .before_op(&self.name, OpKind::Write { offset, len })?;
        self.inner.write_at(offset, buf)?;
        self.disk
            .after_ok(&self.name, OpKind::Write { offset, len })
    }

    fn sync(&mut self) -> io::Result<()> {
        self.disk.before_op(&self.name, OpKind::Sync)?;
        self.inner.sync()?;
        self.disk.after_ok(&self.name, OpKind::Sync)
    }

    fn sync_soon(&mut self) -> io::Result<()> {
        self.disk.before_op(&self.name, OpKind::SyncSoon)?;
        self.inner.sync_soon()?;
        self.disk.after_ok(&self.name, OpKind::SyncSoon)
    }

    fn check_sync(&self) -> io::Result<()> {
        self.inner.check_sync()
    }

    fn set_len(&mut self, len: u64) -> io::Result<()> {
        self.disk.before_op(&self.name, OpKind::SetLen(len))?;
        self.inner.set_len(len)?;
        self.disk.after_ok(&self.name, OpKind::SetLen(len))
    }

    fn len(&self) -> io::Result<u64> {
        self.disk.before_op(&self.name, OpKind::Len)?;
        let len = self.inner.len()?;
        self.disk.after_ok(&self.name, OpKind::Len)?;
        Ok(len)
    }

    fn try_lock(&mut self) -> io::Result<bool> {
        self.disk.before_op(&self.name, OpKind::TryLock)?;
        let locked = self.inner.try_lock()?;
        self.disk.after_ok(&self.name, OpKind::TryLock)?;
        Ok(locked)
    }
}
