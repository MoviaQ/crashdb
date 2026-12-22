use crashdb::checksum::crc32c;
use crashdb::format::{
    CHECKSUM_SIZE, DEFAULT_HISTORY_LEN, FORMAT_VERSION, FormatError, PAGE_BODY_SIZE, PAGE_MAGIC,
    PAGE_SIZE, Page, PageType, SUPERBLOCK_HEADER_SIZE, SUPERBLOCK_MAGIC, Settings, Superblock,
    WAL_ID_LEN, select_superblock,
};

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn fill_bytes(&mut self, buf: &mut [u8]) {
        for chunk in buf.chunks_mut(8) {
            let bytes = self.next_u64().to_le_bytes();
            for (dst, src) in chunk.iter_mut().zip(bytes) {
                *dst = src;
            }
        }
    }
}

fn resign(buf: &mut [u8; PAGE_SIZE]) {
    const END: usize = PAGE_SIZE - CHECKSUM_SIZE;
    let checksum = crc32c(&buf[..END]);
    buf[END..].copy_from_slice(&checksum.to_le_bytes());
}

fn sample_superblock(generation: u64, wal_byte: u8) -> Superblock {
    Superblock::new(
        generation,
        7,
        42,
        123,
        4567,
        Settings {
            require_goal: generation.is_multiple_of(2),
            history_len: DEFAULT_HISTORY_LEN ^ generation,
        },
        [wal_byte; WAL_ID_LEN],
    )
}

#[test]
fn page_roundtrip_random_data() {
    let mut rng = Rng::new(0xC4A5_4DB0_0000_0004);
    for i in 0..50 {
        let page_type = if i % 2 == 0 {
            PageType::Leaf
        } else {
            PageType::Internal
        };
        let page_id = rng.next_u64();
        let [a, b, c, d, ..] = rng.next_u64().to_le_bytes();
        let entry_count = u32::from_le_bytes([a, b, c, d]);
        let mut page = Page::new(page_type, page_id, entry_count, rng.next_u64());
        rng.fill_bytes(page.body.as_mut_slice());

        let encoded = page.encode();
        let decoded = Page::decode(&encoded).expect("zakodowana strona powinna się zdekodować");
        assert_eq!(decoded, page);
    }
}

#[test]
fn superblock_roundtrip_random_data() {
    let mut rng = Rng::new(0x5B00_C4A5_4DB0_0004);
    for _ in 0..50 {
        let mut wal_id = [0u8; WAL_ID_LEN];
        rng.fill_bytes(&mut wal_id);
        let sb = Superblock::new(
            rng.next_u64(),
            rng.next_u64(),
            rng.next_u64(),
            rng.next_u64(),
            rng.next_u64(),
            Settings {
                require_goal: rng.next_u64() & 1 == 1,
                history_len: rng.next_u64(),
            },
            wal_id,
        );

        let encoded = sb.encode();
        let decoded =
            Superblock::decode(&encoded).expect("zakodowany superblock powinien się zdekodować");
        assert_eq!(decoded, sb);
        assert_eq!(decoded.format_version, FORMAT_VERSION);
    }
}

#[test]
fn page_detects_every_single_bit_flip() {
    let mut rng = Rng::new(0xB17F_1190_0000_0001);
    let mut page = Page::new(PageType::Leaf, 99, 12, 345);
    rng.fill_bytes(page.body.as_mut_slice());
    let encoded = page.encode();

    for byte_idx in 0..PAGE_SIZE {
        for bit in 0..8 {
            let mut mutated = encoded;
            mutated[byte_idx] ^= 1 << bit;
            let err = Page::decode(&mutated).expect_err("nie wykryto zmiany bitu w stronie");
            if byte_idx < PAGE_MAGIC.len() {
                assert_eq!(err, FormatError::InvalidMagic { kind: "strona" });
            } else {
                assert!(
                    matches!(err, FormatError::ChecksumMismatch { .. }),
                    "oczekiwano ChecksumMismatch dla bajtu {byte_idx}, bitu {bit}, otrzymano: {err:?}"
                );
            }
        }
    }
}

#[test]
fn superblock_detects_every_single_bit_flip() {
    let sb = sample_superblock(10, 0xAB);
    let encoded = sb.encode();

    for byte_idx in 0..PAGE_SIZE {
        for bit in 0..8 {
            let mut mutated = encoded;
            mutated[byte_idx] ^= 1 << bit;
            let err =
                Superblock::decode(&mutated).expect_err("nie wykryto zmiany bitu w superblocku");
            if byte_idx < SUPERBLOCK_MAGIC.len() {
                assert_eq!(err, FormatError::InvalidMagic { kind: "superblock" });
            } else {
                assert!(
                    matches!(err, FormatError::ChecksumMismatch { .. }),
                    "oczekiwano ChecksumMismatch dla bajtu {byte_idx}, bitu {bit}, otrzymano: {err:?}"
                );
            }
        }
    }
}

#[test]
fn random_bytes_and_bad_lengths_never_panic() {
    let mut rng = Rng::new(0xF022_0000_0000_0004);
    for len in [0usize, 1, 3, 4, 31, 32, 80, PAGE_SIZE - 1, PAGE_SIZE + 1] {
        let mut buf = vec![0u8; len];
        rng.fill_bytes(&mut buf);
        drop(Page::decode(&buf));
        drop(Superblock::decode(&buf));
        drop(select_superblock(&buf, &buf));
    }

    let mut buf = [0u8; PAGE_SIZE];
    for i in 0..200 {
        rng.fill_bytes(&mut buf);
        if i % 4 == 0 {
            buf[0..4].copy_from_slice(&PAGE_MAGIC);
        } else if i % 4 == 1 {
            buf[0..4].copy_from_slice(&SUPERBLOCK_MAGIC);
        }
        if i % 5 == 0 {
            resign(&mut buf);
        }
        drop(Page::decode(&buf));
        drop(Superblock::decode(&buf));
        drop(select_superblock(&buf, &buf));
    }
}

#[test]
fn select_superblock_prefers_higher_generation() {
    let older = sample_superblock(5, 1);
    let newer = sample_superblock(6, 2);

    assert_eq!(
        select_superblock(&older.encode(), &newer.encode()).unwrap(),
        newer
    );
    assert_eq!(
        select_superblock(&newer.encode(), &older.encode()).unwrap(),
        newer
    );
}

#[test]
fn select_superblock_recovers_when_one_slot_is_corrupt() {
    let valid = sample_superblock(12, 0x55);
    let valid_bytes = valid.encode();
    let mut corrupt_bytes = sample_superblock(99, 0x66).encode();
    corrupt_bytes[12] ^= 0x01;

    assert_eq!(
        select_superblock(&corrupt_bytes, &valid_bytes).unwrap(),
        valid
    );
    assert_eq!(
        select_superblock(&valid_bytes, &corrupt_bytes).unwrap(),
        valid
    );
    assert_eq!(select_superblock(&valid_bytes, b"short").unwrap(), valid);
}

#[test]
fn select_superblock_refuses_when_both_corrupt() {
    let mut a = sample_superblock(1, 1).encode();
    let mut b = sample_superblock(2, 2).encode();
    a[0] ^= 0xFF;
    b[20] ^= 0x01;

    let err = select_superblock(&a, &b).unwrap_err();
    assert!(matches!(err, FormatError::NoValidSuperblock { .. }));
}

#[test]
fn rejects_unsupported_format_version_even_with_other_valid_slot() {
    let valid = sample_superblock(3, 0x11);
    let mut future = sample_superblock(4, 0x22);
    future.format_version = FORMAT_VERSION + 1;
    let future_bytes = future.encode();

    assert_eq!(
        Superblock::decode(&future_bytes),
        Err(FormatError::UnsupportedVersion {
            found: FORMAT_VERSION + 1,
            supported: FORMAT_VERSION,
        })
    );
    assert_eq!(
        select_superblock(&valid.encode(), &future_bytes),
        Err(FormatError::UnsupportedVersion {
            found: FORMAT_VERSION + 1,
            supported: FORMAT_VERSION,
        })
    );
    assert_eq!(
        select_superblock(&future_bytes, &valid.encode()),
        Err(FormatError::UnsupportedVersion {
            found: FORMAT_VERSION + 1,
            supported: FORMAT_VERSION,
        })
    );
}

#[test]
fn rejects_invalid_page_type_and_reserved_bytes_with_valid_checksum() {
    let mut page_bytes = Page::new(PageType::Leaf, 1, 0, 1).encode();
    page_bytes[4] = 9;
    resign(&mut page_bytes);
    assert_eq!(
        Page::decode(&page_bytes),
        Err(FormatError::InvalidPageType { raw: 9 })
    );

    let mut page_bytes = Page::new(PageType::Internal, 2, 0, 1).encode();
    page_bytes[6] = 1;
    resign(&mut page_bytes);
    assert_eq!(
        Page::decode(&page_bytes),
        Err(FormatError::NonZeroReserved {
            kind: "strona",
            offset: 6,
        })
    );

    let mut sb_bytes = sample_superblock(1, 1).encode();
    sb_bytes[48] = 2;
    resign(&mut sb_bytes);
    assert_eq!(
        Superblock::decode(&sb_bytes),
        Err(FormatError::InvalidSetting {
            name: "require_goal",
            raw: 2,
        })
    );

    let mut sb_bytes = sample_superblock(1, 1).encode();
    sb_bytes[SUPERBLOCK_HEADER_SIZE] = 0xAA;
    resign(&mut sb_bytes);
    assert_eq!(
        Superblock::decode(&sb_bytes),
        Err(FormatError::NonZeroReserved {
            kind: "superblock",
            offset: SUPERBLOCK_HEADER_SIZE,
        })
    );
}

#[test]
fn rejects_invalid_lengths_explicitly() {
    let short = [0u8; PAGE_SIZE - 1];
    let long = [0u8; PAGE_SIZE + 1];

    assert_eq!(
        Page::decode(&short),
        Err(FormatError::InvalidLength {
            kind: "strona",
            expected: PAGE_SIZE,
            actual: PAGE_SIZE - 1,
        })
    );
    assert_eq!(
        Page::decode(&long),
        Err(FormatError::InvalidLength {
            kind: "strona",
            expected: PAGE_SIZE,
            actual: PAGE_SIZE + 1,
        })
    );
    assert_eq!(
        Superblock::decode(&short),
        Err(FormatError::InvalidLength {
            kind: "superblock",
            expected: PAGE_SIZE,
            actual: PAGE_SIZE - 1,
        })
    );
    assert_eq!(
        Superblock::decode(&long),
        Err(FormatError::InvalidLength {
            kind: "superblock",
            expected: PAGE_SIZE,
            actual: PAGE_SIZE + 1,
        })
    );
}

#[test]
fn rejects_swapped_magic_and_checks_page_body_size() {
    assert_eq!(PAGE_BODY_SIZE, 4060);
    let page_bytes = Page::new(PageType::Leaf, 1, 0, 1).encode();
    let sb_bytes = sample_superblock(1, 1).encode();

    assert_eq!(
        Superblock::decode(&page_bytes),
        Err(FormatError::InvalidMagic { kind: "superblock" })
    );
    assert_eq!(
        Page::decode(&sb_bytes),
        Err(FormatError::InvalidMagic { kind: "strona" })
    );
}

#[test]
fn error_messages_name_the_cause() {
    let magic = FormatError::InvalidMagic { kind: "strona" };
    let version = FormatError::UnsupportedVersion {
        found: 2,
        supported: 1,
    };
    let cases = [
        (
            FormatError::InvalidLength {
                kind: "strona",
                expected: 4096,
                actual: 5,
            },
            "nieprawidłowa długość (strona): oczekiwano 4096 B, otrzymano 5 B",
        ),
        (magic.clone(), "nieprawidłowy znacznik początku (strona)"),
        (
            FormatError::ChecksumMismatch {
                expected: 0xAB,
                actual: 1,
            },
            "niezgodna suma kontrolna: oczekiwano 0x000000ab, otrzymano 0x00000001",
        ),
        (
            version.clone(),
            "nieobsługiwana wersja formatu: 2 (obsługiwana: 1)",
        ),
        (
            FormatError::InvalidPageType { raw: 9 },
            "nieznany typ strony: 9",
        ),
        (
            FormatError::InvalidSetting {
                name: "require_goal",
                raw: 2,
            },
            "nieprawidłowa wartość ustawienia require_goal: 2",
        ),
        (
            FormatError::NonZeroReserved {
                kind: "superblock",
                offset: 80,
            },
            "niezerowy bajt zarezerwowany (superblock) na pozycji 80",
        ),
        (
            FormatError::NoValidSuperblock {
                slot_a: Box::new(magic),
                slot_b: Box::new(version),
            },
            "oba superblocki są uszkodzone: A=(nieprawidłowy znacznik początku (strona)), B=(nieobsługiwana wersja formatu: 2 (obsługiwana: 1))",
        ),
    ];
    for (error, message) in cases {
        assert_eq!(error.to_string(), message);
    }
}
