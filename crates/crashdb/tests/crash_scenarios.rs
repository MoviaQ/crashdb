use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt;
use std::io::{self, ErrorKind};
use std::sync::{Arc, Mutex, MutexGuard};

use crashdb::db::{Condition, Database, DbError, Options, Transaction};
use crashdb::disk::{Disk, DiskFile};
use crashdb::format::{PAGE_SIZE, Settings, Superblock};
use crashdb::history::{self, HistoryAnswer, HistoryEntry};
use crashdb::mark::{MARK_FILE, MarkProblem, SLOT_OFFSETS};
use crashdb::sim::{Fault, SimDisk, SimFile};
use crashdb::store::{DATA_FILE, StoreError};
use crashdb::wal::{MAX_GOAL_CHARS, RecordBody, WAL_FILE, decode_record};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;
type KvMap = BTreeMap<Vec<u8>, Vec<u8>>;

const DEFAULT_CRASH_SCENARIOS: u64 = 1_000;
const DEFAULT_CORRUPTION_SCENARIOS: u64 = 200;
const MARK_SLOT_LEN: u64 = 20;
const PAGE_BYTES: u64 = 4_096;
const FIRST_TREE_OFFSET: u64 = 8_192;
const _: () = assert!(PAGE_SIZE == 4_096);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum CrashMoment {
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
    const ALL: [Self; 10] = [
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

    const fn label(self) -> &'static str {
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

    fn from_index(index: u64) -> Self {
        let slot = usize::try_from(index % 10).unwrap_or(0);
        Self::ALL.get(slot).copied().unwrap_or(Self::CreateDatabase)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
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
struct Hit {
    moment: CrashMoment,
    op_index: u64,
    in_flight_synced: bool,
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
struct TracingDisk {
    inner: SimDisk,
    state: Arc<Mutex<TraceState>>,
}

impl TracingDisk {
    fn new(inner: SimDisk) -> Self {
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

    fn set_phase(&self, phase: Phase) -> io::Result<()> {
        self.lock()?.reset_phase(phase);
        Ok(())
    }

    fn arm(&self, moment: CrashMoment, skip: usize) -> io::Result<()> {
        let mut state = self.lock()?;
        state.target = Some(Target { moment, skip });
        state.seen = 0;
        state.hit = None;
        Ok(())
    }

    fn disarm(&self) -> io::Result<()> {
        let mut state = self.lock()?;
        state.target = None;
        state.seen = 0;
        Ok(())
    }

    fn take_hit(&self) -> io::Result<Option<Hit>> {
        Ok(self.lock()?.hit.take())
    }

    fn mark_sync_pending(&self) -> io::Result<bool> {
        let state = self.lock()?;
        Ok(state.mark_sync == MarkSyncState::Pending)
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

    fn restart(&self) -> io::Result<Self> {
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

struct TracingFile {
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

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    #[expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        reason = "usize fits in u64 (checked by assertion) and remainder does not exceed max"
    )]
    fn up_to(&mut self, max: usize) -> usize {
        const { assert!(usize::BITS <= u64::BITS) };
        let drawn = self.next_u64();
        let choices = (max as u64).checked_add(1);
        choices
            .and_then(|choices| drawn.checked_rem(choices))
            .unwrap_or(drawn) as usize
    }

    fn range(&mut self, min: usize, max: usize) -> usize {
        min.saturating_add(self.up_to(max.saturating_sub(min)))
    }

    fn coin(&mut self) -> bool {
        self.up_to(1) == 1
    }
}

#[derive(Debug, Clone)]
struct PlannedChange {
    key: Vec<u8>,
    value: Option<Vec<u8>>,
}

#[derive(Debug, Clone)]
struct PlannedTx {
    goal: String,
    changes: Vec<PlannedChange>,
}

#[derive(Debug, Clone)]
struct HistoryRecord {
    tx_id: u64,
    goal: String,
    keys: Vec<Vec<u8>>,
}

#[derive(Debug, Clone)]
struct Model {
    settings: Settings,
    data: KvMap,
    history: Vec<HistoryRecord>,
    next_tx_id: u64,
    touched_keys: BTreeSet<Vec<u8>>,
}

impl Model {
    fn new(settings: Settings) -> Self {
        Self {
            settings,
            data: KvMap::new(),
            history: Vec::new(),
            next_tx_id: 1,
            touched_keys: BTreeSet::new(),
        }
    }

    fn apply(&mut self, tx: &PlannedTx) -> u64 {
        let tx_id = self.next_tx_id;
        self.next_tx_id = self.next_tx_id.saturating_add(1);
        let mut keys = Vec::with_capacity(tx.changes.len());
        for change in &tx.changes {
            let _new = self.touched_keys.insert(change.key.clone());
            keys.push(change.key.clone());
            match &change.value {
                Some(value) => {
                    let _old = self.data.insert(change.key.clone(), value.clone());
                }
                None => {
                    let _old = self.data.remove(&change.key);
                }
            }
        }
        let limit = self.settings.history_len;
        if limit != 0 {
            if !tx.goal.is_empty() || !keys.is_empty() {
                self.history.push(HistoryRecord {
                    tx_id,
                    goal: tx.goal.clone(),
                    keys,
                });
            }
            if limit != u64::MAX
                && let Some(old_tx) = tx_id.checked_sub(limit)
                && old_tx != 0
            {
                self.history.retain(|record| record.tx_id != old_tx);
            }
        }
        tx_id
    }

    fn with_applied(&self, tx: &PlannedTx) -> Self {
        let mut next = self.clone();
        let _tx_id = next.apply(tx);
        next
    }
}

fn random_settings(rng: &mut Rng) -> Settings {
    let require_goal = rng.coin();
    let history_len = match rng.up_to(7) {
        0 => 0,
        1 => 1,
        2 => 2,
        3 => 3,
        4 => 5,
        5 => 8,
        6 => 100_000,
        _ => u64::MAX,
    };
    Settings {
        require_goal,
        history_len,
    }
}

fn random_options(rng: &mut Rng) -> Options {
    let cache_frames = match rng.up_to(5) {
        0 => 1,
        1 => 2,
        2 => 3,
        3 => 4,
        4 => 8,
        _ => 16,
    };
    let checkpoint_bytes = match rng.up_to(4) {
        0 => 180,
        1 => 350,
        2 => 650,
        3 => 1_200,
        _ => 2_400,
    };
    Options {
        cache_frames,
        checkpoint_bytes,
    }
}

fn random_key(rng: &mut Rng) -> Vec<u8> {
    match rng.up_to(5) {
        0..=3 => format!("k/{:02}", rng.up_to(11)).into_bytes(),
        4 => format!("prefix/shared/item/{:02}", rng.up_to(5)).into_bytes(),
        _ => format!("p/{:02}", rng.up_to(3)).into_bytes(),
    }
}

fn random_value(rng: &mut Rng) -> Vec<u8> {
    let len = match rng.up_to(5) {
        0 => 0,
        1 => rng.range(1, 16),
        2 => rng.range(16, 96),
        3 => rng.range(96, 256),
        4 => rng.range(256, 600),
        _ => rng.range(600, 1_024),
    };
    let fill = u8::try_from(rng.range(0, 255)).unwrap_or(0);
    (0..len)
        .map(|i| fill.wrapping_add(u8::try_from(i % 251).unwrap_or(0)))
        .collect()
}

fn random_goal(rng: &mut Rng, require_goal: bool) -> String {
    if !require_goal && rng.up_to(3) == 0 {
        return String::new();
    }
    match rng.up_to(4) {
        0 => format!("goal-{}", rng.next_u64() % 10_000),
        1 => "holiday discount for item".to_owned(),
        2 => "zmiana ceny 🦀🔥".to_owned(),
        3 => "g".repeat(rng.range(1, 80)),
        _ => "é".repeat(rng.range(1, MAX_GOAL_CHARS.min(120))),
    }
}

fn build_transaction(
    rng: &mut Rng,
    model: &Model,
    allow_failing_condition: bool,
    force_condition: bool,
) -> (Transaction, PlannedTx, bool) {
    let goal = random_goal(rng, model.settings.require_goal);
    let mut tx = Transaction::new(goal.clone());
    let change_count = if force_condition {
        rng.range(1, 5)
    } else {
        rng.range(0, 6)
    };
    let mut used = BTreeSet::new();
    let mut changes = Vec::new();
    let mut expected_fail = false;

    for idx in 0..change_count {
        let key = random_key(rng);
        if !used.insert(key.clone()) {
            continue;
        }
        let existing = model.data.get(&key);
        let is_delete = existing.is_some() && rng.up_to(3) == 0;
        let use_condition = (force_condition && idx == 0) || rng.up_to(3) == 0;
        let should_fail = use_condition && allow_failing_condition && rng.up_to(3) == 0;
        let value = (!is_delete).then(|| random_value(rng));
        let condition = if use_condition {
            let cond = if should_fail {
                expected_fail = true;
                match existing {
                    Some(_) => Condition::Absent,
                    None => Condition::Value(b"not-there".to_vec()),
                }
            } else {
                match existing {
                    Some(current) => Condition::Value(current.clone()),
                    None => Condition::Absent,
                }
            };
            Some(cond)
        } else {
            None
        };
        match (&value, condition) {
            (Some(val), Some(cond)) => tx.put_if(key.clone(), val.clone(), cond),
            (Some(val), None) => tx.put(key.clone(), val.clone()),
            (None, Some(cond)) => tx.delete_if(key.clone(), cond),
            (None, None) => tx.delete(key.clone()),
        }
        changes.push(PlannedChange { key, value });
    }
    (tx, PlannedTx { goal, changes }, expected_fail)
}

#[derive(Debug)]
struct ActualHistory {
    tx_id: u64,
    commit_time: u64,
    goal: Option<String>,
    keys: Vec<Vec<u8>>,
}

fn read_user_data<F: DiskFile>(db: &mut Database<F>) -> TestResult<KvMap> {
    let mut data = KvMap::new();
    for entry in db.scan(..)? {
        let (key, value) = entry?;
        if !history::is_reserved_key(&key) {
            let _old = data.insert(key, value);
        }
    }
    Ok(data)
}

fn read_history<F: DiskFile>(db: &mut Database<F>) -> TestResult<Vec<ActualHistory>> {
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
            .ok_or("history key missing slash")?;
        let tx_part = rest.get(..slash).ok_or("missing tx id")?;
        let idx_part = rest.get(slash.saturating_add(1)..).ok_or("missing index")?;
        if tx_part.len() != 20 || idx_part.len() != 4 {
            return Err(format!("malformed history key {}", String::from_utf8_lossy(&key)).into());
        }
        let tx_id = std::str::from_utf8(tx_part)?.parse::<u64>()?;
        let index = std::str::from_utf8(idx_part)?.parse::<u32>()?;
        let old = grouped.entry(tx_id).or_default().insert(index, value);
        if old.is_some() {
            return Err("duplicate history key".into());
        }
    }

    let mut out = Vec::with_capacity(grouped.len());
    let mut prev_time = 0_u64;
    for (tx_id, entries) in grouped {
        let (goal, commit_time, header_count) = match entries.get(&0) {
            Some(bytes) => {
                let header = HistoryEntry::decode_value(tx_id, bytes)?;
                if header.commit_time < prev_time {
                    return Err("history commit_time moved backwards".into());
                }
                prev_time = header.commit_time;
                (Some(header.goal), header.commit_time, 1_usize)
            }
            None => (None, 0, 0_usize),
        };
        let mut keys = Vec::new();
        let mut index = 1_u32;
        while let Some(key) = entries.get(&index) {
            keys.push(key.clone());
            index = index.checked_add(1).ok_or("history index overflow")?;
        }
        if entries.len() != keys.len().saturating_add(header_count) {
            return Err(format!("non-contiguous history entries for tx {tx_id}").into());
        }
        out.push(ActualHistory {
            tx_id,
            commit_time,
            goal,
            keys,
        });
    }
    Ok(out)
}

fn history_matches(actual: &[ActualHistory], expected: &[HistoryRecord]) -> bool {
    if actual.len() != expected.len() {
        return false;
    }
    actual.iter().zip(expected).all(|(seen, exp)| {
        let expected_goal = (!exp.goal.is_empty()).then_some(exp.goal.as_str());
        seen.tx_id == exp.tx_id
            && seen.goal.as_deref() == expected_goal
            && seen.keys == exp.keys
            && (expected_goal.is_none() || seen.commit_time > 0)
    })
}

fn verify_history_queries<F: DiskFile>(
    db: &mut Database<F>,
    actual: &[ActualHistory],
    model: &Model,
) -> TestResult {
    let mut latest: BTreeMap<&[u8], usize> = BTreeMap::new();
    for (idx, record) in model.history.iter().enumerate() {
        for key in &record.keys {
            let _old = latest.insert(key.as_slice(), idx);
        }
    }
    let mut query_keys: Vec<&[u8]> = model.touched_keys.iter().map(Vec::as_slice).collect();
    query_keys.push(b"never/touched");
    for key in query_keys {
        let answer = db.history(key)?;
        match latest.get(key).copied() {
            Some(idx) => {
                let expected = model.history.get(idx).ok_or("missing expected history")?;
                let seen = actual.get(idx).ok_or("missing actual history")?;
                if expected.goal.is_empty() {
                    if answer != HistoryAnswer::NotFound {
                        return Err(format!(
                            "expected NotFound for goal-less key {:?}, got {answer:?}",
                            String::from_utf8_lossy(key)
                        )
                        .into());
                    }
                } else {
                    match answer {
                        HistoryAnswer::Found(entry) => {
                            if entry.tx_id != seen.tx_id
                                || entry.commit_time != seen.commit_time
                                || entry.goal != expected.goal
                            {
                                return Err(format!(
                                    "history mismatch for {:?}",
                                    String::from_utf8_lossy(key)
                                )
                                .into());
                            }
                        }
                        HistoryAnswer::NotFound => {
                            return Err(format!(
                                "missing history for {:?}",
                                String::from_utf8_lossy(key)
                            )
                            .into());
                        }
                    }
                }
            }
            None => {
                if answer != HistoryAnswer::NotFound {
                    return Err(format!(
                        "unexpected history for {:?}: {answer:?}",
                        String::from_utf8_lossy(key)
                    )
                    .into());
                }
            }
        }
    }
    Ok(())
}

fn verify_exact_model<F: DiskFile>(
    db: &mut Database<F>,
    model: &Model,
    context: &str,
) -> TestResult {
    db.check()
        .map_err(|err| format!("{context}: check failed: {err}"))?;
    let expected_tx = model.next_tx_id.saturating_sub(1);
    let actual_tx = db.superblock().checkpoint_tx_id;
    if actual_tx != expected_tx {
        return Err(format!(
            "{context}: tx id mismatch (actual {actual_tx}, expected {expected_tx})"
        )
        .into());
    }
    let data = read_user_data(db)?;
    if data != model.data {
        return Err(format!(
            "{context}: data mismatch (actual {} keys, expected {} keys)",
            data.len(),
            model.data.len()
        )
        .into());
    }
    let history = read_history(db)?;
    if !history_matches(&history, &model.history) {
        return Err(format!(
            "{context}: history mismatch (actual {history:?}, expected {:?})",
            model.history
        )
        .into());
    }
    verify_history_queries(db, &history, model).map_err(|err| format!("{context}: {err}").into())
}

fn verify_crash_state<F: DiskFile>(
    db: &mut Database<F>,
    before: &Model,
    after: Option<&Model>,
    context: &str,
) -> TestResult<Model> {
    db.check()
        .map_err(|err| format!("{context}: check failed: {err}"))?;
    let data = read_user_data(db)?;
    let history = read_history(db)?;
    let recovered_tx = db.superblock().checkpoint_tx_id;
    let matches_before = data == before.data
        && history_matches(&history, &before.history)
        && recovered_tx == before.next_tx_id.saturating_sub(1);
    if matches_before {
        verify_history_queries(db, &history, before).map_err(|err| format!("{context}: {err}"))?;
        return Ok(before.clone());
    }
    if let Some(after) = after
        && data == after.data
        && history_matches(&history, &after.history)
        && recovered_tx == after.next_tx_id.saturating_sub(1)
    {
        verify_history_queries(db, &history, after).map_err(|err| format!("{context}: {err}"))?;
        return Ok(after.clone());
    }
    Err(format!(
        "{context}: state matches neither confirmed (tx<{}) nor in-flight (recovered tx={recovered_tx})",
        before.next_tx_id
    )
    .into())
}

#[derive(Debug, Default)]
struct CrashReport {
    scenarios: u64,
    seeds: Vec<u64>,
    hits: BTreeMap<CrashMoment, u64>,
    multi_crashes: u64,
    mark_warnings: u64,
}

fn format_seeds(seeds: &[u64]) -> String {
    match (seeds.first(), seeds.last()) {
        (Some(first), Some(_)) if seeds.len() == 1 => format!("seed {first}"),
        (Some(first), Some(last)) => format!("seeds {first}..={last}"),
        _ => "no seeds".to_owned(),
    }
}

impl CrashReport {
    fn record_hit(&mut self, moment: CrashMoment) {
        let entry = self.hits.entry(moment).or_insert(0);
        *entry = entry.saturating_add(1);
    }
}

impl fmt::Display for CrashReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "crash report: {} scenarios ({}), {} multi-crash startups, {} mark warnings, 0 errors",
            self.scenarios,
            format_seeds(&self.seeds),
            self.multi_crashes,
            self.mark_warnings
        )?;
        for moment in CrashMoment::ALL {
            let count = self.hits.get(&moment).copied().unwrap_or(0);
            writeln!(f, "  - {:52} {count}", moment.label())?;
        }
        Ok(())
    }
}

fn run_create_scenario(seed: u64, rng: &mut Rng, report: &mut CrashReport) -> TestResult {
    let settings = random_settings(rng);
    let options = random_options(rng);
    let disk = TracingDisk::new(SimDisk::new(seed));
    let skip = rng.up_to(11);
    disk.set_phase(Phase::Create)?;
    disk.arm(CrashMoment::CreateDatabase, skip)?;
    let _outcome = Database::create_with(&disk, settings, options);
    let hit = disk.take_hit()?;
    if hit.is_none() {
        let fallback = TracingDisk::new(SimDisk::new(seed));
        fallback.set_phase(Phase::Create)?;
        fallback.arm(CrashMoment::CreateDatabase, 0)?;
        let _outcome = Database::create_with(&fallback, settings, options);
        let fallback_hit = fallback.take_hit()?.ok_or("create crash did not trigger")?;
        return verify_created_after_crash(
            seed,
            &fallback,
            settings,
            options,
            fallback_hit,
            report,
        );
    }
    if let Some(hit) = hit {
        verify_created_after_crash(seed, &disk, settings, options, hit, report)?;
    }
    Ok(())
}

fn verify_created_after_crash(
    seed: u64,
    disk: &TracingDisk,
    settings: Settings,
    options: Options,
    hit: Hit,
    report: &mut CrashReport,
) -> TestResult {
    let ctx = format!("seed {seed}, {:?} op {}", hit.moment, hit.op_index);
    report.record_hit(hit.moment);
    let disk = disk.restart()?;
    disk.set_phase(Phase::Idle)?;
    let empty = Model::new(settings);
    let mut db = match Database::open_with(&disk, options) {
        Ok(db) => db,
        Err(DbError::Store(StoreError::Unfinished)) => {
            Database::create_with(&disk, settings, options)
                .map_err(|err| format!("{ctx}: retry create after Unfinished failed: {err}"))?
        }
        Err(DbError::Io(err) | DbError::Store(StoreError::Io(err)))
            if err.kind() == ErrorKind::NotFound =>
        {
            Database::create_with(&disk, settings, options)
                .map_err(|err| format!("{ctx}: retry create after NotFound failed: {err}"))?
        }
        Err(err) => return Err(format!("{ctx}: unexpected open error: {err}").into()),
    };
    verify_exact_model(&mut db, &empty, &ctx)?;
    let mut tx = Transaction::new("after create recovery");
    tx.put("first", "ok");
    let tx_id = db.commit(&tx)?;
    if tx_id != 1 {
        return Err(format!("{ctx}: expected tx_id 1 after create, got {tx_id}").into());
    }
    Ok(())
}

fn commit_tx(
    db: &mut Database<TracingFile>,
    disk: &TracingDisk,
    rng: &mut Rng,
    model: &mut Model,
    force_condition: bool,
) -> TestResult {
    let (tx, planned, expected_fail) = build_transaction(rng, model, true, force_condition);
    disk.set_phase(Phase::Commit)?;
    let result = db.commit(&tx);
    if expected_fail {
        if !matches!(result, Err(DbError::ConditionFailed { .. })) {
            return Err(format!("expected ConditionFailed, got {result:?}").into());
        }
        return Ok(());
    }
    let tx_id = result?;
    let expected_id = model.apply(&planned);
    if tx_id != expected_id {
        return Err(format!("expected tx_id {expected_id}, got {tx_id}").into());
    }
    Ok(())
}

fn trigger_checkpoint_crash(
    seed: u64,
    moment: CrashMoment,
    skip: usize,
    rng: &mut Rng,
    db: &mut Database<TracingFile>,
    disk: &TracingDisk,
    model: &mut Model,
) -> TestResult<Hit> {
    let (tx, planned, _) = build_transaction(rng, model, false, false);
    let checkpoint_tx_ok = db.commit(&tx)?;
    let expected_id = model.apply(&planned);
    if checkpoint_tx_ok != expected_id {
        return Err(
            format!("seed {seed}: expected tx {expected_id}, got {checkpoint_tx_ok}").into(),
        );
    }
    let mut tx_big = Transaction::new("grow tree for checkpoint");
    let mut planned_big = PlannedTx {
        goal: "grow tree for checkpoint".to_owned(),
        changes: Vec::new(),
    };
    let fill = u8::try_from(rng.range(1, 254)).unwrap_or(1);
    for i in 0..8_u32 {
        let key = format!("cp/{i:02}").into_bytes();
        let value = vec![fill.wrapping_add(u8::try_from(i).unwrap_or(0)); rng.range(128, 700)];
        tx_big.put(key.clone(), value.clone());
        planned_big.changes.push(PlannedChange {
            key,
            value: Some(value),
        });
    }
    let big_id = db.commit(&tx_big)?;
    let expected_big = model.apply(&planned_big);
    if big_id != expected_big {
        return Err(format!("seed {seed}: expected tx {expected_big}, got {big_id}").into());
    }
    disk.set_phase(Phase::Checkpoint)?;
    disk.arm(moment, skip)?;
    let _outcome = db.checkpoint();
    if let Some(hit) = disk.take_hit()? {
        return Ok(hit);
    }
    disk.set_phase(Phase::Checkpoint)?;
    disk.arm(moment, 0)?;
    let _outcome = db.checkpoint();
    disk.take_hit()?
        .ok_or_else(|| format!("seed {seed}: {moment:?} did not trigger").into())
}

fn trigger_recovery_crash(
    seed: u64,
    skip: usize,
    options: Options,
    disk: &TracingDisk,
) -> TestResult<(TracingDisk, Hit)> {
    let recovered_disk = disk.restart()?;
    recovered_disk.set_phase(Phase::Recovery)?;
    recovered_disk.arm(CrashMoment::DuringRecovery, skip)?;
    let _outcome = Database::open_with(&recovered_disk, options);
    if let Some(hit) = recovered_disk.take_hit()? {
        return Ok((recovered_disk, hit));
    }
    let retry_disk = recovered_disk.restart()?;
    retry_disk.set_phase(Phase::Recovery)?;
    retry_disk.arm(CrashMoment::DuringRecovery, 0)?;
    let _outcome = Database::open_with(&retry_disk, options);
    let hit = retry_disk
        .take_hit()?
        .ok_or_else(|| format!("seed {seed}: DuringRecovery did not trigger"))?;
    Ok((retry_disk, hit))
}

fn trigger_in_memory_crash(
    seed: u64,
    rng: &mut Rng,
    db: &mut Database<TracingFile>,
    disk: &TracingDisk,
    model: &Model,
) -> TestResult<(Model, Hit)> {
    let (tx, planned, _) = build_transaction(rng, model, false, true);
    let hit = if rng.coin() {
        let op_index = disk.inner.operations()?;
        disk.inner.crash()?;
        Hit {
            moment: CrashMoment::ChangesInMemory,
            op_index,
            in_flight_synced: false,
        }
    } else {
        disk.set_phase(Phase::Commit)?;
        disk.arm(CrashMoment::ChangesInMemory, 0)?;
        let _outcome = db.commit(&tx);
        disk.take_hit()?
            .ok_or_else(|| format!("seed {seed}: changes-in-memory crash did not trigger"))?
    };
    Ok((model.with_applied(&planned), hit))
}

fn trigger_after_answer_crash(
    seed: u64,
    rng: &mut Rng,
    db: &mut Database<TracingFile>,
    disk: &TracingDisk,
    model: &mut Model,
) -> TestResult<Hit> {
    let (tx, planned, _) = build_transaction(rng, model, false, false);
    disk.set_phase(Phase::Commit)?;
    disk.disarm()?;
    let tx_id = db.commit(&tx)?;
    let expected_id = model.apply(&planned);
    if tx_id != expected_id {
        return Err(format!("seed {seed}: expected tx {expected_id}, got {tx_id}").into());
    }
    if !disk.mark_sync_pending()? {
        return Err(format!("seed {seed}: mark sync was not pending after commit").into());
    }
    let op_index = disk.inner.operations()?;
    disk.inner.crash()?;
    Ok(Hit {
        moment: CrashMoment::AfterAnswerBeforeMark,
        op_index,
        in_flight_synced: false,
    })
}

fn run_single_crash_scenario(
    seed: u64,
    moment: CrashMoment,
    report: &mut CrashReport,
) -> TestResult {
    let mut rng = Rng(seed ^ 0xA5A5_5A5A_1234_5678);
    if moment == CrashMoment::CreateDatabase {
        return run_create_scenario(seed, &mut rng, report);
    }

    let settings = random_settings(&mut rng);
    let options = random_options(&mut rng);
    let disk = TracingDisk::new(SimDisk::new(seed));
    let mut model = Model::new(settings);
    let mut db = Database::create_with(&disk, settings, options)?;

    let warmup = rng.range(1, 6);
    for _ in 0..warmup {
        commit_tx(&mut db, &disk, &mut rng, &mut model, false)?;
    }

    let skip = match moment {
        CrashMoment::JournalWriteOrFsync | CrashMoment::CheckpointSuperblock => rng.up_to(1),
        CrashMoment::CheckpointWritingPages => rng.up_to(4),
        CrashMoment::CheckpointBeforeOrDuringJournalTruncate => rng.up_to(3),
        CrashMoment::DuringRecovery => rng.up_to(24),
        _ => 0,
    };

    let (active_disk, confirmed_before, in_flight_after, hit) = match moment {
        CrashMoment::ChangesInMemory => {
            let (after, hit) = trigger_in_memory_crash(seed, &mut rng, &mut db, &disk, &model)?;
            (disk, model, Some(after), hit)
        }
        CrashMoment::JournalWriteOrFsync
        | CrashMoment::AfterFsyncBeforeAnswer
        | CrashMoment::HalfwayThroughMark => {
            let (tx, planned, _) = build_transaction(&mut rng, &model, false, false);
            disk.set_phase(Phase::Commit)?;
            disk.arm(moment, skip)?;
            let _outcome = db.commit(&tx);
            let Some(hit) = disk.take_hit()? else {
                return Err(format!("seed {seed}: {moment:?} did not trigger").into());
            };
            let after = model.with_applied(&planned);
            (disk, model, Some(after), hit)
        }
        CrashMoment::AfterAnswerBeforeMark => {
            let hit = trigger_after_answer_crash(seed, &mut rng, &mut db, &disk, &mut model)?;
            (disk, model, None, hit)
        }
        CrashMoment::CheckpointWritingPages
        | CrashMoment::CheckpointSuperblock
        | CrashMoment::CheckpointBeforeOrDuringJournalTruncate => {
            let hit =
                trigger_checkpoint_crash(seed, moment, skip, &mut rng, &mut db, &disk, &mut model)?;
            (disk, model, None, hit)
        }
        CrashMoment::DuringRecovery => {
            let (tx, planned, _) = build_transaction(&mut rng, &model, false, false);
            disk.set_phase(Phase::Commit)?;
            disk.disarm()?;
            let _id = db.commit(&tx)?;
            let _expected = model.apply(&planned);
            drop(db);
            let (recovered_disk, hit) = trigger_recovery_crash(seed, skip, options, &disk)?;
            return finish_and_continue(
                seed,
                &recovered_disk,
                &mut rng,
                options,
                &model,
                None,
                hit,
                report,
            );
        }
        CrashMoment::CreateDatabase => {
            return Err("unreachable create moment".into());
        }
    };

    drop(db);
    finish_and_continue(
        seed,
        &active_disk,
        &mut rng,
        options,
        &confirmed_before,
        in_flight_after.as_ref(),
        hit,
        report,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "keeps crash verification state explicit without bundling throwaway context"
)]
fn finish_and_continue(
    seed: u64,
    disk: &TracingDisk,
    rng: &mut Rng,
    options: Options,
    before: &Model,
    after: Option<&Model>,
    hit: Hit,
    report: &mut CrashReport,
) -> TestResult {
    report.record_hit(hit.moment);
    let ctx = format!("seed {seed}, {:?} at op {}", hit.moment, hit.op_index);

    let disk = if hit.moment == CrashMoment::DuringRecovery && rng.coin() {
        let mid_disk = disk.restart()?;
        mid_disk.set_phase(Phase::Recovery)?;
        mid_disk.arm(CrashMoment::DuringRecovery, rng.up_to(2))?;
        if Database::open_with(&mid_disk, options).is_err() && mid_disk.take_hit()?.is_some() {
            report.multi_crashes = report.multi_crashes.saturating_add(1);
        }
        mid_disk.restart()?
    } else {
        disk.restart()?
    };

    disk.set_phase(Phase::Idle)?;
    disk.disarm()?;
    let mut db = Database::open_with(&disk, options)
        .map_err(|err| format!("{ctx}: open after crash failed: {err}"))?;
    if db.mark_problem().is_some() {
        report.mark_warnings = report.mark_warnings.saturating_add(1);
    }

    let mut current = match hit.moment {
        CrashMoment::ChangesInMemory
        | CrashMoment::CheckpointWritingPages
        | CrashMoment::CheckpointSuperblock
        | CrashMoment::CheckpointBeforeOrDuringJournalTruncate
        | CrashMoment::AfterAnswerBeforeMark
        | CrashMoment::DuringRecovery => {
            verify_exact_model(&mut db, before, &ctx)?;
            before.clone()
        }
        CrashMoment::AfterFsyncBeforeAnswer => {
            let expected = after.ok_or_else(|| format!("{ctx}: missing expected after state"))?;
            verify_exact_model(&mut db, expected, &ctx)?;
            expected.clone()
        }
        CrashMoment::HalfwayThroughMark => {
            let expected = if hit.in_flight_synced {
                after.ok_or_else(|| format!("{ctx}: missing expected after state"))?
            } else {
                before
            };
            verify_exact_model(&mut db, expected, &ctx)?;
            expected.clone()
        }
        CrashMoment::JournalWriteOrFsync => verify_crash_state(&mut db, before, after, &ctx)?,
        CrashMoment::CreateDatabase => {
            return Err("create scenario entered finish_and_continue".into());
        }
    };

    let follow_ups = rng.range(1, 4);
    for _ in 0..follow_ups {
        commit_tx(&mut db, &disk, rng, &mut current, false)?;
    }

    if rng.coin() {
        let (tx, planned, _) = build_transaction(rng, &current, false, false);
        let next = current.with_applied(&planned);
        disk.set_phase(Phase::Commit)?;
        disk.arm(CrashMoment::JournalWriteOrFsync, 0)?;
        let _outcome = db.commit(&tx);
        if disk.take_hit()?.is_some() {
            report.multi_crashes = report.multi_crashes.saturating_add(1);
        }
        drop(db);
        let disk = disk.restart()?;
        disk.set_phase(Phase::Idle)?;
        disk.disarm()?;
        let mut db = Database::open_with(&disk, options)
            .map_err(|err| format!("{ctx}: second reopen failed: {err}"))?;
        let recovered = verify_crash_state(&mut db, &current, Some(&next), &ctx)?;
        current = recovered;
        if db.mark_problem().is_some() {
            report.mark_warnings = report.mark_warnings.saturating_add(1);
        }
        drop(db);
        let mut reopened = Database::open_with(&disk, options)?;
        if reopened.mark_problem().is_some() {
            return Err(format!("{ctx}: mark problem persisted after repair").into());
        }
        verify_exact_model(&mut reopened, &current, &ctx)?;
    } else {
        db.checkpoint()?;
        drop(db);
        let mut reopened = Database::open_with(&disk, options)?;
        if reopened.mark_problem().is_some() {
            return Err(format!("{ctx}: mark problem persisted after checkpoint reopen").into());
        }
        verify_exact_model(&mut reopened, &current, &ctx)?;
    }
    Ok(())
}

fn env_u64(name: &str) -> TestResult<Option<u64>> {
    match std::env::var(name) {
        Ok(value) => {
            Ok(Some(value.trim().parse::<u64>().map_err(|err| {
                format!("invalid {name}={value:?}: {err}")
            })?))
        }
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(err) => Err(err.into()),
    }
}

#[test]
fn random_crash_scenarios() -> TestResult {
    let mut report = CrashReport::default();
    if let Some(seed) = env_u64("CRASHDB_SEED")? {
        let moment = CrashMoment::from_index(seed);
        report.seeds.push(seed);
        report.scenarios = 1;
        run_single_crash_scenario(seed, moment, &mut report)?;
        eprint!("{report}");
        return Ok(());
    }

    let total = env_u64("CRASHDB_SCENARIOS")?.unwrap_or(DEFAULT_CRASH_SCENARIOS);
    if total < DEFAULT_CRASH_SCENARIOS {
        return Err(
            format!("expected at least {DEFAULT_CRASH_SCENARIOS} scenarios, got {total}").into(),
        );
    }
    for seed in 0..total {
        let moment = CrashMoment::from_index(seed);
        report.seeds.push(seed);
        report.scenarios = report.scenarios.saturating_add(1);
        run_single_crash_scenario(seed, moment, &mut report)?;
    }
    for moment in CrashMoment::ALL {
        let count = report.hits.get(&moment).copied().unwrap_or(0);
        if count == 0 {
            return Err(format!("crash moment never occurred: {}", moment.label()).into());
        }
    }
    eprint!("{report}");
    Ok(())
}

fn read_file_bytes(disk: &SimDisk, name: &str) -> TestResult<Vec<u8>> {
    let file = disk.open(name)?;
    let mut bytes = vec![0; usize::try_from(file.len()?)?];
    file.read_exact_at(0, &mut bytes)?;
    Ok(bytes)
}

fn write_file_bytes(disk: &SimDisk, name: &str, bytes: &[u8]) -> TestResult {
    let mut file = disk.open(name)?;
    file.set_len(0)?;
    file.write_at(0, bytes)?;
    file.sync()?;
    Ok(())
}

fn active_superblock(disk: &SimDisk) -> TestResult<Superblock> {
    let data = read_file_bytes(disk, DATA_FILE)?;
    let first = Superblock::decode(data.get(..4_096).ok_or("short data.db")?)?;
    let second = Superblock::decode(data.get(4_096..8_192).ok_or("short data.db")?)?;
    Ok(if first.generation > second.generation {
        first
    } else {
        second
    })
}

fn wal_record_offsets(disk: &SimDisk, journal: &[u8]) -> TestResult<Vec<(u64, usize)>> {
    let wal_id = active_superblock(disk)?.wal_id;
    let mut offset = 0_usize;
    let mut found = Vec::new();
    while offset < journal.len() {
        let slice = journal.get(offset..).ok_or("offset past journal end")?;
        let (record, len) = decode_record(slice, u64::try_from(offset)?, &wal_id)?;
        found.push((record.tx_id, offset));
        offset = offset.saturating_add(len);
    }
    Ok(found)
}

fn build_db_with_txs(seed: u64, count: u64) -> TestResult<(SimDisk, Model)> {
    let disk = SimDisk::new(seed);
    let settings = Settings::default();
    let options = Options {
        cache_frames: 8,
        checkpoint_bytes: 1_000_000,
    };
    let mut model = Model::new(settings);
    let mut db = Database::create_with(&disk, settings, options)?;
    for i in 0..count {
        let mut tx = Transaction::new(format!("tx {i}"));
        let key = format!("k/{i:02}").into_bytes();
        let value = format!("value-{i}").into_bytes();
        tx.put(key.clone(), value.clone());
        let id = db.commit(&tx)?;
        let expected = model.apply(&PlannedTx {
            goal: format!("tx {i}"),
            changes: vec![PlannedChange {
                key,
                value: Some(value),
            }],
        });
        if id != expected {
            return Err(format!("expected tx {expected}, got {id}").into());
        }
    }
    drop(db);
    Ok((disk, model))
}

#[test]
fn corruption_of_newer_superblock_after_journal_truncate_refuses_to_start() -> TestResult {
    let (disk, _model) = build_db_with_txs(10, 4)?;
    let mut db = Database::open(&disk)?;
    let mut tx = Transaction::new("after reopen");
    tx.put("z", "1");
    let _id = db.commit(&tx)?;
    db.checkpoint()?;
    let newest_slot = active_superblock(&disk)?.generation.saturating_add(1) % 2;
    drop(db);
    let start = newest_slot.saturating_mul(PAGE_BYTES);
    disk.corrupt(DATA_FILE, start..start.saturating_add(1))?;
    let err = Database::open(&disk)
        .err()
        .ok_or("database opened with corrupt newer superblock")?;
    if !matches!(
        err,
        DbError::ConfirmedDataLost {
            recovered: 4,
            confirmed: 5
        }
    ) {
        return Err(format!("unexpected error: {err}").into());
    }
    Ok(())
}

#[test]
fn corruption_of_both_superblocks_refuses_to_start() -> TestResult {
    let (disk, _model) = build_db_with_txs(11, 2)?;
    disk.corrupt(DATA_FILE, 0..1)?;
    disk.corrupt(DATA_FILE, PAGE_BYTES..PAGE_BYTES.saturating_add(1))?;
    let err = Database::open(&disk)
        .err()
        .ok_or("database opened with both superblocks damaged")?;
    if !matches!(err, DbError::Store(StoreError::Superblock(_))) {
        return Err(format!("unexpected error: {err}").into());
    }
    Ok(())
}

#[test]
fn corruption_of_tree_page_refuses_to_start() -> TestResult {
    let (disk, _model) = build_db_with_txs(12, 3)?;
    let root = active_superblock(&disk)?.root_page_id;
    let start = root.saturating_mul(PAGE_BYTES);
    disk.corrupt(DATA_FILE, start..start.saturating_add(1))?;
    let err = Database::open(&disk)
        .err()
        .ok_or("database opened with corrupt tree page")?;
    if !matches!(err, DbError::Store(StoreError::DamagedPage { page_id, .. }) if page_id == root) {
        return Err(format!("unexpected error: {err}").into());
    }
    Ok(())
}

#[test]
fn corruption_of_confirmed_wal_record_refuses_to_start() -> TestResult {
    let (disk, _model) = build_db_with_txs(13, 4)?;
    let mut journal = read_file_bytes(&disk, WAL_FILE)?;
    let offsets = wal_record_offsets(&disk, &journal)?;
    let (_, tx2_start) = offsets
        .iter()
        .find(|(tx, _)| *tx == 2)
        .ok_or("missing tx 2")?;
    let byte = journal
        .get_mut(tx2_start.saturating_add(12))
        .ok_or("short record")?;
    *byte ^= 1;
    write_file_bytes(&disk, WAL_FILE, &journal)?;
    let err = Database::open(&disk)
        .err()
        .ok_or("database opened with corrupt confirmed WAL record")?;
    if !matches!(
        err,
        DbError::ConfirmedDataLost {
            recovered: 1,
            confirmed: 4
        }
    ) {
        return Err(format!("unexpected error: {err}").into());
    }
    Ok(())
}

#[test]
fn corruption_detected_via_later_begin_confirmed_through() -> TestResult {
    let (disk, _model) = build_db_with_txs(14, 3)?;
    let wal_id = active_superblock(&disk)?.wal_id;
    let mut journal = read_file_bytes(&disk, WAL_FILE)?;
    let offsets = wal_record_offsets(&disk, &journal)?;
    let (_, tx2_start) = offsets
        .iter()
        .find(|(tx, _)| *tx == 2)
        .ok_or("missing tx 2")?;
    let (_, tx3_start) = offsets
        .iter()
        .find(|(tx, _)| *tx == 3)
        .ok_or("missing tx 3")?;
    let byte = journal
        .get_mut(tx2_start.saturating_add(12))
        .ok_or("short record")?;
    *byte ^= 1;
    let at = u64::try_from(*tx3_start)?;
    let slice = journal.get(*tx3_start..).ok_or("past end")?;
    let (mut record, len) = decode_record(slice, at, &wal_id)?;
    if let RecordBody::Begin {
        confirmed_through, ..
    } = &mut record.body
    {
        *confirmed_through = 2;
    }
    journal
        .get_mut(*tx3_start..tx3_start.saturating_add(len))
        .ok_or("past end")?
        .copy_from_slice(&record.encode(at, &wal_id)?);
    write_file_bytes(&disk, WAL_FILE, &journal)?;
    let mut mark = read_file_bytes(&disk, MARK_FILE)?;
    let first_slot =
        crashdb::checksum::crc32c(&[b'C', b'R', b'M', b'K', 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
    let mut slot = Vec::with_capacity(20);
    slot.extend_from_slice(b"CRMK");
    slot.extend_from_slice(&1_u32.to_le_bytes());
    slot.extend_from_slice(&1_u64.to_le_bytes());
    slot.extend_from_slice(&first_slot.to_le_bytes());
    mark.clear();
    mark.extend_from_slice(&slot);
    write_file_bytes(&disk, MARK_FILE, &mark)?;
    let err = Database::open(&disk)
        .err()
        .ok_or("database opened despite Begin.confirmed_through")?;
    if !matches!(
        err,
        DbError::ConfirmedDataLost {
            recovered: 1,
            confirmed: 2
        }
    ) {
        return Err(format!("unexpected error: {err}").into());
    }
    Ok(())
}

#[test]
fn corruption_of_mark_starts_with_warning_and_repairs_mark() -> TestResult {
    let (disk, model) = build_db_with_txs(15, 3)?;
    disk.corrupt(MARK_FILE, 0..1)?;
    let [_, second_offset] = SLOT_OFFSETS;
    disk.corrupt(MARK_FILE, second_offset..second_offset.saturating_add(1))?;
    let mut db = Database::open(&disk)?;
    if db.mark_problem() != Some(MarkProblem::Damaged) {
        return Err(format!("expected MarkProblem::Damaged, got {:?}", db.mark_problem()).into());
    }
    verify_exact_model(&mut db, &model, "corrupt mark")?;
    drop(db);
    let mut reopened = Database::open(&disk)?;
    if reopened.mark_problem().is_some() {
        return Err("mark problem persisted after repair".into());
    }
    verify_exact_model(&mut reopened, &model, "repaired mark")
}

fn overlaps_mark_slot(start: u64, end: u64) -> bool {
    SLOT_OFFSETS
        .into_iter()
        .any(|offset| start < offset.saturating_add(MARK_SLOT_LEN) && end > offset)
}

#[derive(Debug, Default)]
struct CorruptionReport {
    scenarios: u64,
    seeds: Vec<u64>,
    refused: u64,
    started_intact: u64,
    mark_warnings: u64,
}

impl CorruptionReport {
    fn format(&self) -> String {
        let seed_summary = format_seeds(&self.seeds);
        format!(
            "corruption report: {} scenarios ({seed_summary}), {} refused, {} started intact, {} mark warnings, 0 silent corruptions\n",
            self.scenarios, self.refused, self.started_intact, self.mark_warnings
        )
    }
}

fn run_single_corruption_scenario(seed: u64, report: &mut CorruptionReport) -> TestResult {
    let mut rng = Rng(seed ^ 0x517C_C1B7_2722_0A95);
    let settings = random_settings(&mut rng);
    let options = random_options(&mut rng);
    let disk = SimDisk::new(seed);
    let mut model = Model::new(settings);
    let mut db = Database::create_with(&disk, settings, options)?;

    let txs = rng.range(3, 10);
    for idx in 0..txs {
        let (tx, planned, _) = build_transaction(&mut rng, &model, false, false);
        let id = db.commit(&tx)?;
        let expected = model.apply(&planned);
        if id != expected {
            return Err(format!("seed {seed}: expected tx {expected}, got {id}").into());
        }
        if idx == txs / 2 && rng.coin() {
            db.checkpoint()?;
        }
    }
    drop(db);

    let candidates = [DATA_FILE, WAL_FILE, MARK_FILE];
    let target = candidates.get(rng.up_to(2)).copied().unwrap_or(DATA_FILE);
    let file_len = disk.open(target)?.len()?;
    let (file, len) = if file_len == 0 {
        (DATA_FILE, disk.open(DATA_FILE)?.len()?)
    } else {
        (target, file_len)
    };
    let (start, end) = if file == MARK_FILE && rng.coin() && len >= MARK_SLOT_LEN {
        let base = if rng.coin() && len >= SLOT_OFFSETS[1].saturating_add(MARK_SLOT_LEN) {
            SLOT_OFFSETS[1]
        } else {
            SLOT_OFFSETS[0]
        };
        let span = u64::try_from(rng.range(1, 8))?.min(MARK_SLOT_LEN);
        let max_offset = usize::try_from(MARK_SLOT_LEN.saturating_sub(span)).unwrap_or(0);
        let start = base.saturating_add(u64::try_from(rng.up_to(max_offset))?);
        (start, start.saturating_add(span))
    } else {
        let span = u64::try_from(rng.range(1, 16))?.min(len);
        let max_start = usize::try_from(len.saturating_sub(span)).unwrap_or(0);
        let start = u64::try_from(rng.up_to(max_start))?;
        (start, start.saturating_add(span))
    };
    disk.corrupt(file, start..end)?;

    let ctx = format!("corruption seed {seed}, file {file}, range {start}..{end}");
    match Database::open_with(&disk, options) {
        Ok(mut db) => {
            if file == MARK_FILE && overlaps_mark_slot(start, end) && db.mark_problem().is_none() {
                return Err(format!("{ctx}: damaged mark slot was not reported").into());
            }
            if db.mark_problem().is_some() {
                report.mark_warnings = report.mark_warnings.saturating_add(1);
            }
            verify_exact_model(&mut db, &model, &ctx)?;
            report.started_intact = report.started_intact.saturating_add(1);
        }
        Err(err) => {
            if file == MARK_FILE {
                return Err(format!("{ctx}: corrupt mark blocked startup: {err}").into());
            }
            report.refused = report.refused.saturating_add(1);
        }
    }
    Ok(())
}

#[test]
fn random_corruption_scenarios() -> TestResult {
    let mut report = CorruptionReport::default();
    if let Some(seed) = env_u64("CRASHDB_SEED")? {
        report.seeds.push(seed);
        report.scenarios = 1;
        run_single_corruption_scenario(seed, &mut report)?;
        eprint!("{}", report.format());
        return Ok(());
    }

    let total = env_u64("CRASHDB_CORRUPTION_SCENARIOS")?.unwrap_or(DEFAULT_CORRUPTION_SCENARIOS);
    for seed in 0..total {
        report.seeds.push(seed);
        report.scenarios = report.scenarios.saturating_add(1);
        run_single_corruption_scenario(seed, &mut report)?;
    }
    eprint!("{}", report.format());
    Ok(())
}
