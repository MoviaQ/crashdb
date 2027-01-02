use std::convert::Infallible;
use std::error::Error;
use std::fmt;
use std::io;

#[cfg(feature = "test-breakage")]
use crate::breakage::{self, Breakage};
use crate::checksum::crc32c_parts;
use crate::disk::DiskFile;
use crate::events::{Event, Events};
use crate::format::WAL_ID_LEN;
use crate::tree::{MAX_KEY_LEN, MAX_VALUE_LEN};

pub const WAL_FILE: &str = "data.wal";

pub const MAX_TX_CHANGES: usize = 1000;

pub const MAX_GOAL_CHARS: usize = 500;

pub const MAX_GOAL_BYTES: usize = 1000;

pub const RECORD_MAGIC: [u8; 4] = *b"CRWL";

pub const HEADER_SIZE: usize = 32;

pub const CHECKSUM_LEN: usize = 4;

pub const MIN_RECORD_LEN: usize = HEADER_SIZE + CHECKSUM_LEN;

pub const MAX_RECORD_LEN: usize = HEADER_SIZE + 4 + MAX_KEY_LEN + MAX_VALUE_LEN + CHECKSUM_LEN;

pub const TYPE_BEGIN: u8 = 1;
pub const TYPE_PUT: u8 = 2;
pub const TYPE_DELETE: u8 = 3;
pub const TYPE_COMMIT: u8 = 4;

const RESERVED_START: usize = 25;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordBody {
    Begin {
        goal: String,
        confirmed_through: u64,
    },
    Put {
        key: Vec<u8>,
        value: Vec<u8>,
    },
    Delete {
        key: Vec<u8>,
    },
    Commit {
        commit_time: u64,
        change_count: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub lsn: u64,
    pub tx_id: u64,
    pub body: RecordBody,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordBodyRef<'a> {
    Begin {
        goal: &'a str,
        confirmed_through: u64,
    },
    Put {
        key: &'a [u8],
        value: &'a [u8],
    },
    Delete {
        key: &'a [u8],
    },
    Commit {
        commit_time: u64,
        change_count: u32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordRef<'a> {
    pub lsn: u64,
    pub tx_id: u64,
    pub body: RecordBodyRef<'a>,
}

impl RecordBody {
    pub fn as_ref(&self) -> RecordBodyRef<'_> {
        match self {
            Self::Begin {
                goal,
                confirmed_through,
            } => RecordBodyRef::Begin {
                goal,
                confirmed_through: *confirmed_through,
            },
            Self::Put { key, value } => RecordBodyRef::Put { key, value },
            Self::Delete { key } => RecordBodyRef::Delete { key },
            Self::Commit {
                commit_time,
                change_count,
            } => RecordBodyRef::Commit {
                commit_time: *commit_time,
                change_count: *change_count,
            },
        }
    }
}

impl RecordRef<'_> {
    pub fn encoded_len(&self) -> Result<usize, WalError> {
        let validated = ValidatedBody::new(self.body)?;
        let (total, _total_u32) = checked_total_len(validated.payload_len())?;
        Ok(total)
    }

    pub fn encode_into(
        &self,
        out: &mut Vec<u8>,
        offset: u64,
        wal_id: &[u8; WAL_ID_LEN],
    ) -> Result<(), WalError> {
        let validated = ValidatedBody::new(self.body)?;
        let (total, total_u32) = checked_total_len(validated.payload_len())?;
        encode_validated_into(
            out, self.lsn, self.tx_id, &validated, total, total_u32, offset, wal_id,
        );
        Ok(())
    }
}

pub(crate) fn encoded_record_len_hint(body: RecordBodyRef<'_>) -> usize {
    let payload = match body {
        RecordBodyRef::Begin { goal, .. } => 10_usize.saturating_add(goal.len()),
        RecordBodyRef::Put { key, value } => 4_usize
            .saturating_add(key.len())
            .saturating_add(value.len()),
        RecordBodyRef::Delete { key } => 2_usize.saturating_add(key.len()),
        RecordBodyRef::Commit { .. } => 12,
    };
    HEADER_SIZE
        .saturating_add(payload)
        .saturating_add(CHECKSUM_LEN)
}

impl Record {
    pub fn encode(&self, offset: u64, wal_id: &[u8; WAL_ID_LEN]) -> Result<Vec<u8>, WalError> {
        let validated = ValidatedBody::new(self.body.as_ref())?;
        let (total, total_u32) = checked_total_len(validated.payload_len())?;
        let mut out = Vec::with_capacity(total);
        encode_validated_into(
            &mut out, self.lsn, self.tx_id, &validated, total, total_u32, offset, wal_id,
        );
        Ok(out)
    }

    pub fn encode_into(
        &self,
        out: &mut Vec<u8>,
        offset: u64,
        wal_id: &[u8; WAL_ID_LEN],
    ) -> Result<(), WalError> {
        RecordRef {
            lsn: self.lsn,
            tx_id: self.tx_id,
            body: self.body.as_ref(),
        }
        .encode_into(out, offset, wal_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WalError {
    KeyTooLong {
        len: usize,
    },
    ValueTooLong {
        len: usize,
    },
    GoalTooManyChars {
        chars: usize,
    },
    GoalTooLong {
        bytes: usize,
    },
    TooManyChanges {
        count: u32,
    },
    InvalidUtf8,
    BadMagic,
    InvalidLength {
        len: usize,
    },
    Truncated {
        expected: usize,
        available: usize,
    },
    NonZeroReserved {
        offset: usize,
    },
    ChecksumMismatch {
        expected: u32,
        actual: u32,
    },
    UnknownType {
        raw: u8,
    },
    InvalidPayload {
        kind: &'static str,
        expected: usize,
        actual: usize,
    },
    UnexpectedLsn {
        expected: u64,
        found: u64,
    },
    LsnExhausted {
        found: u64,
    },
}

impl fmt::Display for WalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::KeyTooLong { len } => {
                let excess = len.saturating_sub(MAX_KEY_LEN);
                write!(
                    f,
                    "key has {len} B, the limit is {MAX_KEY_LEN} B ({excess} B too many)"
                )
            }
            Self::ValueTooLong { len } => {
                let excess = len.saturating_sub(MAX_VALUE_LEN);
                write!(
                    f,
                    "value has {len} B, the limit is {MAX_VALUE_LEN} B ({excess} B too many)"
                )
            }
            Self::GoalTooManyChars { chars } => {
                let excess = chars.saturating_sub(MAX_GOAL_CHARS);
                write!(
                    f,
                    "goal has {chars} characters, the limit is {MAX_GOAL_CHARS} ({excess} too many)"
                )
            }
            Self::GoalTooLong { bytes } => {
                let excess = bytes.saturating_sub(MAX_GOAL_BYTES);
                write!(
                    f,
                    "goal has {bytes} B, the limit is {MAX_GOAL_BYTES} B ({excess} B too many)"
                )
            }
            Self::TooManyChanges { count } => {
                write!(
                    f,
                    "transaction has {count} changes, the limit is {MAX_TX_CHANGES}"
                )
            }
            Self::InvalidUtf8 => write!(f, "goal is not valid UTF-8 text"),
            Self::BadMagic => write!(f, "invalid record start marker"),
            Self::InvalidLength { len } => {
                write!(f, "invalid record length: {len} B")
            }
            Self::Truncated {
                expected,
                available,
            } => write!(f, "record cut short: need {expected} B, have {available} B"),
            Self::NonZeroReserved { offset } => {
                write!(f, "non-zero reserved byte of record at position {offset}")
            }
            Self::ChecksumMismatch { expected, actual } => write!(
                f,
                "record checksum mismatch: expected {expected:#010x}, got {actual:#010x}"
            ),
            Self::UnknownType { raw } => write!(f, "unknown record type: {raw}"),
            Self::InvalidPayload {
                kind,
                expected,
                actual,
            } => write!(
                f,
                "bad body of {kind} record: expected {expected} B, got {actual} B"
            ),
            Self::UnexpectedLsn { expected, found } => {
                write!(f, "expected LSN {expected}, got {found}")
            }
            Self::LsnExhausted { found } => {
                write!(f, "no next LSN after {found}: the number just ran out")
            }
        }
    }
}

impl Error for WalError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundRecord {
    pub offset: u64,
    pub record: Record,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Corruption {
    pub offset: u64,
    pub error: WalError,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JournalRead {
    pub records: Vec<Record>,
    pub damaged: Option<Corruption>,
    pub after_damage: Vec<FoundRecord>,
}

impl JournalRead {
    fn add(&mut self, found: Found) {
        match found {
            Found::Next(record) => self.records.push(record),
            Found::Damage(corruption) => self.damaged = Some(corruption),
            Found::AfterDamage(found) => self.after_damage.push(found),
        }
    }

    pub fn max_confirmed_through(&self) -> u64 {
        self.records
            .iter()
            .chain(self.after_damage.iter().map(|found| &found.record))
            .filter_map(|record| match &record.body {
                RecordBody::Begin {
                    confirmed_through, ..
                } => Some(*confirmed_through),
                _ => None,
            })
            .max()
            .unwrap_or(0)
    }
}

const CHUNK_LEN: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    Next(Record),
    Damage(Corruption),
    AfterDamage(FoundRecord),
}

trait Source {
    type Error;

    fn len(&self) -> usize;

    fn window(&mut self, offset: usize) -> Result<&[u8], Self::Error>;
}

impl Source for &[u8] {
    type Error = Infallible;

    fn len(&self) -> usize {
        <[u8]>::len(self)
    }

    fn window(&mut self, offset: usize) -> Result<&[u8], Infallible> {
        Ok(self.get(offset..).unwrap_or_default())
    }
}

struct Chunked<'a, F> {
    file: &'a F,
    len: usize,
    start: usize,
    bytes: Vec<u8>,
}

impl<F: DiskFile> Source for Chunked<'_, F> {
    type Error = io::Error;

    fn len(&self) -> usize {
        self.len
    }

    fn window(&mut self, offset: usize) -> io::Result<&[u8]> {
        let wanted = offset.saturating_add(MAX_RECORD_LEN).min(self.len);
        if wanted > self.start.saturating_add(self.bytes.len()) {
            let size = self.len.saturating_sub(offset).min(CHUNK_LEN);
            self.bytes.resize(size, 0);
            let at = u64::try_from(offset).map_err(io::Error::other)?;
            self.file.read_exact_at(at, &mut self.bytes)?;
            self.start = offset;
        }
        Ok(self
            .bytes
            .get(offset.saturating_sub(self.start)..)
            .unwrap_or_default())
    }
}

pub fn scan<E: From<io::Error>>(
    file: &impl DiskFile,
    wal_id: &[u8; WAL_ID_LEN],
    visit: impl FnMut(Found) -> Result<(), E>,
) -> Result<(), E> {
    let len = usize::try_from(file.len()?)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    let source = Chunked {
        file,
        len,
        start: 0,
        bytes: Vec::new(),
    };
    walk(source, wal_id, visit)
}

pub(crate) fn report_write(events: &Events, offset: u64, len: usize) {
    events.emit(|| {
        Event::new("journal_write")
            .text("file", WAL_FILE)
            .number("offset", offset)
            .size("bytes", len)
    });
}

pub(crate) fn rewrite(file: &mut impl DiskFile, events: &Events) -> io::Result<()> {
    let len = file.len()?;
    let mut bytes = vec![0; CHUNK_LEN];
    for offset in (0..len).step_by(CHUNK_LEN) {
        let left = usize::try_from(len.saturating_sub(offset)).unwrap_or(usize::MAX);
        bytes.truncate(left);
        file.read_exact_at(offset, &mut bytes)?;
        report_write(events, offset, bytes.len());
        file.write_at(offset, &bytes)?;
    }
    events.sync(WAL_FILE);
    file.sync()?;
    Ok(())
}

pub fn read(file: &impl DiskFile, wal_id: &[u8; WAL_ID_LEN]) -> io::Result<JournalRead> {
    let mut read = JournalRead::default();
    scan(file, wal_id, |found| {
        read.add(found);
        Ok::<(), io::Error>(())
    })?;
    Ok(read)
}

pub fn read_bytes(bytes: &[u8], wal_id: &[u8; WAL_ID_LEN]) -> JournalRead {
    let mut read = JournalRead::default();
    let Ok(()) = walk(bytes, wal_id, |found| {
        read.add(found);
        Ok::<(), Infallible>(())
    });
    read
}

fn walk<S: Source, E: From<S::Error>>(
    mut source: S,
    wal_id: &[u8; WAL_ID_LEN],
    mut visit: impl FnMut(Found) -> Result<(), E>,
) -> Result<(), E> {
    let mut offset = 0_usize;
    let mut previous_lsn: Option<u64> = None;
    let mut damaged = None;

    while offset < source.len() {
        let offset_u64 = u64::try_from(offset).unwrap_or(u64::MAX);
        match decode_record(source.window(offset)?, offset_u64, wal_id) {
            Ok((record, consumed)) => {
                if let Some(previous) = previous_lsn {
                    let Some(expected) = previous.checked_add(1) else {
                        damaged = Some(Corruption {
                            offset: offset_u64,
                            error: WalError::LsnExhausted { found: previous },
                        });
                        break;
                    };
                    if record.lsn != expected {
                        damaged = Some(Corruption {
                            offset: offset_u64,
                            error: WalError::UnexpectedLsn {
                                expected,
                                found: record.lsn,
                            },
                        });
                        break;
                    }
                }
                previous_lsn = Some(record.lsn);
                visit(Found::Next(record))?;
                offset = offset.saturating_add(consumed);
            }
            Err(error) => {
                damaged = Some(Corruption {
                    offset: offset_u64,
                    error,
                });
                break;
            }
        }
    }

    let Some(corruption) = damaged else {
        return Ok(());
    };
    let mut position = offset.saturating_add(1);
    let mut last_lsn = previous_lsn;
    visit(Found::Damage(corruption))?;
    while !(position..source.len()).is_empty() {
        let position_u64 = u64::try_from(position).unwrap_or(u64::MAX);
        match decode_record(source.window(position)?, position_u64, wal_id) {
            Ok((record, consumed)) if last_lsn.is_none_or(|seen| record.lsn > seen) => {
                last_lsn = Some(record.lsn);
                visit(Found::AfterDamage(FoundRecord {
                    offset: position_u64,
                    record,
                }))?;
                position = position.saturating_add(consumed);
            }
            _ => position = position.saturating_add(1),
        }
    }
    Ok(())
}

pub fn decode_record(
    bytes: &[u8],
    offset: u64,
    wal_id: &[u8; WAL_ID_LEN],
) -> Result<(Record, usize), WalError> {
    if bytes.len() < MIN_RECORD_LEN {
        return Err(WalError::Truncated {
            expected: MIN_RECORD_LEN,
            available: bytes.len(),
        });
    }
    if !bytes.starts_with(&RECORD_MAGIC) {
        return Err(WalError::BadMagic);
    }
    let (_, after_magic) = bytes.split_at(4);
    let (length_bytes, _) = after_magic.split_at(4);
    let declared = usize::try_from(read_u32_le(length_bytes)).unwrap_or(usize::MAX);
    if !(MIN_RECORD_LEN..=MAX_RECORD_LEN).contains(&declared) {
        return Err(WalError::InvalidLength { len: declared });
    }
    if bytes.len() < declared {
        return Err(WalError::Truncated {
            expected: declared,
            available: bytes.len(),
        });
    }
    let (record, _) = bytes.split_at(declared);
    let body_end = declared.saturating_sub(CHECKSUM_LEN);
    let (content, checksum_bytes) = record.split_at(body_end);
    let mut expected_raw = [0_u8; CHECKSUM_LEN];
    expected_raw.copy_from_slice(checksum_bytes);
    let expected = u32::from_le_bytes(expected_raw);
    let actual = record_checksum(wal_id, offset, content);
    #[cfg(feature = "test-breakage")]
    let omit = breakage::armed(Breakage::OmittedChecksum);
    #[cfg(not(feature = "test-breakage"))]
    let omit = false;
    if !omit && expected != actual {
        return Err(WalError::ChecksumMismatch { expected, actual });
    }

    let (header, payload) = content.split_at(HEADER_SIZE);
    let (_, after_magic) = header.split_at(4);
    let (_, after_length) = after_magic.split_at(4);
    let (lsn_bytes, after_lsn) = after_length.split_at(8);
    let (tx_bytes, after_tx) = after_lsn.split_at(8);
    let (kind_bytes, reserved_bytes) = after_tx.split_at(1);
    let [kind] = kind_bytes else {
        return Err(WalError::InvalidLength { len: declared });
    };
    if let Some((index, _)) = reserved_bytes
        .iter()
        .enumerate()
        .find(|(_, byte)| **byte != 0)
    {
        return Err(WalError::NonZeroReserved {
            offset: RESERVED_START.saturating_add(index),
        });
    }

    let lsn = read_u64_le(lsn_bytes);
    let tx_id = read_u64_le(tx_bytes);
    let body = parse_body(*kind, payload)?;
    Ok((Record { lsn, tx_id, body }, declared))
}

enum ValidatedBody<'a> {
    Begin {
        goal: &'a str,
        goal_len: u16,
        confirmed_through: u64,
    },
    Put {
        key: &'a [u8],
        key_len: u16,
        value: &'a [u8],
        value_len: u16,
    },
    Delete {
        key: &'a [u8],
        key_len: u16,
    },
    Commit {
        commit_time: u64,
        change_count: u32,
    },
}

impl<'a> ValidatedBody<'a> {
    fn new(body: RecordBodyRef<'a>) -> Result<Self, WalError> {
        match body {
            RecordBodyRef::Begin {
                goal,
                confirmed_through,
            } => {
                let chars = goal.chars().count();
                if chars > MAX_GOAL_CHARS {
                    return Err(WalError::GoalTooManyChars { chars });
                }
                let bytes = goal.len();
                let goal_len = match u16::try_from(bytes) {
                    Ok(len) if usize::from(len) <= MAX_GOAL_BYTES => len,
                    _ => return Err(WalError::GoalTooLong { bytes }),
                };
                Ok(Self::Begin {
                    goal,
                    goal_len,
                    confirmed_through,
                })
            }
            RecordBodyRef::Put { key, value } => Ok(Self::Put {
                key,
                key_len: checked_key_len(key)?,
                value,
                value_len: checked_value_len(value)?,
            }),
            RecordBodyRef::Delete { key } => Ok(Self::Delete {
                key,
                key_len: checked_key_len(key)?,
            }),
            RecordBodyRef::Commit {
                commit_time,
                change_count,
            } => {
                check_change_count(change_count)?;
                Ok(Self::Commit {
                    commit_time,
                    change_count,
                })
            }
        }
    }

    fn kind(&self) -> u8 {
        match self {
            Self::Begin { .. } => TYPE_BEGIN,
            Self::Put { .. } => TYPE_PUT,
            Self::Delete { .. } => TYPE_DELETE,
            Self::Commit { .. } => TYPE_COMMIT,
        }
    }

    fn payload_len(&self) -> usize {
        match self {
            Self::Begin { goal, .. } => 10_usize.saturating_add(goal.len()),
            Self::Put { key, value, .. } => 4_usize
                .saturating_add(key.len())
                .saturating_add(value.len()),
            Self::Delete { key, .. } => 2_usize.saturating_add(key.len()),
            Self::Commit { .. } => 12,
        }
    }

    fn write_to(&self, out: &mut Vec<u8>) {
        match self {
            Self::Begin {
                goal,
                goal_len,
                confirmed_through,
            } => {
                out.extend_from_slice(&confirmed_through.to_le_bytes());
                out.extend_from_slice(&goal_len.to_le_bytes());
                out.extend_from_slice(goal.as_bytes());
            }
            Self::Put {
                key,
                key_len,
                value,
                value_len,
            } => {
                out.extend_from_slice(&key_len.to_le_bytes());
                out.extend_from_slice(&value_len.to_le_bytes());
                out.extend_from_slice(key);
                out.extend_from_slice(value);
            }
            Self::Delete { key, key_len } => {
                out.extend_from_slice(&key_len.to_le_bytes());
                out.extend_from_slice(key);
            }
            Self::Commit {
                commit_time,
                change_count,
            } => {
                out.extend_from_slice(&commit_time.to_le_bytes());
                out.extend_from_slice(&change_count.to_le_bytes());
            }
        }
    }
}

fn checked_total_len(payload_len: usize) -> Result<(usize, u32), WalError> {
    let total = HEADER_SIZE
        .saturating_add(payload_len)
        .saturating_add(CHECKSUM_LEN);
    let Ok(total_u32) = u32::try_from(total) else {
        return Err(WalError::InvalidLength { len: total });
    };
    Ok((total, total_u32))
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal helper writes the pre-validated WAL record header, body and checksum without re-validating"
)]
fn encode_validated_into(
    out: &mut Vec<u8>,
    lsn: u64,
    tx_id: u64,
    body: &ValidatedBody<'_>,
    total: usize,
    total_u32: u32,
    offset: u64,
    wal_id: &[u8; WAL_ID_LEN],
) {
    let start = out.len();
    out.reserve(total);
    out.extend_from_slice(&RECORD_MAGIC);
    out.extend_from_slice(&total_u32.to_le_bytes());
    out.extend_from_slice(&lsn.to_le_bytes());
    out.extend_from_slice(&tx_id.to_le_bytes());
    out.push(body.kind());
    out.extend_from_slice(&[0; HEADER_SIZE - RESERVED_START]);
    body.write_to(out);
    #[cfg(feature = "test-breakage")]
    let omit = breakage::armed(Breakage::OmittedChecksum);
    #[cfg(not(feature = "test-breakage"))]
    let omit = false;
    if omit {
        out.extend_from_slice(&[0; CHECKSUM_LEN]);
    } else {
        let (_, content) = out.split_at(start);
        let checksum = record_checksum(wal_id, offset, content);
        out.extend_from_slice(&checksum.to_le_bytes());
    }
}

fn checked_key_len(key: &[u8]) -> Result<u16, WalError> {
    match u16::try_from(key.len()) {
        Ok(len) if usize::from(len) <= MAX_KEY_LEN => Ok(len),
        _ => Err(WalError::KeyTooLong { len: key.len() }),
    }
}

fn checked_value_len(value: &[u8]) -> Result<u16, WalError> {
    match u16::try_from(value.len()) {
        Ok(len) if usize::from(len) <= MAX_VALUE_LEN => Ok(len),
        _ => Err(WalError::ValueTooLong { len: value.len() }),
    }
}

fn check_change_count(count: u32) -> Result<(), WalError> {
    let limit = u32::try_from(MAX_TX_CHANGES).unwrap_or(u32::MAX);
    if count > limit {
        return Err(WalError::TooManyChanges { count });
    }
    Ok(())
}

fn parse_body(kind: u8, payload: &[u8]) -> Result<RecordBody, WalError> {
    match kind {
        TYPE_BEGIN => parse_begin(payload),
        TYPE_PUT => parse_put(payload),
        TYPE_DELETE => parse_delete(payload),
        TYPE_COMMIT => parse_commit(payload),
        raw => Err(WalError::UnknownType { raw }),
    }
}

fn parse_begin(payload: &[u8]) -> Result<RecordBody, WalError> {
    const KIND: &str = "Begin";
    const MIN: usize = 10;
    if payload.len() < MIN {
        return Err(WalError::InvalidPayload {
            kind: KIND,
            expected: MIN,
            actual: payload.len(),
        });
    }
    let (header, goal_bytes) = payload.split_at(MIN);
    let (confirmed_bytes, goal_len_bytes) = header.split_at(8);
    let confirmed_through = read_u64_le(confirmed_bytes);
    let goal_len = usize::from(read_u16_le(goal_len_bytes));
    if goal_len > MAX_GOAL_BYTES {
        return Err(WalError::GoalTooLong { bytes: goal_len });
    }
    let expected = MIN.saturating_add(goal_len);
    if payload.len() != expected {
        return Err(WalError::InvalidPayload {
            kind: KIND,
            expected,
            actual: payload.len(),
        });
    }
    let Ok(goal) = std::str::from_utf8(goal_bytes) else {
        return Err(WalError::InvalidUtf8);
    };
    let chars = goal.chars().count();
    if chars > MAX_GOAL_CHARS {
        return Err(WalError::GoalTooManyChars { chars });
    }
    Ok(RecordBody::Begin {
        goal: goal.to_owned(),
        confirmed_through,
    })
}

fn parse_put(payload: &[u8]) -> Result<RecordBody, WalError> {
    const KIND: &str = "Put";
    const MIN: usize = 4;
    if payload.len() < MIN {
        return Err(WalError::InvalidPayload {
            kind: KIND,
            expected: MIN,
            actual: payload.len(),
        });
    }
    let (lengths, rest) = payload.split_at(MIN);
    let (key_len_bytes, value_len_bytes) = lengths.split_at(2);
    let key_len = usize::from(read_u16_le(key_len_bytes));
    let value_len = usize::from(read_u16_le(value_len_bytes));
    if key_len > MAX_KEY_LEN {
        return Err(WalError::KeyTooLong { len: key_len });
    }
    if value_len > MAX_VALUE_LEN {
        return Err(WalError::ValueTooLong { len: value_len });
    }
    let expected = MIN.saturating_add(key_len).saturating_add(value_len);
    if payload.len() != expected {
        return Err(WalError::InvalidPayload {
            kind: KIND,
            expected,
            actual: payload.len(),
        });
    }
    let (key, value) = rest.split_at(key_len);
    Ok(RecordBody::Put {
        key: key.to_vec(),
        value: value.to_vec(),
    })
}

fn parse_delete(payload: &[u8]) -> Result<RecordBody, WalError> {
    const KIND: &str = "Delete";
    const MIN: usize = 2;
    if payload.len() < MIN {
        return Err(WalError::InvalidPayload {
            kind: KIND,
            expected: MIN,
            actual: payload.len(),
        });
    }
    let (key_len_bytes, key) = payload.split_at(MIN);
    let key_len = usize::from(read_u16_le(key_len_bytes));
    if key_len > MAX_KEY_LEN {
        return Err(WalError::KeyTooLong { len: key_len });
    }
    let expected = MIN.saturating_add(key_len);
    if payload.len() != expected {
        return Err(WalError::InvalidPayload {
            kind: KIND,
            expected,
            actual: payload.len(),
        });
    }
    Ok(RecordBody::Delete { key: key.to_vec() })
}

fn parse_commit(payload: &[u8]) -> Result<RecordBody, WalError> {
    const KIND: &str = "Commit";
    const EXPECTED: usize = 12;
    if payload.len() != EXPECTED {
        return Err(WalError::InvalidPayload {
            kind: KIND,
            expected: EXPECTED,
            actual: payload.len(),
        });
    }
    let (time_bytes, count_bytes) = payload.split_at(8);
    let change_count = read_u32_le(count_bytes);
    check_change_count(change_count)?;
    Ok(RecordBody::Commit {
        commit_time: read_u64_le(time_bytes),
        change_count,
    })
}

fn record_checksum(wal_id: &[u8; WAL_ID_LEN], offset: u64, content: &[u8]) -> u32 {
    let offset_bytes = offset.to_le_bytes();
    crc32c_parts(&[wal_id, &offset_bytes, content])
}

fn read_u16_le(bytes: &[u8]) -> u16 {
    let mut raw = [0_u8; 2];
    raw.copy_from_slice(bytes);
    u16::from_le_bytes(raw)
}

fn read_u32_le(bytes: &[u8]) -> u32 {
    let mut raw = [0_u8; 4];
    raw.copy_from_slice(bytes);
    u32::from_le_bytes(raw)
}

fn read_u64_le(bytes: &[u8]) -> u64 {
    let mut raw = [0_u8; 8];
    raw.copy_from_slice(bytes);
    u64::from_le_bytes(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoded_record_len_hint_matches_exact_length() {
        let cases = [
            RecordBodyRef::Begin {
                goal: "hint check",
                confirmed_through: 7,
            },
            RecordBodyRef::Put {
                key: b"key",
                value: b"value-bytes",
            },
            RecordBodyRef::Delete { key: b"gone" },
            RecordBodyRef::Commit {
                commit_time: 99,
                change_count: 2,
            },
        ];
        for body in cases {
            let exact = RecordRef {
                lsn: 1,
                tx_id: 1,
                body,
            }
            .encoded_len()
            .unwrap();
            assert_eq!(encoded_record_len_hint(body), exact);
        }
    }
}
