use std::collections::{BTreeMap, HashSet};
use std::error::Error;
use std::fmt;
use std::hash::{BuildHasher, RandomState};
use std::io::{self, ErrorKind};
use std::ops::RangeBounds;
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(feature = "test-breakage")]
use crate::breakage::{self, Breakage};
use crate::disk::{Disk, DiskFile};
use crate::events::{Event, EventLog, Events};
use crate::format::{Settings, Superblock, WAL_ID_LEN};
use crate::history::{self, HistoryAnswer, HistoryEntry, HistoryError};
use crate::mark::{MARK_FILE, Mark, MarkProblem};
use crate::store::{DEFAULT_CACHE_FRAMES, LogPosition, Store, StoreError};
use crate::tree::{MAX_KEY_LEN, MAX_VALUE_LEN, Scan};
use crate::wal::{
    self, Found, MAX_GOAL_BYTES, MAX_GOAL_CHARS, MAX_TX_CHANGES, Record, RecordBody, RecordBodyRef,
    RecordRef, WAL_FILE, WalError,
};

const _: () = assert!(history::MAX_KEY_LEN <= MAX_KEY_LEN);
const _: () = assert!(MAX_KEY_LEN <= MAX_VALUE_LEN);

const SMALL_TX_LINEAR_LIMIT: usize = 16;

enum SeenKeys<'a> {
    Small,
    Large(HashSet<&'a [u8]>),
}

impl<'a> SeenKeys<'a> {
    fn for_changes(len: usize) -> Self {
        if len <= SMALL_TX_LINEAR_LIMIT {
            Self::Small
        } else {
            Self::Large(HashSet::with_capacity(len))
        }
    }

    fn insert(&mut self, changes: &'a [Change], index: usize, key: &'a [u8]) -> bool {
        match self {
            Self::Small => changes
                .get(..index)
                .is_none_or(|earlier| earlier.iter().all(|c| c.key.as_slice() != key)),
            Self::Large(set) => set.insert(key),
        }
    }
}

pub const DEFAULT_CHECKPOINT_BYTES: u64 = 4_194_304;

#[derive(Debug, Clone)]
pub struct Options {
    pub cache_frames: usize,
    pub checkpoint_bytes: u64,
    pub events: Option<EventLog>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            cache_frames: DEFAULT_CACHE_FRAMES,
            checkpoint_bytes: DEFAULT_CHECKPOINT_BYTES,
            events: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Condition {
    Value(Vec<u8>),
    Absent,
}

#[derive(Debug, Clone)]
struct Change {
    key: Vec<u8>,
    value: Option<Vec<u8>>,
    condition: Option<Condition>,
}

#[derive(Debug, Clone)]
pub struct Transaction {
    goal: String,
    changes: Vec<Change>,
}

impl Transaction {
    pub fn new(goal: impl Into<String>) -> Self {
        Self {
            goal: goal.into(),
            changes: Vec::new(),
        }
    }

    pub fn put(&mut self, key: impl Into<Vec<u8>>, value: impl Into<Vec<u8>>) {
        self.push(key.into(), Some(value.into()), None);
    }

    pub fn put_if(
        &mut self,
        key: impl Into<Vec<u8>>,
        value: impl Into<Vec<u8>>,
        condition: Condition,
    ) {
        self.push(key.into(), Some(value.into()), Some(condition));
    }

    pub fn delete(&mut self, key: impl Into<Vec<u8>>) {
        self.push(key.into(), None, None);
    }

    pub fn delete_if(&mut self, key: impl Into<Vec<u8>>, condition: Condition) {
        self.push(key.into(), None, Some(condition));
    }

    fn push(&mut self, key: Vec<u8>, value: Option<Vec<u8>>, condition: Option<Condition>) {
        self.changes.push(Change {
            key,
            value,
            condition,
        });
    }

    fn validate(&self, settings: Settings) -> Result<(), DbError> {
        if settings.require_goal && self.goal.is_empty() {
            return Err(DbError::GoalRequired);
        }
        within(Limit::GoalChars, self.goal.chars().count())?;
        within(Limit::GoalBytes, self.goal.len())?;
        within(Limit::Changes, self.changes.len())?;
        let mut keys = SeenKeys::for_changes(self.changes.len());
        for (index, change) in self.changes.iter().enumerate() {
            within(Limit::KeyBytes, change.key.len())?;
            if history::is_reserved_key(&change.key) {
                return Err(DbError::ReservedKey {
                    key: change.key.clone(),
                });
            }
            if let Some(value) = &change.value {
                within(Limit::ValueBytes, value.len())?;
            }
            if !keys.insert(&self.changes, index, change.key.as_slice()) {
                return Err(DbError::DuplicateKey {
                    key: change.key.clone(),
                });
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limit {
    KeyBytes,
    ValueBytes,
    GoalChars,
    GoalBytes,
    Changes,
}

impl Limit {
    fn max(self) -> usize {
        match self {
            Self::KeyBytes => MAX_KEY_LEN,
            Self::ValueBytes => MAX_VALUE_LEN,
            Self::GoalChars => MAX_GOAL_CHARS,
            Self::GoalBytes => MAX_GOAL_BYTES,
            Self::Changes => MAX_TX_CHANGES,
        }
    }
}

fn within(limit: Limit, actual: usize) -> Result<(), DbError> {
    if actual > limit.max() {
        return Err(DbError::LimitExceeded { limit, actual });
    }
    Ok(())
}

#[derive(Debug)]
pub enum DbError {
    GoalRequired,
    DuplicateKey {
        key: Vec<u8>,
    },
    LimitExceeded {
        limit: Limit,
        actual: usize,
    },
    ConditionFailed {
        key: Vec<u8>,
        expected: Option<Vec<u8>>,
        actual: Option<Vec<u8>>,
    },
    ReservedKey {
        key: Vec<u8>,
    },
    ReadOnly,
    CommitUnknown(io::Error),
    AlreadyExists,
    MissingJournal,
    ConfirmedDataLost {
        recovered: u64,
        confirmed: u64,
    },
    InconsistentJournal {
        lsn: u64,
    },
    NumbersExhausted,
    History(HistoryError),
    Journal(WalError),
    Io(io::Error),
    Store(StoreError),
}

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = |bytes: &Option<Vec<u8>>| match bytes {
            Some(bytes) => format!("{:?}", String::from_utf8_lossy(bytes)),
            None => "no such key".to_owned(),
        };
        match self {
            Self::GoalRequired => write!(f, "this database requires a goal. Nothing was written."),
            Self::DuplicateKey { key } => write!(
                f,
                "key {:?} appears more than once. Nothing was written.",
                String::from_utf8_lossy(key)
            ),
            Self::LimitExceeded { limit, actual } => {
                let max = limit.max();
                let over = actual.saturating_sub(max);
                let (what, unit) = match limit {
                    Limit::KeyBytes => ("key", "bytes"),
                    Limit::ValueBytes => ("value", "bytes"),
                    Limit::GoalChars => ("goal", "characters"),
                    Limit::GoalBytes => ("goal", "bytes"),
                    Limit::Changes => ("transaction", "changes"),
                };
                write!(
                    f,
                    "{what} has {actual} {unit}, the limit is {max} ({over} over). Nothing was written."
                )
            }
            Self::ConditionFailed {
                key,
                expected,
                actual,
            } => write!(
                f,
                "condition failed for key {:?}: expected {}, found {}. Nothing was written.",
                String::from_utf8_lossy(key),
                text(expected),
                text(actual)
            ),
            Self::ReservedKey { key } => write!(
                f,
                "key {:?} is under _history/; history is written only by the database. Nothing was written.",
                String::from_utf8_lossy(key)
            ),
            Self::ReadOnly => write!(
                f,
                "the database stopped accepting writes after a disk error; open it again"
            ),
            Self::CommitUnknown(err) => write!(
                f,
                "the disk failed during commit ({err}): the change may or may not be saved. Open the database again and check before retrying"
            ),
            Self::AlreadyExists => write!(f, "the database already exists"),
            Self::MissingJournal => write!(f, "the journal {WAL_FILE} is missing"),
            Self::ConfirmedDataLost {
                recovered,
                confirmed,
            } => write!(
                f,
                "confirmed data is lost: transactions {} to {confirmed} cannot be recovered. The database was not opened.",
                recovered.saturating_add(1)
            ),
            Self::InconsistentJournal { lsn } => {
                write!(f, "the journal is inconsistent at record {lsn}")
            }
            Self::NumbersExhausted => write!(f, "transaction or record numbers ran out"),
            Self::History(err) => write!(f, "history entry error: {err}"),
            Self::Journal(err) => write!(f, "journal error: {err}"),
            Self::Io(err) => write!(f, "disk error: {err}"),
            Self::Store(err) => write!(f, "storage error: {err}"),
        }
    }
}

impl Error for DbError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::CommitUnknown(err) | Self::Io(err) => Some(err),
            Self::History(err) => Some(err),
            Self::Journal(err) => Some(err),
            Self::Store(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for DbError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<StoreError> for DbError {
    fn from(err: StoreError) -> Self {
        match err {
            StoreError::AlreadyExists => Self::AlreadyExists,
            err => Self::Store(err),
        }
    }
}

impl From<WalError> for DbError {
    fn from(err: WalError) -> Self {
        Self::Journal(err)
    }
}

impl From<HistoryError> for DbError {
    fn from(err: HistoryError) -> Self {
        Self::History(err)
    }
}

type Pending<'a> = BTreeMap<&'a [u8], Option<&'a [u8]>>;

enum Verdict {
    Accepted,
    Refused { error: DbError, saw_group: bool },
}

enum GroupFailure {
    NotWritten(DbError),
    Unknown(io::Error),
}

impl From<DbError> for GroupFailure {
    fn from(err: DbError) -> Self {
        Self::NotWritten(err)
    }
}

fn answer_group(
    verdicts: Vec<Verdict>,
    written: Result<u64, GroupFailure>,
) -> Vec<Result<u64, DbError>> {
    let failed = written.is_err();
    let mut next_tx = 0;
    let mut cause = None;
    let mut unknown = None;
    match written {
        Ok(first_tx) => next_tx = first_tx,
        Err(GroupFailure::NotWritten(err)) => cause = Some(err),
        Err(GroupFailure::Unknown(err)) => unknown = Some(err),
    }
    verdicts
        .into_iter()
        .map(|verdict| match verdict {
            Verdict::Refused { saw_group, .. } if saw_group && failed => Err(DbError::ReadOnly),
            Verdict::Refused { error, .. } => Err(error),
            Verdict::Accepted if failed => Err(match &unknown {
                Some(err) => DbError::CommitUnknown(io::Error::new(err.kind(), err.to_string())),
                None => cause.take().unwrap_or(DbError::ReadOnly),
            }),
            Verdict::Accepted => {
                let tx_id = next_tx;
                next_tx = next_tx.saturating_add(1);
                Ok(tx_id)
            }
        })
        .collect()
}

struct OpenTransaction {
    tx_id: u64,
    goal: String,
    changes: Vec<Change>,
}

enum HistoryMatch {
    Goal(HistoryEntry),
    NoGoal,
}

struct Recovery<F> {
    store: Store<F>,
    last_tx: u64,
    last_lsn: u64,
    confirmed: u64,
    events: Events,
}

impl<F: DiskFile> Recovery<F> {
    fn replay(&mut self, journal: &F, journal_id: &[u8; WAL_ID_LEN]) -> Result<bool, DbError> {
        let mut is_damaged = false;
        let mut expected_lsn = self.last_lsn.checked_add(1);
        let mut open: Option<OpenTransaction> = None;
        wal::scan(journal, journal_id, |found| {
            let Record { lsn, tx_id, body } = match found {
                Found::Next(record) => record,
                Found::AfterDamage(found) => {
                    self.confirm(&found.record.body);
                    return Ok(());
                }
                Found::Damage(_) => {
                    is_damaged = true;
                    return Ok(());
                }
            };
            self.confirm(&body);
            let inconsistent = || DbError::InconsistentJournal { lsn };
            if expected_lsn != Some(lsn) {
                return Err(inconsistent());
            }
            expected_lsn = lsn.checked_add(1);
            match body {
                RecordBody::Begin { goal, .. } => {
                    if open.is_some() || self.last_tx.checked_add(1) != Some(tx_id) {
                        return Err(inconsistent());
                    }
                    open = Some(OpenTransaction {
                        tx_id,
                        goal,
                        changes: Vec::new(),
                    });
                }
                RecordBody::Put { key, value } => {
                    let Some(tx) = open.as_mut() else {
                        return Err(inconsistent());
                    };
                    if tx.tx_id != tx_id || tx.changes.len() >= MAX_TX_CHANGES {
                        return Err(inconsistent());
                    }
                    tx.changes.push(Change {
                        key,
                        value: Some(value),
                        condition: None,
                    });
                }
                RecordBody::Delete { key } => {
                    let Some(tx) = open.as_mut() else {
                        return Err(inconsistent());
                    };
                    if tx.tx_id != tx_id || tx.changes.len() >= MAX_TX_CHANGES {
                        return Err(inconsistent());
                    }
                    tx.changes.push(Change {
                        key,
                        value: None,
                        condition: None,
                    });
                }
                RecordBody::Commit {
                    commit_time,
                    change_count,
                } => {
                    let Some(tx) = open.take() else {
                        return Err(inconsistent());
                    };
                    if tx.tx_id != tx_id || usize::try_from(change_count) != Ok(tx.changes.len()) {
                        return Err(inconsistent());
                    }
                    let settings = self.store.superblock().settings;
                    if settings.require_goal && tx.goal.is_empty() {
                        return Err(inconsistent());
                    }
                    let mut keys = SeenKeys::for_changes(tx.changes.len());
                    for (index, change) in tx.changes.iter().enumerate() {
                        if history::is_reserved_key(&change.key) {
                            return Err(inconsistent());
                        }
                        if !keys.insert(&tx.changes, index, change.key.as_slice()) {
                            return Err(inconsistent());
                        }
                    }
                    apply_committed_owned(
                        &mut self.store,
                        tx_id,
                        commit_time,
                        &tx.goal,
                        tx.changes,
                    )?;
                    self.last_tx = tx_id;
                    self.last_lsn = lsn;
                    self.events
                        .emit(|| Event::new("replayed").number("tx", tx_id));
                }
            }
            Ok(())
        })?;
        Ok(!is_damaged && open.is_none())
    }

    fn confirm(&mut self, body: &RecordBody) {
        if let RecordBody::Begin {
            confirmed_through, ..
        } = body
        {
            self.confirmed = self.confirmed.max(*confirmed_through);
        }
    }
}

#[derive(Debug)]
pub struct Database<F> {
    mark: Mark<F>,
    store: Store<F>,
    journal: F,
    mark_problem: Option<MarkProblem>,
    journal_len: u64,
    checkpoint_bytes: u64,
    last_tx: u64,
    last_lsn: u64,
    read_only: bool,
    events: Events,
}

impl<F: DiskFile> Database<F> {
    pub fn create<D: Disk<File = F>>(disk: &D, settings: Settings) -> Result<Self, DbError> {
        Self::create_with(disk, settings, Options::default())
    }

    pub fn create_with<D: Disk<File = F>>(
        disk: &D,
        settings: Settings,
        options: Options,
    ) -> Result<Self, DbError> {
        for name in [WAL_FILE, MARK_FILE] {
            match disk.open(name) {
                Ok(_) => return Err(DbError::AlreadyExists),
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            }
        }
        let log = LogPosition {
            tx_id: 0,
            lsn: 0,
            wal_id: new_journal_id(),
        };
        let events = Events::new(options.events);
        let store =
            Store::create_recorded(disk, settings, log, options.cache_frames, events.clone())?;
        let journal = disk.create(WAL_FILE)?;
        Ok(Self {
            store,
            journal,
            mark: Mark::create(disk, 0, events.clone())?,
            mark_problem: None,
            journal_len: 0,
            checkpoint_bytes: options.checkpoint_bytes,
            last_tx: 0,
            last_lsn: 0,
            read_only: false,
            events,
        })
    }

    pub fn open<D: Disk<File = F>>(disk: &D) -> Result<Self, DbError> {
        Self::open_with(disk, Options::default())
    }

    pub fn open_with<D: Disk<File = F>>(disk: &D, options: Options) -> Result<Self, DbError> {
        Self::open_with_report(disk, options).map_err(|(err, _problem)| err)
    }

    pub fn open_with_report<D: Disk<File = F>>(
        disk: &D,
        options: Options,
    ) -> Result<Self, (DbError, Option<MarkProblem>)> {
        let checkpoint_bytes = options.checkpoint_bytes;
        let opened = prepare_open(disk, options).map_err(|e| (e, None))?;
        let problem = opened.loaded.problem;
        finish_open(disk, opened, checkpoint_bytes).map_err(|e| (e, problem))
    }

    pub fn close(mut self) -> Result<(), DbError> {
        if self.journal_len == 0 && !self.read_only {
            return Ok(());
        }
        self.checkpoint()
    }

    pub fn commit(&mut self, transaction: &Transaction) -> Result<u64, DbError> {
        self.commit_group(std::slice::from_ref(transaction))
            .pop()
            .unwrap_or(Err(DbError::ReadOnly))
    }

    pub fn commit_group(&mut self, transactions: &[Transaction]) -> Vec<Result<u64, DbError>> {
        if self.read_only || self.mark.check_sync().is_err() {
            self.read_only = true;
            let answers = transactions
                .iter()
                .map(|_| Err(DbError::ReadOnly))
                .collect();
            return self.report_failures(transactions, answers);
        }
        let verdicts = self.judge(transactions);
        let accepted: Vec<&Transaction> = transactions
            .iter()
            .zip(&verdicts)
            .filter(|(_, verdict)| matches!(verdict, Verdict::Accepted))
            .map(|(transaction, _)| transaction)
            .collect();
        let written = if accepted.is_empty() {
            Ok(0)
        } else {
            self.write_group(&accepted)
        };
        let answers = answer_group(verdicts, written);
        self.report_failures(transactions, answers)
    }

    fn report_failures(
        &self,
        transactions: &[Transaction],
        answers: Vec<Result<u64, DbError>>,
    ) -> Vec<Result<u64, DbError>> {
        for (transaction, answer) in transactions.iter().zip(&answers) {
            let Err(error) = answer else {
                continue;
            };
            let name = match error {
                DbError::CommitUnknown(_) => "unknown",
                _ => "refused",
            };
            self.events.emit(|| {
                Event::new(name)
                    .text("goal", &transaction.goal)
                    .text("reason", &error.to_string())
            });
        }
        answers
    }

    fn report_group(&self, first_tx: u64, group: &[&Transaction]) {
        for (tx_id, transaction) in (first_tx..).zip(group) {
            self.events.emit(|| {
                Event::new("begin")
                    .number("tx", tx_id)
                    .text("goal", &transaction.goal)
            });
            for change in &transaction.changes {
                self.events.emit(|| {
                    Event::new("change")
                        .number("tx", tx_id)
                        .bytes("key", &change.key)
                        .optional_bytes("value", change.value.as_deref())
                });
            }
        }
    }

    fn judge(&mut self, transactions: &[Transaction]) -> Vec<Verdict> {
        let mut pending = Pending::new();
        transactions
            .iter()
            .map(|transaction| {
                let mut saw_group = false;
                match self.check_transaction(transaction, &pending, &mut saw_group) {
                    Ok(()) => {
                        for change in &transaction.changes {
                            let _earlier =
                                pending.insert(change.key.as_slice(), change.value.as_deref());
                        }
                        Verdict::Accepted
                    }
                    Err(error) => Verdict::Refused { error, saw_group },
                }
            })
            .collect()
    }

    fn check_transaction(
        &mut self,
        transaction: &Transaction,
        pending: &Pending<'_>,
        saw_group: &mut bool,
    ) -> Result<(), DbError> {
        transaction.validate(self.store.superblock().settings)?;
        #[cfg(feature = "test-breakage")]
        let ignore_group = breakage::armed(Breakage::ConditionsIgnoreGroup);
        #[cfg(not(feature = "test-breakage"))]
        let ignore_group = false;
        for change in &transaction.changes {
            let Some(condition) = &change.condition else {
                continue;
            };
            let expected = match condition {
                Condition::Value(value) => Some(value),
                Condition::Absent => None,
            };
            let actual = match pending.get(change.key.as_slice()) {
                Some(value) if !ignore_group => {
                    *saw_group = true;
                    value.map(<[u8]>::to_vec)
                }
                _ => self.store.get(&change.key)?,
            };
            if actual.as_ref() != expected {
                return Err(DbError::ConditionFailed {
                    key: change.key.clone(),
                    expected: expected.cloned(),
                    actual,
                });
            }
        }
        Ok(())
    }

    fn write_group(&mut self, group: &[&Transaction]) -> Result<u64, GroupFailure> {
        if self.journal_len >= self.checkpoint_bytes {
            self.checkpoint()?;
        }
        let commit_time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|err| DbError::Io(io::Error::other(err)))?
            .as_secs();
        let first_tx = self
            .last_tx
            .checked_add(1)
            .ok_or(DbError::NumbersExhausted)?;
        let total_len = group.iter().fold(0_usize, |acc, transaction| {
            acc.saturating_add(encoded_tx_len(transaction, self.last_tx, commit_time))
        });
        let mut bytes = Vec::with_capacity(total_len);
        let mut first_len = 0;
        let mut tx_id = self.last_tx;
        let mut last_lsn = self.last_lsn;
        for transaction in group {
            tx_id = tx_id.checked_add(1).ok_or(DbError::NumbersExhausted)?;
            last_lsn = self.encode(&mut bytes, tx_id, last_lsn, transaction, commit_time)?;
            if tx_id == first_tx {
                first_len = bytes.len();
            }
        }
        let written =
            u64::try_from(bytes.len()).map_err(|err| DbError::Io(io::Error::other(err)))?;

        self.report_group(first_tx, group);
        self.read_only = true;
        self.store
            .make_superblock_durable()
            .map_err(DbError::from)?;
        self.append_durably(&bytes, first_len)
            .map_err(GroupFailure::Unknown)?;
        for (tx_id, transaction) in (first_tx..).zip(group) {
            apply_committed_borrowed(
                &mut self.store,
                tx_id,
                commit_time,
                &transaction.goal,
                &transaction.changes,
            )
            .map_err(|err| GroupFailure::Unknown(io::Error::other(err)))?;
        }
        self.journal_len = self.journal_len.saturating_add(written);
        self.last_tx = tx_id;
        self.last_lsn = last_lsn;
        self.mark.advance(tx_id).map_err(GroupFailure::Unknown)?;
        self.read_only = false;
        for confirmed in first_tx..=tx_id {
            self.events
                .emit(|| Event::new("confirmed").number("tx", confirmed));
        }
        Ok(first_tx)
    }

    fn append_durably(&mut self, bytes: &[u8], first_len: usize) -> io::Result<()> {
        #[cfg(feature = "test-breakage")]
        {
            if breakage::armed(Breakage::NoCommitSync) {
                return self.write_journal(self.journal_len, bytes);
            }
            if breakage::armed(Breakage::AnswerBeforeGroupSync)
                && let Some((first, rest)) = bytes.split_at_checked(first_len)
            {
                self.write_journal(self.journal_len, first)?;
                self.sync_journal()?;
                let offset = self
                    .journal_len
                    .saturating_add(u64::try_from(first.len()).map_err(io::Error::other)?);
                return self.write_journal(offset, rest);
            }
        }
        #[cfg(not(feature = "test-breakage"))]
        let _ = first_len;
        self.write_journal(self.journal_len, bytes)?;
        self.sync_journal()
    }

    fn write_journal(&mut self, offset: u64, bytes: &[u8]) -> io::Result<()> {
        wal::report_write(&self.events, offset, bytes.len());
        self.journal.write_at(offset, bytes)
    }

    fn sync_journal(&mut self) -> io::Result<()> {
        self.events.sync(WAL_FILE);
        self.journal.sync()
    }

    fn truncate_journal(&mut self) -> io::Result<()> {
        self.events
            .emit(|| Event::new("truncate").text("file", WAL_FILE));
        self.journal.set_len(0)?;
        self.sync_journal()
    }

    fn encode(
        &self,
        bytes: &mut Vec<u8>,
        tx_id: u64,
        after_lsn: u64,
        transaction: &Transaction,
        commit_time: u64,
    ) -> Result<u64, DbError> {
        let journal_id = self.store.superblock().wal_id;
        let change_count = u32::try_from(transaction.changes.len()).map_err(io::Error::other)?;
        let mut lsn = after_lsn;
        let mut append = |body: RecordBodyRef<'_>| -> Result<(), DbError> {
            lsn = lsn.checked_add(1).ok_or(DbError::NumbersExhausted)?;
            let written = u64::try_from(bytes.len()).map_err(io::Error::other)?;
            let offset = self.journal_len.saturating_add(written);
            RecordRef { lsn, tx_id, body }.encode_into(bytes, offset, &journal_id)?;
            Ok(())
        };
        append(RecordBodyRef::Begin {
            goal: &transaction.goal,
            confirmed_through: self.last_tx,
        })?;
        for change in &transaction.changes {
            let body = match &change.value {
                Some(value) => RecordBodyRef::Put {
                    key: &change.key,
                    value,
                },
                None => RecordBodyRef::Delete { key: &change.key },
            };
            append(body)?;
        }
        append(RecordBodyRef::Commit {
            commit_time,
            change_count,
        })?;
        Ok(lsn)
    }

    pub fn checkpoint(&mut self) -> Result<(), DbError> {
        self.try_checkpoint(self.store.superblock().settings, None)
    }

    fn try_checkpoint(
        &mut self,
        settings: Settings,
        drop_range: Option<(&[u8], &[u8])>,
    ) -> Result<(), DbError> {
        if self.read_only {
            return Err(DbError::ReadOnly);
        }
        if self.mark.check_sync().is_err() {
            self.read_only = true;
            return Err(DbError::ReadOnly);
        }
        self.read_only = true;
        self.events.emit(|| Event::new("checkpoint_start"));
        #[cfg(feature = "test-breakage")]
        let early_truncate = breakage::armed(Breakage::EarlyJournalTruncate);
        #[cfg(not(feature = "test-breakage"))]
        let early_truncate = false;
        if early_truncate {
            self.truncate_journal()?;
            self.journal_len = 0;
        }
        self.store.checkpoint_with_settings_dropping(
            LogPosition {
                tx_id: self.last_tx,
                lsn: self.last_lsn,
                wal_id: new_journal_id(),
            },
            settings,
            drop_range,
        )?;
        self.mark.secure(self.last_tx)?;
        if !early_truncate {
            self.truncate_journal()?;
        }
        self.journal_len = 0;
        self.read_only = false;
        self.events.emit(|| Event::new("checkpoint_end"));
        Ok(())
    }

    pub fn mark_problem(&self) -> Option<MarkProblem> {
        self.mark_problem
    }

    pub fn history(&mut self, key: &[u8]) -> Result<HistoryAnswer, DbError> {
        let limit = self.store.superblock().settings.history_len;
        if self.last_tx == 0 || limit == 0 {
            return Ok(HistoryAnswer::NotFound);
        }
        let lowest = self.last_tx.saturating_sub(limit.saturating_sub(1)).max(1);
        for tx_id in (lowest..=self.last_tx).rev() {
            match self.history_match_for(tx_id, key)? {
                Some(HistoryMatch::Goal(entry)) => return Ok(HistoryAnswer::Found(entry)),
                Some(HistoryMatch::NoGoal) => return Ok(HistoryAnswer::NotFound),
                None => {}
            }
        }
        Ok(HistoryAnswer::NotFound)
    }

    fn history_match_for(
        &mut self,
        tx_id: u64,
        key: &[u8],
    ) -> Result<Option<HistoryMatch>, DbError> {
        let header = match self.store.get(&history::header_key(tx_id))? {
            Some(bytes) => Some(HistoryEntry::decode_value(tx_id, &bytes)?),
            None => None,
        };
        let start = history::entry_key(tx_id, 1);
        let end = history::tx_key_range(tx_id).1;
        let mut changed = false;
        for item in self.store.scan(start.as_slice()..end.as_slice())? {
            let (_entry_key, value) = item?;
            if value == key {
                changed = true;
                break;
            }
        }
        if !changed {
            return Ok(None);
        }
        match header {
            Some(entry) => Ok(Some(HistoryMatch::Goal(entry))),
            None => Ok(Some(HistoryMatch::NoGoal)),
        }
    }

    pub fn last_tx(&self) -> u64 {
        self.last_tx
    }

    pub fn superblock(&self) -> &Superblock {
        self.store.superblock()
    }

    pub fn set_settings(&mut self, settings: Settings) -> Result<(), DbError> {
        if self.read_only {
            return Err(DbError::ReadOnly);
        }
        if self.mark.check_sync().is_err() {
            self.read_only = true;
            return Err(DbError::ReadOnly);
        }
        let drop_end = history_purge_end(self.last_tx, settings.history_len);
        let drop_range = drop_end
            .as_deref()
            .map(|end| (history::HISTORY_PREFIX, end));
        self.try_checkpoint(settings, drop_range)
    }

    pub fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, DbError> {
        Ok(self.store.get(key)?)
    }

    pub fn scan<'a>(
        &'a mut self,
        range: impl RangeBounds<&'a [u8]>,
    ) -> Result<Scan<'a, F>, DbError> {
        Ok(self.store.scan(range)?)
    }

    pub fn check(&mut self) -> Result<(), DbError> {
        Ok(self.store.check()?)
    }
}

fn encoded_tx_len(transaction: &Transaction, confirmed_through: u64, commit_time: u64) -> usize {
    let mut len = wal::encoded_record_len_hint(RecordBodyRef::Begin {
        goal: &transaction.goal,
        confirmed_through,
    });
    for change in &transaction.changes {
        let body = match &change.value {
            Some(value) => RecordBodyRef::Put {
                key: &change.key,
                value,
            },
            None => RecordBodyRef::Delete { key: &change.key },
        };
        len = len.saturating_add(wal::encoded_record_len_hint(body));
    }
    len.saturating_add(wal::encoded_record_len_hint(RecordBodyRef::Commit {
        commit_time,
        change_count: 0,
    }))
}

struct HistoryUpdate {
    header: Option<(Vec<u8>, Vec<u8>)>,
    expired_keys: Vec<Vec<u8>>,
    record_entries: bool,
}

fn check_entry_len(key: &[u8], value: Option<&[u8]>) -> Result<(), DbError> {
    if key.len() > MAX_KEY_LEN {
        return Err(DbError::LimitExceeded {
            limit: Limit::KeyBytes,
            actual: key.len(),
        });
    }
    if let Some(value) = value
        && value.len() > MAX_VALUE_LEN
    {
        return Err(DbError::LimitExceeded {
            limit: Limit::ValueBytes,
            actual: value.len(),
        });
    }
    Ok(())
}

fn validate_and_prepare_history<F: DiskFile>(
    store: &mut Store<F>,
    tx_id: u64,
    commit_time: u64,
    goal: &str,
    changes: &[Change],
) -> Result<HistoryUpdate, DbError> {
    for change in changes {
        check_entry_len(&change.key, change.value.as_deref())?;
    }
    let limit = store.superblock().settings.history_len;
    let record_entries = limit != 0;
    let header = if record_entries && !goal.is_empty() {
        let key = history::header_key(tx_id);
        let value = history::encode_header_value(commit_time, goal)?;
        check_entry_len(&key, Some(&value))?;
        Some((key, value))
    } else {
        None
    };
    if record_entries {
        let Ok(count) = u32::try_from(changes.len()) else {
            return Err(DbError::NumbersExhausted);
        };
        if 1_u32.checked_add(count).is_none() {
            return Err(DbError::NumbersExhausted);
        }
    }
    let expired_keys = if limit != u64::MAX
        && limit != 0
        && let Some(old_tx) = tx_id.checked_sub(limit)
        && old_tx != 0
    {
        let keys = collect_history_tx(store, old_tx)?;
        for key in &keys {
            check_entry_len(key, None)?;
        }
        keys
    } else {
        Vec::new()
    };
    Ok(HistoryUpdate {
        header,
        expired_keys,
        record_entries,
    })
}

fn finish_history<F: DiskFile>(
    store: &mut Store<F>,
    header: Option<(Vec<u8>, Vec<u8>)>,
    expired_keys: Vec<Vec<u8>>,
) -> Result<(), DbError> {
    if let Some((key, value)) = header {
        store.insert_owned(key, value).map_err(StoreError::from)?;
    }
    for key in expired_keys {
        store.delete_owned(key).map_err(StoreError::from)?;
    }
    Ok(())
}

fn apply_committed_borrowed<F: DiskFile>(
    store: &mut Store<F>,
    tx_id: u64,
    commit_time: u64,
    goal: &str,
    changes: &[Change],
) -> Result<(), DbError> {
    let history = validate_and_prepare_history(store, tx_id, commit_time, goal, changes)?;
    let mut index = 1_u32;
    for change in changes {
        match &change.value {
            Some(value) => store.insert(&change.key, value),
            None => store.delete(&change.key),
        }
        .map_err(StoreError::from)?;
        if history.record_entries {
            store
                .insert_owned(history::entry_key(tx_id, index), change.key.clone())
                .map_err(StoreError::from)?;
            index = index.saturating_add(1);
        }
    }
    finish_history(store, history.header, history.expired_keys)
}

fn apply_committed_owned<F: DiskFile>(
    store: &mut Store<F>,
    tx_id: u64,
    commit_time: u64,
    goal: &str,
    changes: Vec<Change>,
) -> Result<(), DbError> {
    let history = validate_and_prepare_history(store, tx_id, commit_time, goal, &changes)?;
    let mut index = 1_u32;
    for change in changes {
        if history.record_entries {
            store
                .insert_owned(history::entry_key(tx_id, index), change.key.clone())
                .map_err(StoreError::from)?;
            index = index.saturating_add(1);
        }
        match change.value {
            Some(value) => store.insert_owned(change.key, value),
            None => store.delete_owned(change.key),
        }
        .map_err(StoreError::from)?;
    }
    finish_history(store, history.header, history.expired_keys)
}

fn collect_history_tx<F: DiskFile>(
    store: &mut Store<F>,
    tx_id: u64,
) -> Result<Vec<Vec<u8>>, DbError> {
    let (start, end) = history::tx_key_range(tx_id);
    let mut keys = Vec::new();
    let mut scan = store.scan(start.as_slice()..end.as_slice())?;
    while let Some(entry) = scan.next_entry() {
        keys.push(entry?.key.to_vec());
    }
    Ok(keys)
}

fn history_purge_end(last_tx: u64, new_limit: u64) -> Option<Vec<u8>> {
    if new_limit == 0 {
        Some(b"_history0".to_vec())
    } else if new_limit != u64::MAX && last_tx > new_limit {
        let oldest_kept = last_tx.saturating_sub(new_limit).saturating_add(1);
        Some(history::tx_key_range(oldest_kept).0)
    } else {
        None
    }
}

struct OpenedFiles<F> {
    events: Events,
    store: Store<F>,
    journal: F,
    superblock: Superblock,
    loaded: crate::mark::Loaded<F>,
}

fn prepare_open<D: Disk>(disk: &D, options: Options) -> Result<OpenedFiles<D::File>, DbError> {
    let events = Events::new(options.events);
    events.emit(|| Event::new("open"));
    let store = Store::open_unwalked(disk, options.cache_frames, events.clone())?;
    let superblock = *store.superblock();
    let journal = match disk.open(WAL_FILE) {
        Ok(journal) => journal,
        Err(err) if err.kind() == ErrorKind::NotFound && superblock.generation == 2 => {
            disk.create(WAL_FILE)?
        }
        Err(err) if err.kind() == ErrorKind::NotFound => return Err(DbError::MissingJournal),
        Err(err) => return Err(err.into()),
    };
    let loaded = Mark::load(disk, events.clone())?;
    Ok(OpenedFiles {
        events,
        store,
        journal,
        superblock,
        loaded,
    })
}

fn finish_open<D: Disk>(
    disk: &D,
    opened: OpenedFiles<D::File>,
    checkpoint_bytes: u64,
) -> Result<Database<D::File>, DbError> {
    let OpenedFiles {
        events,
        store,
        journal,
        superblock,
        loaded,
    } = opened;
    let mut recovery = Recovery {
        store,
        last_tx: superblock.checkpoint_tx_id,
        last_lsn: superblock.checkpoint_lsn,
        confirmed: loaded.confirmed_through,
        events: events.clone(),
    };
    let ends_cleanly = recovery.replay(&journal, &superblock.wal_id)?;
    if recovery.confirmed > recovery.last_tx {
        return Err(DbError::ConfirmedDataLost {
            recovered: recovery.last_tx,
            confirmed: recovery.confirmed,
        });
    }
    let mark = match loaded.mark {
        Some(mark) => mark,
        None => Mark::create(disk, superblock.checkpoint_tx_id, events.clone())?,
    };
    let mut db = Database {
        store: recovery.store,
        journal_len: journal.len()?,
        journal,
        mark,
        mark_problem: loaded.problem,
        checkpoint_bytes,
        last_tx: recovery.last_tx,
        last_lsn: recovery.last_lsn,
        read_only: false,
        events,
    };
    if db.mark_problem.is_some() || !ends_cleanly {
        db.checkpoint()?;
    } else if db.journal_len > 0 {
        wal::rewrite(&mut db.journal, &db.events)?;
        db.mark.advance(db.last_tx)?;
    }
    db.events.emit(|| Event::new("open_end"));
    Ok(db)
}

fn new_journal_id() -> [u8; WAL_ID_LEN] {
    let mut id = [0; WAL_ID_LEN];
    for half in id.as_chunks_mut::<8>().0 {
        *half = RandomState::new().hash_one(0_u8).to_le_bytes();
    }
    id
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::SimDisk;

    #[test]
    fn seen_keys_switches_at_small_tx_limit() {
        assert!(matches!(
            SeenKeys::for_changes(SMALL_TX_LINEAR_LIMIT),
            SeenKeys::Small
        ));
        assert!(matches!(
            SeenKeys::for_changes(SMALL_TX_LINEAR_LIMIT.saturating_add(1)),
            SeenKeys::Large(_)
        ));
    }

    #[test]
    fn encoded_tx_len_matches_actual_encoded_bytes() {
        let disk = SimDisk::new(1);
        let db = Database::create(&disk, Settings::default()).unwrap();
        let mut tx = Transaction::new("size check");
        tx.put(b"a", b"value");
        tx.delete(b"b");
        let mut buf = Vec::new();
        let _lsn = db.encode(&mut buf, 1, 0, &tx, 42).unwrap();
        assert_eq!(encoded_tx_len(&tx, 0, 42), buf.len());
    }

    #[test]
    fn apply_committed_validates_all_entries_before_mutating_store() {
        let disk = SimDisk::new(1);
        let mut db = Database::create(&disk, Settings::default()).unwrap();
        let changes = vec![
            Change {
                key: b"first".to_vec(),
                value: Some(b"ok".to_vec()),
                condition: None,
            },
            Change {
                key: vec![b'k'; MAX_KEY_LEN.saturating_add(1)],
                value: Some(b"bad".to_vec()),
                condition: None,
            },
        ];
        assert!(matches!(
            apply_committed_borrowed(&mut db.store, 1, 10, "g", &changes),
            Err(DbError::LimitExceeded {
                limit: Limit::KeyBytes,
                ..
            })
        ));
        assert_eq!(db.store.get(b"first").unwrap(), None);

        assert!(matches!(
            apply_committed_owned(&mut db.store, 1, 10, "g", changes),
            Err(DbError::LimitExceeded {
                limit: Limit::KeyBytes,
                ..
            })
        ));
        assert_eq!(db.store.get(b"first").unwrap(), None);
    }
}
