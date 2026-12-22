//! Binarny format stron drzewa i superblocku (`docs/PROJEKT.md`, sekcja 3).
//!
//! Wszystkie liczby wielobajtowe są zapisywane w kolejności little-endian.
//! Ostatnie 4 bajty (`4092..4096`) każdej strony i każdego superblocku to
//! suma kontrolna CRC32C obliczona z bajtów `0..4092`.
//!
//! ## Układ strony (`PAGE_SIZE` = 4096 B)
//!
//! - `0..4`: magic `b"CRPG"`
//! - `4`: `page_type` (`1` = `Leaf`, `2` = `Internal`)
//! - `5..8`: zarezerwowane (`0`)
//! - `8..16`: `page_id` (`u64`)
//! - `16..20`: `entry_count` (`u32`)
//! - `20..28`: `generation` (`u64`)
//! - `28..32`: zarezerwowane (`0`)
//! - `32..4092`: treść strony (`PAGE_BODY_SIZE` = 4060 B)
//! - `4092..4096`: suma kontrolna CRC32C (`u32`)
//!
//! ## Układ superblocku (`PAGE_SIZE` = 4096 B)
//!
//! - `0..4`: magic `b"CRSB"`
//! - `4..8`: `format_version` (`u32`, obecnie `1`)
//! - `8..16`: `generation` (`u64`)
//! - `16..24`: `root_page_id` (`u64`)
//! - `24..32`: `page_count` (`u64`)
//! - `32..40`: `checkpoint_tx_id` (`u64`)
//! - `40..48`: `checkpoint_lsn` (`u64`)
//! - `48`: `settings.require_goal` (`0` = false, `1` = true)
//! - `49..56`: zarezerwowane (`0`)
//! - `56..64`: `settings.history_len` (`u64`, domyślnie `100_000`)
//! - `64..80`: `wal_id` (`[u8; 16]`)
//! - `80..4092`: zarezerwowane (`0`)
//! - `4092..4096`: suma kontrolna CRC32C (`u32`)

use std::error::Error;
use std::fmt;

use crate::checksum::crc32c;

/// Rozmiar jednej strony i jednego slotu superblocku w bajtach (4 KB).
pub const PAGE_SIZE: usize = 4096;

/// Rozmiar nagłówka strony w bajtach.
pub const PAGE_HEADER_SIZE: usize = 32;

/// Rozmiar pola sumy kontrolnej na końcu strony i superblocku.
pub const CHECKSUM_SIZE: usize = 4;

/// Liczba bajtów dostępnych na zawartość strony między nagłówkiem a sumą.
pub const PAGE_BODY_SIZE: usize = PAGE_SIZE - PAGE_HEADER_SIZE - CHECKSUM_SIZE;

/// Znacznik początku poprawnej strony.
pub const PAGE_MAGIC: [u8; 4] = *b"CRPG";

/// Znacznik początku poprawnego superblocku.
pub const SUPERBLOCK_MAGIC: [u8; 4] = *b"CRSB";

/// Rozmiar stałego nagłówka superblocku (pola przed zarezerwowanymi zerami).
pub const SUPERBLOCK_HEADER_SIZE: usize = 80;

/// Jedyna obsługiwana obecnie wersja formatu na dysku.
pub const FORMAT_VERSION: u32 = 1;

/// Domyślna długość historii celów w transakcjach (`docs/PROJEKT.md`, sekcja 3).
pub const DEFAULT_HISTORY_LEN: u64 = 100_000;

/// Rozmiar losowego identyfikatora bieżącego dziennika WAL.
pub const WAL_ID_LEN: usize = 16;

const CHECKSUM_OFFSET: usize = PAGE_SIZE - CHECKSUM_SIZE;

/// Typ strony drzewa B+.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageType {
    /// Strona liścia z parami klucz–wartość.
    Leaf,
    /// Strona wewnętrzna z kluczami i numerami potomków.
    Internal,
}

impl PageType {
    fn to_raw(self) -> u8 {
        match self {
            Self::Leaf => 1,
            Self::Internal => 2,
        }
    }

    fn from_raw(raw: u8) -> Result<Self, FormatError> {
        match raw {
            1 => Ok(Self::Leaf),
            2 => Ok(Self::Internal),
            _ => Err(FormatError::InvalidPageType { raw }),
        }
    }
}

/// Błąd dekodowania strony lub superblocku.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormatError {
    InvalidLength {
        kind: &'static str,
        expected: usize,
        actual: usize,
    },
    InvalidMagic {
        kind: &'static str,
    },
    ChecksumMismatch {
        expected: u32,
        actual: u32,
    },
    UnsupportedVersion {
        found: u32,
        supported: u32,
    },
    InvalidPageType {
        raw: u8,
    },
    InvalidSetting {
        name: &'static str,
        raw: u8,
    },
    NonZeroReserved {
        kind: &'static str,
        offset: usize,
    },
    NoValidSuperblock {
        slot_a: Box<FormatError>,
        slot_b: Box<FormatError>,
    },
}

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLength {
                kind,
                expected,
                actual,
            } => write!(
                f,
                "nieprawidłowa długość ({kind}): oczekiwano {expected} B, otrzymano {actual} B"
            ),
            Self::InvalidMagic { kind } => write!(f, "nieprawidłowy znacznik początku ({kind})"),
            Self::ChecksumMismatch { expected, actual } => write!(
                f,
                "niezgodna suma kontrolna: oczekiwano {expected:#010x}, otrzymano {actual:#010x}"
            ),
            Self::UnsupportedVersion { found, supported } => write!(
                f,
                "nieobsługiwana wersja formatu: {found} (obsługiwana: {supported})"
            ),
            Self::InvalidPageType { raw } => write!(f, "nieznany typ strony: {raw}"),
            Self::InvalidSetting { name, raw } => {
                write!(f, "nieprawidłowa wartość ustawienia {name}: {raw}")
            }
            Self::NonZeroReserved { kind, offset } => {
                write!(
                    f,
                    "niezerowy bajt zarezerwowany ({kind}) na pozycji {offset}"
                )
            }
            Self::NoValidSuperblock { slot_a, slot_b } => {
                write!(
                    f,
                    "oba superblocki są uszkodzone: A=({slot_a}), B=({slot_b})"
                )
            }
        }
    }
}

impl Error for FormatError {}

/// Strona drzewa B+ w pamięci, gotowa do zapisu na dysk jako 4096 bajtów.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub page_type: PageType,
    pub page_id: u64,
    pub entry_count: u32,
    pub generation: u64,
    pub body: Box<[u8; PAGE_BODY_SIZE]>,
}

impl Page {
    /// Tworzy nową stronę z wyzerowaną zawartością.
    pub fn new(page_type: PageType, page_id: u64, entry_count: u32, generation: u64) -> Self {
        Self {
            page_type,
            page_id,
            entry_count,
            generation,
            body: Box::new([0u8; PAGE_BODY_SIZE]),
        }
    }

    /// Koduje stronę do przekazanego bufora o rozmiarze `PAGE_SIZE`.
    pub fn encode_into(&self, out: &mut [u8; PAGE_SIZE]) {
        out.fill(0);
        out[0..4].copy_from_slice(&PAGE_MAGIC);
        out[4] = self.page_type.to_raw();
        out[8..16].copy_from_slice(&self.page_id.to_le_bytes());
        out[16..20].copy_from_slice(&self.entry_count.to_le_bytes());
        out[20..28].copy_from_slice(&self.generation.to_le_bytes());
        out[PAGE_HEADER_SIZE..CHECKSUM_OFFSET].copy_from_slice(self.body.as_slice());

        let checksum = crc32c(&out[..CHECKSUM_OFFSET]);
        out[CHECKSUM_OFFSET..].copy_from_slice(&checksum.to_le_bytes());
    }

    /// Koduje stronę do nowej tablicy `PAGE_SIZE` bajtów.
    pub fn encode(&self) -> [u8; PAGE_SIZE] {
        let mut out = [0u8; PAGE_SIZE];
        self.encode_into(&mut out);
        out
    }

    /// Dekoduje i weryfikuje stronę z surowych bajtów.
    pub fn decode(bytes: &[u8]) -> Result<Self, FormatError> {
        const KIND: &str = "strona";
        let buf = require_page_size(bytes, KIND)?;
        check_magic(&buf[0..4], PAGE_MAGIC, KIND)?;
        verify_checksum(buf)?;

        let page_type = PageType::from_raw(buf[4])?;
        check_zero_range(buf, 5, 8, KIND)?;
        check_zero_range(buf, 28, PAGE_HEADER_SIZE, KIND)?;

        let page_id = read_u64_le(&buf[8..16]);
        let entry_count = read_u32_le(&buf[16..20]);
        let generation = read_u64_le(&buf[20..28]);

        let mut body = Box::new([0u8; PAGE_BODY_SIZE]);
        body.copy_from_slice(&buf[PAGE_HEADER_SIZE..CHECKSUM_OFFSET]);

        Ok(Self {
            page_type,
            page_id,
            entry_count,
            generation,
            body,
        })
    }
}

/// Ustawienia bazy przechowywane w superblocku.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    /// Czy każda transakcja zapisująca musi mieć niepusty cel.
    pub require_goal: bool,
    /// Maksymalna liczba transakcji przechowywanych w historii celów.
    pub history_len: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            require_goal: true,
            history_len: DEFAULT_HISTORY_LEN,
        }
    }
}

/// Zakładka (superblock) pliku danych `data.db`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Superblock {
    pub format_version: u32,
    pub generation: u64,
    pub root_page_id: u64,
    pub page_count: u64,
    pub checkpoint_tx_id: u64,
    pub checkpoint_lsn: u64,
    pub settings: Settings,
    pub wal_id: [u8; WAL_ID_LEN],
}

impl Superblock {
    /// Tworzy superblock z bieżącą wersją formatu (`FORMAT_VERSION`).
    pub fn new(
        generation: u64,
        root_page_id: u64,
        page_count: u64,
        checkpoint_tx_id: u64,
        checkpoint_lsn: u64,
        settings: Settings,
        wal_id: [u8; WAL_ID_LEN],
    ) -> Self {
        Self {
            format_version: FORMAT_VERSION,
            generation,
            root_page_id,
            page_count,
            checkpoint_tx_id,
            checkpoint_lsn,
            settings,
            wal_id,
        }
    }

    /// Koduje superblock do przekazanego bufora o rozmiarze `PAGE_SIZE`.
    pub fn encode_into(&self, out: &mut [u8; PAGE_SIZE]) {
        out.fill(0);
        out[0..4].copy_from_slice(&SUPERBLOCK_MAGIC);
        out[4..8].copy_from_slice(&self.format_version.to_le_bytes());
        out[8..16].copy_from_slice(&self.generation.to_le_bytes());
        out[16..24].copy_from_slice(&self.root_page_id.to_le_bytes());
        out[24..32].copy_from_slice(&self.page_count.to_le_bytes());
        out[32..40].copy_from_slice(&self.checkpoint_tx_id.to_le_bytes());
        out[40..48].copy_from_slice(&self.checkpoint_lsn.to_le_bytes());
        out[48] = u8::from(self.settings.require_goal);
        out[56..64].copy_from_slice(&self.settings.history_len.to_le_bytes());
        out[64..80].copy_from_slice(&self.wal_id);

        let checksum = crc32c(&out[..CHECKSUM_OFFSET]);
        out[CHECKSUM_OFFSET..].copy_from_slice(&checksum.to_le_bytes());
    }

    /// Koduje superblock do nowej tablicy `PAGE_SIZE` bajtów.
    pub fn encode(&self) -> [u8; PAGE_SIZE] {
        let mut out = [0u8; PAGE_SIZE];
        self.encode_into(&mut out);
        out
    }

    /// Dekoduje i weryfikuje superblock z surowych bajtów.
    pub fn decode(bytes: &[u8]) -> Result<Self, FormatError> {
        const KIND: &str = "superblock";
        let buf = require_page_size(bytes, KIND)?;
        check_magic(&buf[0..4], SUPERBLOCK_MAGIC, KIND)?;
        verify_checksum(buf)?;

        let format_version = read_u32_le(&buf[4..8]);
        if format_version != FORMAT_VERSION {
            return Err(FormatError::UnsupportedVersion {
                found: format_version,
                supported: FORMAT_VERSION,
            });
        }

        let require_goal = match buf[48] {
            0 => false,
            1 => true,
            raw => {
                return Err(FormatError::InvalidSetting {
                    name: "require_goal",
                    raw,
                });
            }
        };
        check_zero_range(buf, 49, 56, KIND)?;
        check_zero_range(buf, SUPERBLOCK_HEADER_SIZE, CHECKSUM_OFFSET, KIND)?;

        let mut wal_id = [0u8; WAL_ID_LEN];
        wal_id.copy_from_slice(&buf[64..80]);

        Ok(Self {
            format_version,
            generation: read_u64_le(&buf[8..16]),
            root_page_id: read_u64_le(&buf[16..24]),
            page_count: read_u64_le(&buf[24..32]),
            checkpoint_tx_id: read_u64_le(&buf[32..40]),
            checkpoint_lsn: read_u64_le(&buf[40..48]),
            settings: Settings {
                require_goal,
                history_len: read_u64_le(&buf[56..64]),
            },
            wal_id,
        })
    }
}

/// Wybiera poprawny superblock z dwóch slotów, preferując wyższą generację.
///
/// Jeśli którykolwiek poprawnie podpisany sumą kontrolną slot ma nieznaną
/// wersję formatu, zwraca `FormatError::UnsupportedVersion`, zamiast po cichu
/// cofać się do drugiego slotu.
pub fn select_superblock(slot_a: &[u8], slot_b: &[u8]) -> Result<Superblock, FormatError> {
    match (Superblock::decode(slot_a), Superblock::decode(slot_b)) {
        (Ok(a), Ok(b)) => {
            if a.generation >= b.generation {
                Ok(a)
            } else {
                Ok(b)
            }
        }
        (Err(err @ FormatError::UnsupportedVersion { .. }), _)
        | (_, Err(err @ FormatError::UnsupportedVersion { .. })) => Err(err),
        (Ok(a), Err(_)) => Ok(a),
        (Err(_), Ok(b)) => Ok(b),
        (Err(a), Err(b)) => Err(FormatError::NoValidSuperblock {
            slot_a: Box::new(a),
            slot_b: Box::new(b),
        }),
    }
}

fn require_page_size<'a>(
    bytes: &'a [u8],
    kind: &'static str,
) -> Result<&'a [u8; PAGE_SIZE], FormatError> {
    let Ok(page) = bytes.try_into() else {
        return Err(FormatError::InvalidLength {
            kind,
            expected: PAGE_SIZE,
            actual: bytes.len(),
        });
    };
    Ok(page)
}

fn check_magic(slice: &[u8], expected: [u8; 4], kind: &'static str) -> Result<(), FormatError> {
    if slice == expected {
        Ok(())
    } else {
        Err(FormatError::InvalidMagic { kind })
    }
}

fn verify_checksum(buf: &[u8; PAGE_SIZE]) -> Result<(), FormatError> {
    let expected = read_u32_le(&buf[CHECKSUM_OFFSET..]);
    let actual = crc32c(&buf[..CHECKSUM_OFFSET]);
    if actual == expected {
        Ok(())
    } else {
        Err(FormatError::ChecksumMismatch { expected, actual })
    }
}

fn check_zero_range(
    buf: &[u8; PAGE_SIZE],
    start: usize,
    end: usize,
    kind: &'static str,
) -> Result<(), FormatError> {
    let mut range = buf.iter().enumerate().take(end).skip(start);
    match range.find(|&(_, &byte)| byte != 0) {
        Some((offset, _)) => Err(FormatError::NonZeroReserved { kind, offset }),
        None => Ok(()),
    }
}

fn read_u32_le(bytes: &[u8]) -> u32 {
    let mut raw = [0u8; 4];
    raw.copy_from_slice(bytes);
    u32::from_le_bytes(raw)
}

fn read_u64_le(bytes: &[u8]) -> u64 {
    let mut raw = [0u8; 8];
    raw.copy_from_slice(bytes);
    u64::from_le_bytes(raw)
}
