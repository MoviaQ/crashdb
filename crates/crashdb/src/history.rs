use std::error::Error;
use std::fmt;

use crate::wal::{MAX_GOAL_BYTES, MAX_GOAL_CHARS};

pub const HISTORY_PREFIX: &[u8] = b"_history/";

pub const HISTORY_FORMAT_VERSION: u32 = 1;

pub const HEADER_ENTRY: u32 = 0;

const HEADER_MIN_LEN: usize = 14;

const VERSION_LEN: usize = 4;

const TIME_LEN: usize = 8;

const GOAL_LEN_BYTES: usize = 2;

pub const NOT_FOUND_MESSAGE: &str = "No entry: the key was never changed, the change is older than the stored history, or it had no goal.";

pub fn is_reserved_key(key: &[u8]) -> bool {
    key.starts_with(HISTORY_PREFIX)
}

pub fn entry_key(tx_id: u64, index: u32) -> Vec<u8> {
    format!("_history/{tx_id:020}/{index:04}").into_bytes()
}

pub fn header_key(tx_id: u64) -> Vec<u8> {
    entry_key(tx_id, HEADER_ENTRY)
}

pub fn is_header_key(key: &[u8]) -> bool {
    let Some(rest) = key.strip_prefix(HISTORY_PREFIX) else {
        return false;
    };
    let Some(digits) = rest.strip_suffix(b"/0000") else {
        return false;
    };
    digits.len() == 20 && digits.iter().all(u8::is_ascii_digit)
}

pub fn tx_key_range(tx_id: u64) -> (Vec<u8>, Vec<u8>) {
    let start = format!("_history/{tx_id:020}/").into_bytes();
    let end = format!("_history/{tx_id:020}0").into_bytes();
    (start, end)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry {
    pub tx_id: u64,
    pub commit_time: u64,
    pub goal: String,
}

impl HistoryEntry {
    pub fn encode_value(&self) -> Result<Vec<u8>, HistoryError> {
        let chars = self.goal.chars().count();
        if chars > MAX_GOAL_CHARS {
            return Err(HistoryError::GoalTooManyChars { chars });
        }
        let bytes = self.goal.len();
        if bytes > MAX_GOAL_BYTES {
            return Err(HistoryError::GoalTooLong { bytes });
        }
        let Ok(goal_len) = u16::try_from(bytes) else {
            return Err(HistoryError::GoalTooLong { bytes });
        };
        let total = HEADER_MIN_LEN.saturating_add(bytes);
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&HISTORY_FORMAT_VERSION.to_le_bytes());
        out.extend_from_slice(&self.commit_time.to_le_bytes());
        out.extend_from_slice(&goal_len.to_le_bytes());
        out.extend_from_slice(self.goal.as_bytes());
        Ok(out)
    }

    pub fn decode_value(tx_id: u64, bytes: &[u8]) -> Result<Self, HistoryError> {
        if bytes.len() < HEADER_MIN_LEN {
            return Err(HistoryError::InvalidLength {
                expected: HEADER_MIN_LEN,
                actual: bytes.len(),
            });
        }
        let (version_bytes, rest) = bytes.split_at(VERSION_LEN);
        let version = read_u32(version_bytes);
        if version != HISTORY_FORMAT_VERSION {
            return Err(HistoryError::UnsupportedVersion {
                found: version,
                supported: HISTORY_FORMAT_VERSION,
            });
        }
        let (time_bytes, rest) = rest.split_at(TIME_LEN);
        let (goal_len_bytes, goal_bytes) = rest.split_at(GOAL_LEN_BYTES);
        let goal_len = usize::from(read_u16(goal_len_bytes));
        let expected = HEADER_MIN_LEN.saturating_add(goal_len);
        if bytes.len() != expected {
            return Err(HistoryError::InvalidLength {
                expected,
                actual: bytes.len(),
            });
        }
        if goal_len > MAX_GOAL_BYTES {
            return Err(HistoryError::GoalTooLong { bytes: goal_len });
        }
        let Ok(goal) = std::str::from_utf8(goal_bytes) else {
            return Err(HistoryError::InvalidUtf8);
        };
        let chars = goal.chars().count();
        if chars > MAX_GOAL_CHARS {
            return Err(HistoryError::GoalTooManyChars { chars });
        }
        Ok(Self {
            tx_id,
            commit_time: read_u64(time_bytes),
            goal: goal.to_owned(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryAnswer {
    Found(HistoryEntry),
    NotFound,
}

impl fmt::Display for HistoryAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Found(entry) => write!(
                f,
                "changed in transaction {} at unix time {}; goal declared by agent: {:?}",
                entry.tx_id, entry.commit_time, entry.goal
            ),
            Self::NotFound => f.write_str(NOT_FOUND_MESSAGE),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryError {
    InvalidLength { expected: usize, actual: usize },
    UnsupportedVersion { found: u32, supported: u32 },
    InvalidUtf8,
    GoalTooLong { bytes: usize },
    GoalTooManyChars { chars: usize },
}

impl fmt::Display for HistoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLength { expected, actual } => {
                write!(f, "history entry has {actual} B, expected {expected} B")
            }
            Self::UnsupportedVersion { found, supported } => write!(
                f,
                "unsupported history entry format version {found} (supported: {supported})"
            ),
            Self::InvalidUtf8 => write!(f, "history goal is not valid UTF-8"),
            Self::GoalTooLong { bytes } => write!(
                f,
                "history goal has {bytes} B, the limit is {MAX_GOAL_BYTES} B"
            ),
            Self::GoalTooManyChars { chars } => write!(
                f,
                "history goal has {chars} chars, the limit is {MAX_GOAL_CHARS}"
            ),
        }
    }
}

impl Error for HistoryError {}

fn read_u16(bytes: &[u8]) -> u16 {
    let mut raw = [0_u8; 2];
    raw.copy_from_slice(bytes);
    u16::from_le_bytes(raw)
}

fn read_u32(bytes: &[u8]) -> u32 {
    let mut raw = [0_u8; 4];
    raw.copy_from_slice(bytes);
    u32::from_le_bytes(raw)
}

fn read_u64(bytes: &[u8]) -> u64 {
    let mut raw = [0_u8; 8];
    raw.copy_from_slice(bytes);
    u64::from_le_bytes(raw)
}
