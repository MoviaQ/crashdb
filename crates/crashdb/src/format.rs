use std::error::Error;
use std::fmt;

#[cfg(feature = "test-breakage")]
use crate::breakage::{self, Breakage};
use crate::checksum::crc32c;

pub const PAGE_SIZE: usize = 4096;

pub const PAGE_HEADER_SIZE: usize = 32;

pub const CHECKSUM_SIZE: usize = 4;

pub const PAGE_BODY_SIZE: usize = PAGE_SIZE - PAGE_HEADER_SIZE - CHECKSUM_SIZE;

pub const PAGE_MAGIC: [u8; 4] = *b"CRPG";

pub const SUPERBLOCK_MAGIC: [u8; 4] = *b"CRSB";

pub const SUPERBLOCK_HEADER_SIZE: usize = 80;

pub const FORMAT_VERSION: u32 = 1;

pub const DEFAULT_HISTORY_LEN: u64 = 100_000;

pub const WAL_ID_LEN: usize = 16;

const CHECKSUM_OFFSET: usize = PAGE_SIZE - CHECKSUM_SIZE;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageType {
    Leaf,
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
                "invalid length ({kind}): expected {expected} B, got {actual} B"
            ),
            Self::InvalidMagic { kind } => write!(f, "invalid start marker ({kind})"),
            Self::ChecksumMismatch { expected, actual } => write!(
                f,
                "checksum mismatch: expected {expected:#010x}, got {actual:#010x}"
            ),
            Self::UnsupportedVersion { found, supported } => write!(
                f,
                "unsupported format version: {found} (supported: {supported})"
            ),
            Self::InvalidPageType { raw } => write!(f, "unknown page type: {raw}"),
            Self::InvalidSetting { name, raw } => {
                write!(f, "invalid value of setting {name}: {raw}")
            }
            Self::NonZeroReserved { kind, offset } => {
                write!(f, "non-zero reserved byte ({kind}) at position {offset}")
            }
            Self::NoValidSuperblock { slot_a, slot_b } => {
                write!(
                    f,
                    "both superblocks are corrupt: A=({slot_a}), B=({slot_b})"
                )
            }
        }
    }
}

impl Error for FormatError {}

#[derive(Debug, Clone, Copy)]
pub(crate) struct PageRef<'a> {
    pub(crate) page_type: PageType,
    pub(crate) page_id: u64,
    pub(crate) entry_count: u32,
    pub(crate) generation: u64,
    pub(crate) body: &'a [u8; PAGE_BODY_SIZE],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub page_type: PageType,
    pub page_id: u64,
    pub entry_count: u32,
    pub generation: u64,
    pub body: Box<[u8; PAGE_BODY_SIZE]>,
}

impl Page {
    pub fn new(page_type: PageType, page_id: u64, entry_count: u32, generation: u64) -> Self {
        Self {
            page_type,
            page_id,
            entry_count,
            generation,
            body: Box::new([0u8; PAGE_BODY_SIZE]),
        }
    }

    pub fn encode_into(&self, out: &mut [u8; PAGE_SIZE]) {
        out.fill(0);
        out[0..4].copy_from_slice(&PAGE_MAGIC);
        out[4] = self.page_type.to_raw();
        out[8..16].copy_from_slice(&self.page_id.to_le_bytes());
        out[16..20].copy_from_slice(&self.entry_count.to_le_bytes());
        out[20..28].copy_from_slice(&self.generation.to_le_bytes());
        out[PAGE_HEADER_SIZE..CHECKSUM_OFFSET].copy_from_slice(self.body.as_slice());

        #[cfg(feature = "test-breakage")]
        let omit = breakage::armed(Breakage::OmittedChecksum);
        #[cfg(not(feature = "test-breakage"))]
        let omit = false;
        if !omit {
            let checksum = crc32c(&out[..CHECKSUM_OFFSET]);
            out[CHECKSUM_OFFSET..].copy_from_slice(&checksum.to_le_bytes());
        }
    }

    pub fn encode(&self) -> [u8; PAGE_SIZE] {
        let mut out = [0u8; PAGE_SIZE];
        self.encode_into(&mut out);
        out
    }

    pub(crate) fn decode_ref(bytes: &[u8]) -> Result<PageRef<'_>, FormatError> {
        let (page_type, page_id, entry_count, generation, body) = decode_page_parts(bytes)?;
        Ok(PageRef {
            page_type,
            page_id,
            entry_count,
            generation,
            body,
        })
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, FormatError> {
        let (page_type, page_id, entry_count, generation, body) = decode_page_parts(bytes)?;
        Ok(Self {
            page_type,
            page_id,
            entry_count,
            generation,
            body: Box::new(*body),
        })
    }
}

fn decode_page_parts(
    bytes: &[u8],
) -> Result<(PageType, u64, u32, u64, &[u8; PAGE_BODY_SIZE]), FormatError> {
    const KIND: &str = "page";
    let buf = require_page_size(bytes, KIND)?;
    check_magic(&buf[0..4], PAGE_MAGIC, KIND)?;
    verify_checksum(buf)?;

    let page_type = PageType::from_raw(buf[4])?;
    check_zero_range(buf, 5, 8, KIND)?;
    check_zero_range(buf, 28, PAGE_HEADER_SIZE, KIND)?;

    let page_id = read_u64_le(&buf[8..16]);
    let entry_count = read_u32_le(&buf[16..20]);
    let generation = read_u64_le(&buf[20..28]);
    let Ok(body) = buf[PAGE_HEADER_SIZE..CHECKSUM_OFFSET].try_into() else {
        return Err(FormatError::InvalidLength {
            kind: KIND,
            expected: PAGE_SIZE,
            actual: bytes.len(),
        });
    };

    Ok((page_type, page_id, entry_count, generation, body))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    pub require_goal: bool,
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

        #[cfg(feature = "test-breakage")]
        let omit = breakage::armed(Breakage::OmittedChecksum);
        #[cfg(not(feature = "test-breakage"))]
        let omit = false;
        if !omit {
            let checksum = crc32c(&out[..CHECKSUM_OFFSET]);
            out[CHECKSUM_OFFSET..].copy_from_slice(&checksum.to_le_bytes());
        }
    }

    pub fn encode(&self) -> [u8; PAGE_SIZE] {
        let mut out = [0u8; PAGE_SIZE];
        self.encode_into(&mut out);
        out
    }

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
    #[cfg(feature = "test-breakage")]
    let omit = breakage::armed(Breakage::OmittedChecksum);
    #[cfg(not(feature = "test-breakage"))]
    let omit = false;
    if omit {
        return Ok(());
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn resign(buf: &mut [u8; PAGE_SIZE]) {
        let checksum = crc32c(&buf[..CHECKSUM_OFFSET]);
        buf[CHECKSUM_OFFSET..].copy_from_slice(&checksum.to_le_bytes());
    }

    #[test]
    fn decode_ref_roundtrips_matching_decode() {
        let mut page = Page::new(PageType::Leaf, 77, 9, 123);
        for (idx, byte) in page.body.iter_mut().enumerate() {
            *byte = u8::try_from(idx % 251).unwrap();
        }
        let encoded = page.encode();
        let decoded = Page::decode_ref(&encoded).unwrap();
        assert_eq!(decoded.page_type, page.page_type);
        assert_eq!(decoded.page_id, page.page_id);
        assert_eq!(decoded.entry_count, page.entry_count);
        assert_eq!(decoded.generation, page.generation);
        assert_eq!(decoded.body, page.body.as_ref());
    }

    #[test]
    fn decode_ref_detects_every_single_bit_flip() {
        let mut page = Page::new(PageType::Internal, 42, 5, 11);
        for (idx, byte) in page.body.iter_mut().enumerate() {
            *byte = u8::try_from((idx.wrapping_mul(37)) % 256).unwrap();
        }
        let encoded = page.encode();
        for byte_idx in 0..PAGE_SIZE {
            for bit in 0..8 {
                let mut mutated = encoded;
                mutated[byte_idx] ^= 1 << bit;
                let err = Page::decode_ref(&mutated).unwrap_err();
                if byte_idx < PAGE_MAGIC.len() {
                    assert_eq!(err, FormatError::InvalidMagic { kind: "page" });
                } else {
                    assert!(
                        matches!(err, FormatError::ChecksumMismatch { .. }),
                        "byte {byte_idx}, bit {bit}: {err:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn decode_ref_rejects_bad_lengths_magic_type_and_reserved_bytes() {
        for len in [0usize, 1, 3, 4, 31, 32, 80, PAGE_SIZE - 1, PAGE_SIZE + 1] {
            let buf = vec![0u8; len];
            assert_eq!(
                Page::decode_ref(&buf).unwrap_err(),
                FormatError::InvalidLength {
                    kind: "page",
                    expected: PAGE_SIZE,
                    actual: len,
                }
            );
        }

        let sb = Superblock::new(1, 2, 3, 0, 0, Settings::default(), [0; WAL_ID_LEN]).encode();
        assert_eq!(
            Page::decode_ref(&sb).unwrap_err(),
            FormatError::InvalidMagic { kind: "page" }
        );

        let mut bad_type = Page::new(PageType::Leaf, 1, 0, 1).encode();
        bad_type[4] = 9;
        resign(&mut bad_type);
        assert_eq!(
            Page::decode_ref(&bad_type).unwrap_err(),
            FormatError::InvalidPageType { raw: 9 }
        );

        for offset in [5usize, 6, 7, 28, 29, 30, 31] {
            let mut bad_reserved = Page::new(PageType::Leaf, 1, 0, 1).encode();
            bad_reserved[offset] = 1;
            resign(&mut bad_reserved);
            assert_eq!(
                Page::decode_ref(&bad_reserved).unwrap_err(),
                FormatError::NonZeroReserved {
                    kind: "page",
                    offset,
                }
            );
        }
    }
}
