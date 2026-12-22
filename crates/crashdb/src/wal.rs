//! Format dziennika `data.wal` i jego czytanie (`docs/PROJEKT.md`, sekcje 3 i 5).
//!
//! Rekordy leżą jeden za drugim od początku pliku. Każdy ma stały nagłówek,
//! treść zależną od typu i sumę kontrolną CRC32C (decyzja 0016).
//! Wszystkie liczby wielobajtowe są w kolejności little-endian.
//!
//! ## Nagłówek (32 B)
//!
//! - `0..4`: magic `b"CRWL"`
//! - `4..8`: całkowita długość rekordu w bajtach (`u32`), razem z nagłówkiem i sumą
//! - `8..16`: numer następny w kolejności (LSN, `u64`)
//! - `16..24`: numer transakcji (`u64`)
//! - `24`: typ rekordu (`1` = `Begin`, `2` = `Put`, `3` = `Delete`, `4` = `Commit`)
//! - `25..32`: zarezerwowane (`0`)
//!
//! ## Treść rekordu
//!
//! - `Begin`: `confirmed_through` (`u64`), długość celu (`u16`), cel (UTF-8)
//! - `Put`: długość klucza (`u16`), długość wartości (`u16`), klucz, wartość
//! - `Delete`: długość klucza (`u16`), klucz
//! - `Commit`: czas zatwierdzenia (`u64`, sekundy unixowe), liczba zmian (`u32`)
//!
//! ## Suma kontrolna (4 B na końcu)
//!
//! CRC32C z `wal_id` (16 B z superblocku), pozycji rekordu w pliku (`u64`) i
//! wszystkich bajtów rekordu przed sumą. Pozycja wiąże rekord z miejscem, więc
//! bajty rekordu ukryte w wartości klucza nie zostaną uznane za prawdziwy rekord.

use std::error::Error;
use std::fmt;
use std::io;

use crate::checksum::crc32c;
use crate::disk::DiskFile;
use crate::format::WAL_ID_LEN;
use crate::tree::{MAX_KEY_LEN, MAX_VALUE_LEN};

/// Nazwa pliku dziennika w katalogu bazy.
pub const WAL_FILE: &str = "data.wal";

/// Największa liczba zmian w jednej transakcji (decyzja 0009).
pub const MAX_TX_CHANGES: usize = 1000;

/// Największa liczba znaków celu transakcji (decyzja 0009).
pub const MAX_GOAL_CHARS: usize = 500;

/// Największa długość celu w bajtach UTF-8 (decyzja 0009).
pub const MAX_GOAL_BYTES: usize = 1000;

/// Znacznik początku poprawnego rekordu.
pub const RECORD_MAGIC: [u8; 4] = *b"CRWL";

/// Rozmiar nagłówka rekordu w bajtach.
pub const HEADER_SIZE: usize = 32;

/// Rozmiar sumy kontrolnej na końcu rekordu.
pub const CHECKSUM_LEN: usize = 4;

/// Najmniejszy możliwy poprawny rekord: nagłówek i sama suma.
pub const MIN_RECORD_LEN: usize = HEADER_SIZE + CHECKSUM_LEN;

/// Największy możliwy poprawny rekord: `Put` z maksymalnym kluczem i wartością.
pub const MAX_RECORD_LEN: usize = HEADER_SIZE + 4 + MAX_KEY_LEN + MAX_VALUE_LEN + CHECKSUM_LEN;

/// Kod typu rekordu `Begin`.
pub const TYPE_BEGIN: u8 = 1;
/// Kod typu rekordu `Put`.
pub const TYPE_PUT: u8 = 2;
/// Kod typu rekordu `Delete`.
pub const TYPE_DELETE: u8 = 3;
/// Kod typu rekordu `Commit`.
pub const TYPE_COMMIT: u8 = 4;

const RESERVED_START: usize = 25;

/// Treść rekordu dziennika.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordBody {
    /// Otwarcie transakcji: cel i ostatnia potwierdzona transakcja.
    Begin {
        goal: String,
        confirmed_through: u64,
    },
    /// Zapis klucza i wartości.
    Put { key: Vec<u8>, value: Vec<u8> },
    /// Usunięcie klucza.
    Delete { key: Vec<u8> },
    /// Zatwierdzenie transakcji: czas i liczba zmian.
    Commit { commit_time: u64, change_count: u32 },
}

/// Rekord dziennika przed zakodowaniem albo po odczytaniu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub lsn: u64,
    pub tx_id: u64,
    pub body: RecordBody,
}

impl Record {
    /// Koduje rekord do bajtów dziennika. `offset` to jego pozycja w pliku.
    pub fn encode(&self, offset: u64, wal_id: &[u8; WAL_ID_LEN]) -> Result<Vec<u8>, WalError> {
        let payload = encode_payload(&self.body)?;
        let total = HEADER_SIZE
            .saturating_add(payload.len())
            .saturating_add(CHECKSUM_LEN);
        let Ok(total_u32) = u32::try_from(total) else {
            return Err(WalError::InvalidLength { len: total });
        };
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&RECORD_MAGIC);
        out.extend_from_slice(&total_u32.to_le_bytes());
        out.extend_from_slice(&self.lsn.to_le_bytes());
        out.extend_from_slice(&self.tx_id.to_le_bytes());
        out.push(body_type(&self.body));
        out.extend_from_slice(&[0; HEADER_SIZE - RESERVED_START]);
        out.extend_from_slice(&payload);
        let checksum = record_checksum(wal_id, offset, &out);
        out.extend_from_slice(&checksum.to_le_bytes());
        Ok(out)
    }
}

/// Błąd formatu rekordu albo niewłaściwej wartości do zakodowania.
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
                    "klucz ma {len} B, a limit to {MAX_KEY_LEN} B (za dużo o {excess} B)"
                )
            }
            Self::ValueTooLong { len } => {
                let excess = len.saturating_sub(MAX_VALUE_LEN);
                write!(
                    f,
                    "wartość ma {len} B, a limit to {MAX_VALUE_LEN} B (za dużo o {excess} B)"
                )
            }
            Self::GoalTooManyChars { chars } => {
                let excess = chars.saturating_sub(MAX_GOAL_CHARS);
                write!(
                    f,
                    "cel ma {chars} znaków, a limit to {MAX_GOAL_CHARS} (za dużo o {excess})"
                )
            }
            Self::GoalTooLong { bytes } => {
                let excess = bytes.saturating_sub(MAX_GOAL_BYTES);
                write!(
                    f,
                    "cel ma {bytes} B, a limit to {MAX_GOAL_BYTES} B (za dużo o {excess} B)"
                )
            }
            Self::TooManyChanges { count } => {
                write!(
                    f,
                    "transakcja ma {count} zmian, a limit to {MAX_TX_CHANGES}"
                )
            }
            Self::InvalidUtf8 => write!(f, "cel nie jest poprawnym tekstem UTF-8"),
            Self::BadMagic => write!(f, "nieprawidłowy znacznik początku rekordu"),
            Self::InvalidLength { len } => {
                write!(f, "nieprawidłowa długość rekordu: {len} B")
            }
            Self::Truncated {
                expected,
                available,
            } => write!(
                f,
                "rekord ucięty: potrzeba {expected} B, jest {available} B"
            ),
            Self::NonZeroReserved { offset } => {
                write!(
                    f,
                    "niezerowy bajt zarezerwowany rekordu na pozycji {offset}"
                )
            }
            Self::ChecksumMismatch { expected, actual } => write!(
                f,
                "niezgodna suma kontrolna rekordu: oczekiwano {expected:#010x}, otrzymano {actual:#010x}"
            ),
            Self::UnknownType { raw } => write!(f, "nieznany typ rekordu: {raw}"),
            Self::InvalidPayload {
                kind,
                expected,
                actual,
            } => write!(
                f,
                "zła treść rekordu {kind}: oczekiwano {expected} B, otrzymano {actual} B"
            ),
            Self::UnexpectedLsn { expected, found } => {
                write!(f, "oczekiwano LSN {expected}, otrzymano {found}")
            }
            Self::LsnExhausted { found } => write!(
                f,
                "nie ma następnego LSN po {found}: numer właśnie się skończył"
            ),
        }
    }
}

impl Error for WalError {}

/// Poprawny rekord znaleziony za pierwszym uszkodzeniem dziennika.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundRecord {
    pub offset: u64,
    pub record: Record,
}

/// Pierwsze uszkodzenie dziennika: pozycja i przyczyna.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Corruption {
    pub offset: u64,
    pub error: WalError,
}

/// Wynik odczytu dziennika.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalRead {
    /// Poprawne rekordy od początku pliku, po kolei.
    pub records: Vec<Record>,
    /// Pierwsze uszkodzenie albo `None`, gdy plik kończy się czysto.
    pub damaged: Option<Corruption>,
    /// Poprawne rekordy znalezione bajt po bajcie za pierwszym uszkodzeniem.
    pub after_damage: Vec<FoundRecord>,
}

impl JournalRead {
    /// Najwyższe pole „potwierdzone do N” ze wszystkich znalezionych rekordów.
    ///
    /// Domyślnie `0`, gdy dziennik nie ma żadnego rekordu `Begin`.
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

/// Czytuje dziennik z pliku przez bramkę dyskową.
pub fn read(file: &impl DiskFile, wal_id: &[u8; WAL_ID_LEN]) -> io::Result<JournalRead> {
    let len = file.len()?;
    let size =
        usize::try_from(len).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    let mut bytes = vec![0; size];
    file.read_exact_at(0, &mut bytes)?;
    Ok(read_bytes(&bytes, wal_id))
}

/// Czyta dziennik z gotowych bajtów.
///
/// Rekordy są sprawdzane po kolei aż do pierwszego uszkodzenia albo końca
/// pliku. Potem cała reszta jest przeszukiwana bajt po bajcie w poszukiwaniu
/// poprawnych rekordów, których nie wolno wykonać, ale trzeba o nich wiedzieć.
pub fn read_bytes(bytes: &[u8], wal_id: &[u8; WAL_ID_LEN]) -> JournalRead {
    let mut records = Vec::new();
    let mut offset = 0_usize;
    let mut previous_lsn: Option<u64> = None;
    let mut damaged = None;

    while offset < bytes.len() {
        let offset_u64 = u64::try_from(offset).unwrap_or(u64::MAX);
        let rest = bytes.get(offset..).unwrap_or_default();
        match decode_record(rest, offset_u64, wal_id) {
            Ok((record, consumed)) => {
                if let Some(previous) = previous_lsn {
                    let Some(expected) = previous.checked_add(1) else {
                        damaged = Some(Corruption {
                            offset: offset_u64,
                            error: WalError::LsnExhausted { found: record.lsn },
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
                records.push(record);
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

    let mut after_damage = Vec::new();
    if let Some(corruption) = &damaged {
        let damage_at = usize::try_from(corruption.offset).unwrap_or(bytes.len());
        let mut position = damage_at.saturating_add(1);
        let mut last_lsn = previous_lsn;
        while let Some(rest) = bytes.get(position..) {
            if rest.is_empty() {
                break;
            }
            let position_u64 = u64::try_from(position).unwrap_or(u64::MAX);
            match decode_record(rest, position_u64, wal_id) {
                Ok((record, consumed)) if last_lsn.is_none_or(|seen| record.lsn > seen) => {
                    last_lsn = Some(record.lsn);
                    after_damage.push(FoundRecord {
                        offset: position_u64,
                        record,
                    });
                    position = position.saturating_add(consumed);
                }
                _ => position = position.saturating_add(1),
            }
        }
    }

    JournalRead {
        records,
        damaged,
        after_damage,
    }
}

/// Koduje i sprawdza jeden rekord. Zwraca rekord i liczbę zużytych bajtów.
///
/// Bajty za rekordem są dozwolone: to początek następnego rekordu.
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
    if expected != actual {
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

fn encode_payload(body: &RecordBody) -> Result<Vec<u8>, WalError> {
    match body {
        RecordBody::Begin {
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
            let mut out = Vec::with_capacity(10_usize.saturating_add(bytes));
            out.extend_from_slice(&confirmed_through.to_le_bytes());
            out.extend_from_slice(&goal_len.to_le_bytes());
            out.extend_from_slice(goal.as_bytes());
            Ok(out)
        }
        RecordBody::Put { key, value } => {
            let key_len = checked_key_len(key)?;
            let value_len = checked_value_len(value)?;
            let mut out = Vec::with_capacity(
                4_usize
                    .saturating_add(key.len())
                    .saturating_add(value.len()),
            );
            out.extend_from_slice(&key_len.to_le_bytes());
            out.extend_from_slice(&value_len.to_le_bytes());
            out.extend_from_slice(key);
            out.extend_from_slice(value);
            Ok(out)
        }
        RecordBody::Delete { key } => {
            let key_len = checked_key_len(key)?;
            let mut out = Vec::with_capacity(2_usize.saturating_add(key.len()));
            out.extend_from_slice(&key_len.to_le_bytes());
            out.extend_from_slice(key);
            Ok(out)
        }
        RecordBody::Commit {
            commit_time,
            change_count,
        } => {
            check_change_count(*change_count)?;
            let mut out = Vec::with_capacity(12);
            out.extend_from_slice(&commit_time.to_le_bytes());
            out.extend_from_slice(&change_count.to_le_bytes());
            Ok(out)
        }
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

fn body_type(body: &RecordBody) -> u8 {
    match body {
        RecordBody::Begin { .. } => TYPE_BEGIN,
        RecordBody::Put { .. } => TYPE_PUT,
        RecordBody::Delete { .. } => TYPE_DELETE,
        RecordBody::Commit { .. } => TYPE_COMMIT,
    }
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
    let mut input = Vec::with_capacity(WAL_ID_LEN.saturating_add(8).saturating_add(content.len()));
    input.extend_from_slice(wal_id);
    input.extend_from_slice(&offset.to_le_bytes());
    input.extend_from_slice(content);
    crc32c(&input)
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
