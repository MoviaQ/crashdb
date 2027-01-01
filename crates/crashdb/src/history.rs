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

const TX_ID_WIDTH: usize = 20;

const INDEX_MIN_WIDTH: usize = 4;

const INDEX_MAX_WIDTH: usize = 10;

pub(crate) const MAX_KEY_LEN: usize = HISTORY_PREFIX.len() + TX_ID_WIDTH + 1 + INDEX_MAX_WIDTH;

pub const NOT_FOUND_MESSAGE: &str = "No entry: the key was never changed, the change is older than the stored history, or it had no goal.";

pub fn is_reserved_key(key: &[u8]) -> bool {
    key.starts_with(HISTORY_PREFIX)
}

fn format_tx_id(mut value: u64) -> [u8; TX_ID_WIDTH] {
    let mut digits = [b'0'; TX_ID_WIDTH];
    for slot in digits.iter_mut().rev() {
        let digit = u8::try_from(value % 10).unwrap_or(0);
        *slot = b'0'.wrapping_add(digit);
        value /= 10;
    }
    digits
}

fn format_index(mut value: u32) -> ([u8; INDEX_MAX_WIDTH], usize) {
    let mut digits = [b'0'; INDEX_MAX_WIDTH];
    let mut start = INDEX_MAX_WIDTH;
    for (written, slot) in digits.iter_mut().rev().enumerate() {
        if value == 0 && written >= INDEX_MIN_WIDTH {
            break;
        }
        let digit = u8::try_from(value % 10).unwrap_or(0);
        *slot = b'0'.wrapping_add(digit);
        value /= 10;
        start = start.saturating_sub(1);
    }
    (digits, start)
}

fn key_with_tx_digits(tx_digits: &[u8; TX_ID_WIDTH], suffix: &[u8]) -> Vec<u8> {
    let mut key = Vec::with_capacity(
        HISTORY_PREFIX
            .len()
            .saturating_add(TX_ID_WIDTH)
            .saturating_add(suffix.len()),
    );
    key.extend_from_slice(HISTORY_PREFIX);
    key.extend_from_slice(tx_digits);
    key.extend_from_slice(suffix);
    key
}

pub fn entry_key(tx_id: u64, index: u32) -> Vec<u8> {
    let tx_digits = format_tx_id(tx_id);
    let (idx_digits, start) = format_index(index);
    let idx_slice = idx_digits.get(start..).unwrap_or(&[]);
    let mut key = Vec::with_capacity(
        HISTORY_PREFIX
            .len()
            .saturating_add(TX_ID_WIDTH)
            .saturating_add(1)
            .saturating_add(idx_slice.len()),
    );
    key.extend_from_slice(HISTORY_PREFIX);
    key.extend_from_slice(&tx_digits);
    key.push(b'/');
    key.extend_from_slice(idx_slice);
    key
}

pub fn header_key(tx_id: u64) -> Vec<u8> {
    let tx_digits = format_tx_id(tx_id);
    key_with_tx_digits(&tx_digits, b"/0000")
}

pub fn is_header_key(key: &[u8]) -> bool {
    let Some(rest) = key.strip_prefix(HISTORY_PREFIX) else {
        return false;
    };
    let Some(digits) = rest.strip_suffix(b"/0000") else {
        return false;
    };
    digits.len() == TX_ID_WIDTH && digits.iter().all(u8::is_ascii_digit)
}

pub fn tx_key_range(tx_id: u64) -> (Vec<u8>, Vec<u8>) {
    let tx_digits = format_tx_id(tx_id);
    let start = key_with_tx_digits(&tx_digits, b"/");
    let end = key_with_tx_digits(&tx_digits, b"0");
    (start, end)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry {
    pub tx_id: u64,
    pub commit_time: u64,
    pub goal: String,
}

pub(crate) fn encode_header_value(commit_time: u64, goal: &str) -> Result<Vec<u8>, HistoryError> {
    let chars = goal.chars().count();
    if chars > MAX_GOAL_CHARS {
        return Err(HistoryError::GoalTooManyChars { chars });
    }
    let bytes = goal.len();
    if bytes > MAX_GOAL_BYTES {
        return Err(HistoryError::GoalTooLong { bytes });
    }
    let Ok(goal_len) = u16::try_from(bytes) else {
        return Err(HistoryError::GoalTooLong { bytes });
    };
    let total = HEADER_MIN_LEN.saturating_add(bytes);
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&HISTORY_FORMAT_VERSION.to_le_bytes());
    out.extend_from_slice(&commit_time.to_le_bytes());
    out.extend_from_slice(&goal_len.to_le_bytes());
    out.extend_from_slice(goal.as_bytes());
    Ok(out)
}

impl HistoryEntry {
    pub fn encode_value(&self) -> Result<Vec<u8>, HistoryError> {
        encode_header_value(self.commit_time, &self.goal)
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

#[cfg(test)]
mod tests {
    use super::{MAX_KEY_LEN, entry_key};

    #[test]
    fn max_key_len_matches_widest_entry_key() {
        assert_eq!(entry_key(u64::MAX, u32::MAX).len(), MAX_KEY_LEN);
    }
}
