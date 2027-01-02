use std::cell::Cell;
use std::io::{self, ErrorKind, Read};

use crashdb::checksum::crc32c;
use crashdb::disk::{Disk, DiskFile};
use crashdb::format::WAL_ID_LEN;
use crashdb::sim::SimDisk;
use crashdb::tree::{MAX_KEY_LEN, MAX_VALUE_LEN};
use crashdb::wal::{
    CHECKSUM_LEN, HEADER_SIZE, MAX_GOAL_BYTES, MAX_GOAL_CHARS, MAX_RECORD_LEN, MAX_TX_CHANGES,
    MIN_RECORD_LEN, RECORD_MAGIC, Record, RecordBody, RecordRef, TYPE_BEGIN, TYPE_COMMIT,
    TYPE_DELETE, TYPE_PUT, WAL_FILE, WalError, decode_record, read, read_bytes,
};

fn off(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

fn wal_id() -> [u8; WAL_ID_LEN] {
    *b"wal-id-012345678"
}

fn rec(lsn: u64, tx_id: u64, body: RecordBody) -> Record {
    Record { lsn, tx_id, body }
}

#[expect(
    clippy::unwrap_used,
    reason = "test helper; records in tests fit within limits"
)]
fn encode_at(record: &Record, offset: usize) -> Vec<u8> {
    record
        .encode(u64::try_from(offset).unwrap(), &wal_id())
        .unwrap()
}

fn build(records: &[Record]) -> (Vec<u8>, Vec<usize>, Vec<usize>) {
    let mut bytes = Vec::new();
    let mut starts = Vec::new();
    let mut ends = Vec::new();
    for record in records {
        starts.push(bytes.len());
        bytes.extend_from_slice(&encode_at(record, bytes.len()));
        ends.push(bytes.len());
    }
    (bytes, starts, ends)
}

fn checksum_with(wal: &[u8; WAL_ID_LEN], offset: u64, content: &[u8]) -> u32 {
    let mut input = Vec::new();
    input.extend_from_slice(wal);
    input.extend_from_slice(&offset.to_le_bytes());
    input.extend_from_slice(content);
    crc32c(&input)
}

fn checksum_bytes(offset: u64, content: &[u8]) -> u32 {
    checksum_with(&wal_id(), offset, content)
}

fn raw_record(offset: u64, lsn: u64, tx_id: u64, kind: u8, payload: &[u8]) -> Vec<u8> {
    let total = HEADER_SIZE
        .saturating_add(payload.len())
        .saturating_add(CHECKSUM_LEN);
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&RECORD_MAGIC);
    bytes.extend_from_slice(&u32::try_from(total).unwrap_or(u32::MAX).to_le_bytes());
    bytes.extend_from_slice(&lsn.to_le_bytes());
    bytes.extend_from_slice(&tx_id.to_le_bytes());
    bytes.push(kind);
    bytes.extend_from_slice(&[0; 7]);
    bytes.extend_from_slice(payload);
    let sum = checksum_bytes(offset, &bytes);
    bytes.extend_from_slice(&sum.to_le_bytes());
    bytes
}

fn fix_checksum(bytes: &mut [u8], offset: u64) {
    let body_end = bytes.len().saturating_sub(CHECKSUM_LEN);
    let sum = checksum_bytes(offset, bytes.get(..body_end).unwrap_or_default());
    if let Some(tail) = bytes.get_mut(body_end..) {
        tail.copy_from_slice(&sum.to_le_bytes());
    }
}

struct FailingFile {
    fail_len: bool,
}

impl DiskFile for FailingFile {
    fn read_at(&self, _offset: u64, _buf: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::from(ErrorKind::PermissionDenied))
    }

    fn write_at(&mut self, _offset: u64, _buf: &[u8]) -> io::Result<()> {
        Err(io::Error::from(ErrorKind::Unsupported))
    }

    fn sync(&mut self) -> io::Result<()> {
        Err(io::Error::from(ErrorKind::Unsupported))
    }

    fn sync_soon(&mut self) -> io::Result<()> {
        Err(io::Error::from(ErrorKind::Unsupported))
    }

    fn check_sync(&self) -> io::Result<()> {
        Ok(())
    }

    fn set_len(&mut self, _len: u64) -> io::Result<()> {
        Err(io::Error::from(ErrorKind::Unsupported))
    }

    fn len(&self) -> io::Result<u64> {
        if self.fail_len {
            Err(io::Error::from(ErrorKind::BrokenPipe))
        } else {
            Ok(4)
        }
    }

    fn try_lock(&mut self) -> io::Result<bool> {
        Err(io::Error::from(ErrorKind::Unsupported))
    }
}

#[test]
fn format_constants_match_the_decision() {
    assert_eq!(MIN_RECORD_LEN, 36);
    assert_eq!(MAX_RECORD_LEN, 1192);
    let max_put = rec(
        1,
        1,
        RecordBody::Put {
            key: vec![b'k'; MAX_KEY_LEN],
            value: vec![b'v'; MAX_VALUE_LEN],
        },
    );
    assert_eq!(encode_at(&max_put, 0).len(), MAX_RECORD_LEN);
}

#[test]
fn every_error_variant_has_an_explanation() {
    let errors = [
        WalError::KeyTooLong { len: 129 },
        WalError::ValueTooLong { len: 1025 },
        WalError::GoalTooManyChars { chars: 501 },
        WalError::GoalTooLong { bytes: 1001 },
        WalError::TooManyChanges { count: 1001 },
        WalError::InvalidUtf8,
        WalError::BadMagic,
        WalError::InvalidLength { len: 10 },
        WalError::Truncated {
            expected: 40,
            available: 10,
        },
        WalError::NonZeroReserved { offset: 25 },
        WalError::ChecksumMismatch {
            expected: 1,
            actual: 2,
        },
        WalError::UnknownType { raw: 9 },
        WalError::InvalidPayload {
            kind: "Put",
            expected: 4,
            actual: 1,
        },
        WalError::UnexpectedLsn {
            expected: 2,
            found: 3,
        },
        WalError::LsnExhausted { found: u64::MAX },
    ];
    for error in errors {
        let message = error.to_string();
        assert!(!message.is_empty(), "missing message for {error:?}");
    }
}

#[test]
fn all_record_types_round_trip() {
    let bodies = [
        RecordBody::Begin {
            goal: "holiday discount".to_owned(),
            confirmed_through: 41,
        },
        RecordBody::Begin {
            goal: String::new(),
            confirmed_through: 0,
        },
        RecordBody::Put {
            key: b"client/1".to_vec(),
            value: b"{\"price\":69}".to_vec(),
        },
        RecordBody::Put {
            key: Vec::new(),
            value: Vec::new(),
        },
        RecordBody::Delete {
            key: b"client/1".to_vec(),
        },
        RecordBody::Commit {
            commit_time: 1_700_000_000,
            change_count: 1,
        },
    ];
    for (index, body) in bodies.into_iter().enumerate() {
        let record = rec(
            u64::try_from(index + 1).unwrap(),
            u64::try_from(index % 3 + 1).unwrap(),
            body,
        );
        let offset = 37_u64;
        let encoded = record.encode(offset, &wal_id()).unwrap();
        let (decoded, consumed) = decode_record(&encoded, offset, &wal_id()).unwrap();
        assert_eq!(decoded, record);
        assert_eq!(consumed, encoded.len());

        let mut with_tail = encoded.clone();
        with_tail.extend_from_slice(b"next bytes");
        let (decoded, consumed) = decode_record(&with_tail, offset, &wal_id()).unwrap();
        assert_eq!(decoded, record);
        assert_eq!(consumed, encoded.len());
    }
}

#[test]
fn accepted_limits_are_inclusive() {
    let max_begin = rec(
        1,
        1,
        RecordBody::Begin {
            goal: "😀".repeat(250),
            confirmed_through: u64::MAX,
        },
    );
    let max_chars = rec(
        1,
        1,
        RecordBody::Begin {
            goal: "a".repeat(MAX_GOAL_CHARS),
            confirmed_through: 0,
        },
    );
    let max_put = rec(
        1,
        1,
        RecordBody::Put {
            key: vec![b'k'; MAX_KEY_LEN],
            value: vec![b'v'; MAX_VALUE_LEN],
        },
    );
    let max_delete = rec(
        1,
        1,
        RecordBody::Delete {
            key: vec![b'k'; MAX_KEY_LEN],
        },
    );
    let max_commit = rec(
        1,
        1,
        RecordBody::Commit {
            commit_time: u64::MAX,
            change_count: u32::try_from(MAX_TX_CHANGES).unwrap(),
        },
    );
    for record in [max_begin, max_chars, max_put, max_delete, max_commit] {
        let encoded = record.encode(12, &wal_id()).unwrap();
        assert!(encoded.len() <= MAX_RECORD_LEN);
        let (decoded, _) = decode_record(&encoded, 12, &wal_id()).unwrap();
        assert_eq!(decoded, record);
    }
}

#[test]
fn encode_rejects_values_over_limits() {
    let begin = |goal: String| {
        rec(
            1,
            1,
            RecordBody::Begin {
                goal,
                confirmed_through: 0,
            },
        )
        .encode(0, &wal_id())
    };
    assert_eq!(
        begin("a".repeat(MAX_GOAL_CHARS + 1)),
        Err(WalError::GoalTooManyChars {
            chars: MAX_GOAL_CHARS + 1
        })
    );
    assert_eq!(
        begin("😀".repeat(251)),
        Err(WalError::GoalTooLong { bytes: 1004 })
    );

    let put = |key: Vec<u8>, value: Vec<u8>| {
        rec(1, 1, RecordBody::Put { key, value }).encode(0, &wal_id())
    };
    assert_eq!(
        put(vec![0; MAX_KEY_LEN + 1], Vec::new()),
        Err(WalError::KeyTooLong {
            len: MAX_KEY_LEN + 1
        })
    );
    assert_eq!(
        put(Vec::new(), vec![0; MAX_VALUE_LEN + 1]),
        Err(WalError::ValueTooLong {
            len: MAX_VALUE_LEN + 1
        })
    );

    let delete = rec(
        1,
        1,
        RecordBody::Delete {
            key: vec![0; MAX_KEY_LEN + 1],
        },
    )
    .encode(0, &wal_id());
    assert_eq!(
        delete,
        Err(WalError::KeyTooLong {
            len: MAX_KEY_LEN + 1
        })
    );

    let commit = rec(
        1,
        1,
        RecordBody::Commit {
            commit_time: 0,
            change_count: u32::try_from(MAX_TX_CHANGES + 1).unwrap(),
        },
    )
    .encode(0, &wal_id());
    assert_eq!(
        commit,
        Err(WalError::TooManyChanges {
            count: u32::try_from(MAX_TX_CHANGES + 1).unwrap()
        })
    );
}

#[test]
fn every_single_bit_flip_is_detected() {
    let records = [
        rec(
            1,
            1,
            RecordBody::Begin {
                goal: "goal".to_owned(),
                confirmed_through: 5,
            },
        ),
        rec(
            2,
            1,
            RecordBody::Put {
                key: b"key".to_vec(),
                value: vec![7; 20],
            },
        ),
        rec(
            3,
            1,
            RecordBody::Delete {
                key: b"key".to_vec(),
            },
        ),
        rec(
            4,
            1,
            RecordBody::Commit {
                commit_time: 99,
                change_count: 2,
            },
        ),
    ];
    for record in &records {
        let encoded = record.encode(100, &wal_id()).unwrap();
        for position in 0..encoded.len() {
            for bit in 0..8_u8 {
                let mut damaged = encoded.clone();
                damaged[position] ^= 1 << bit;
                let _error =
                    decode_record(&damaged, 100, &wal_id()).expect_err("bit flip must be detected");
            }
        }
        let _wrong_offset = decode_record(&encoded, 101, &wal_id())
            .expect_err("a record from another position must be rejected");
        let body_end = encoded.len().checked_sub(CHECKSUM_LEN).unwrap();
        assert_eq!(
            decode_record(&encoded, 100, &[0; WAL_ID_LEN]),
            Err(WalError::ChecksumMismatch {
                expected: u32::from_le_bytes(encoded[body_end..].try_into().unwrap()),
                actual: checksum_with(&[0; WAL_ID_LEN], 100, &encoded[..body_end]),
            })
        );
    }
}

#[test]
fn decode_rejects_bad_header_fields() {
    let valid = raw_record(0, 1, 1, TYPE_COMMIT, &[0; 12]);

    assert_eq!(
        decode_record(&[], 0, &wal_id()),
        Err(WalError::Truncated {
            expected: MIN_RECORD_LEN,
            available: 0
        })
    );
    assert_eq!(
        decode_record(&valid[..MIN_RECORD_LEN - 1], 0, &wal_id()),
        Err(WalError::Truncated {
            expected: MIN_RECORD_LEN,
            available: MIN_RECORD_LEN - 1
        })
    );

    let mut bad_magic = valid.clone();
    bad_magic[0] = b'X';
    assert_eq!(
        decode_record(&bad_magic, 0, &wal_id()),
        Err(WalError::BadMagic)
    );

    let mut below_min = valid.clone();
    below_min[4..8].copy_from_slice(&u32::try_from(MIN_RECORD_LEN - 1).unwrap().to_le_bytes());
    fix_checksum(&mut below_min, 0);
    assert_eq!(
        decode_record(&below_min, 0, &wal_id()),
        Err(WalError::InvalidLength {
            len: MIN_RECORD_LEN - 1
        })
    );

    let mut above_max = valid.clone();
    above_max[4..8].copy_from_slice(&u32::try_from(MAX_RECORD_LEN + 1).unwrap().to_le_bytes());
    fix_checksum(&mut above_max, 0);
    assert_eq!(
        decode_record(&above_max, 0, &wal_id()),
        Err(WalError::InvalidLength {
            len: MAX_RECORD_LEN + 1
        })
    );

    let mut truncated = raw_record(0, 1, 1, TYPE_COMMIT, &[]);
    truncated[4..8].copy_from_slice(&u32::try_from(MIN_RECORD_LEN + 2).unwrap().to_le_bytes());
    assert_eq!(
        decode_record(&truncated, 0, &wal_id()),
        Err(WalError::Truncated {
            expected: MIN_RECORD_LEN + 2,
            available: MIN_RECORD_LEN
        })
    );

    let mut unknown = valid.clone();
    unknown[24] = 99;
    fix_checksum(&mut unknown, 0);
    assert_eq!(
        decode_record(&unknown, 0, &wal_id()),
        Err(WalError::UnknownType { raw: 99 })
    );

    let mut reserved = valid.clone();
    reserved[25] = 1;
    fix_checksum(&mut reserved, 0);
    assert_eq!(
        decode_record(&reserved, 0, &wal_id()),
        Err(WalError::NonZeroReserved { offset: 25 })
    );
    let mut reserved_last = valid.clone();
    reserved_last[31] = 1;
    fix_checksum(&mut reserved_last, 0);
    assert_eq!(
        decode_record(&reserved_last, 0, &wal_id()),
        Err(WalError::NonZeroReserved { offset: 31 })
    );

    let mut bad_checksum = valid.clone();
    let last = bad_checksum.len().checked_sub(1).unwrap();
    bad_checksum[last] ^= 1;
    assert!(matches!(
        decode_record(&bad_checksum, 0, &wal_id()),
        Err(WalError::ChecksumMismatch { .. })
    ));
}

#[test]
fn decode_rejects_malformed_begin() {
    const AT: u64 = 0;
    assert_eq!(
        decode_record(&raw_record(AT, 1, 1, TYPE_BEGIN, &[0; 9]), AT, &wal_id()),
        Err(WalError::InvalidPayload {
            kind: "Begin",
            expected: 10,
            actual: 9
        })
    );
    let mut begin = Vec::from([0u8; 8]);
    begin.extend_from_slice(&1u16.to_le_bytes());
    begin.push(0xFF);
    assert_eq!(
        decode_record(&raw_record(AT, 1, 1, TYPE_BEGIN, &begin), AT, &wal_id()),
        Err(WalError::InvalidUtf8)
    );
    let mut begin_chars = Vec::from([0u8; 8]);
    begin_chars.extend_from_slice(&u16::try_from(MAX_GOAL_CHARS + 1).unwrap().to_le_bytes());
    begin_chars.extend_from_slice(&vec![b'a'; MAX_GOAL_CHARS + 1]);
    assert_eq!(
        decode_record(
            &raw_record(AT, 1, 1, TYPE_BEGIN, &begin_chars),
            AT,
            &wal_id()
        ),
        Err(WalError::GoalTooManyChars {
            chars: MAX_GOAL_CHARS + 1
        })
    );

    let mut begin_bytes = Vec::from([0u8; 8]);
    begin_bytes.extend_from_slice(&u16::try_from(MAX_GOAL_BYTES + 1).unwrap().to_le_bytes());
    assert_eq!(
        decode_record(
            &raw_record(AT, 1, 1, TYPE_BEGIN, &begin_bytes),
            AT,
            &wal_id()
        ),
        Err(WalError::GoalTooLong {
            bytes: MAX_GOAL_BYTES + 1
        })
    );
}

#[test]
fn decode_rejects_malformed_put_delete_commit() {
    const AT: u64 = 0;
    assert_eq!(
        decode_record(&raw_record(AT, 1, 1, TYPE_PUT, &[0; 3]), AT, &wal_id()),
        Err(WalError::InvalidPayload {
            kind: "Put",
            expected: 4,
            actual: 3
        })
    );
    let mut long_key = u16::try_from(MAX_KEY_LEN + 1)
        .unwrap()
        .to_le_bytes()
        .to_vec();
    long_key.extend_from_slice(&0u16.to_le_bytes());
    assert_eq!(
        decode_record(&raw_record(AT, 1, 1, TYPE_PUT, &long_key), AT, &wal_id()),
        Err(WalError::KeyTooLong {
            len: MAX_KEY_LEN + 1
        })
    );
    let mut long_value = 0u16.to_le_bytes().to_vec();
    long_value.extend_from_slice(&u16::try_from(MAX_VALUE_LEN + 1).unwrap().to_le_bytes());
    assert_eq!(
        decode_record(&raw_record(AT, 1, 1, TYPE_PUT, &long_value), AT, &wal_id()),
        Err(WalError::ValueTooLong {
            len: MAX_VALUE_LEN + 1
        })
    );
    let mismatched = [1, 0, 1, 0];
    assert_eq!(
        decode_record(&raw_record(AT, 1, 1, TYPE_PUT, &mismatched), AT, &wal_id()),
        Err(WalError::InvalidPayload {
            kind: "Put",
            expected: 6,
            actual: 4
        })
    );

    assert_eq!(
        decode_record(&raw_record(AT, 1, 1, TYPE_DELETE, &[0]), AT, &wal_id()),
        Err(WalError::InvalidPayload {
            kind: "Delete",
            expected: 2,
            actual: 1
        })
    );
    assert_eq!(
        decode_record(
            &raw_record(
                AT,
                1,
                1,
                TYPE_DELETE,
                &u16::try_from(MAX_KEY_LEN + 1).unwrap().to_le_bytes()
            ),
            AT,
            &wal_id()
        ),
        Err(WalError::KeyTooLong {
            len: MAX_KEY_LEN + 1
        })
    );
    let delete_tail = [1, 0, b'k', b'x'];
    assert_eq!(
        decode_record(
            &raw_record(AT, 1, 1, TYPE_DELETE, &delete_tail),
            AT,
            &wal_id()
        ),
        Err(WalError::InvalidPayload {
            kind: "Delete",
            expected: 3,
            actual: 4
        })
    );

    assert_eq!(
        decode_record(&raw_record(AT, 1, 1, TYPE_COMMIT, &[0; 11]), AT, &wal_id()),
        Err(WalError::InvalidPayload {
            kind: "Commit",
            expected: 12,
            actual: 11
        })
    );
    let mut too_many = vec![0u8; 8];
    too_many.extend_from_slice(&u32::try_from(MAX_TX_CHANGES + 1).unwrap().to_le_bytes());
    assert_eq!(
        decode_record(&raw_record(AT, 1, 1, TYPE_COMMIT, &too_many), AT, &wal_id()),
        Err(WalError::TooManyChanges {
            count: u32::try_from(MAX_TX_CHANGES + 1).unwrap()
        })
    );
    let mut trailing = vec![0u8; 13];
    trailing[12] = 1;
    assert_eq!(
        decode_record(&raw_record(AT, 1, 1, TYPE_COMMIT, &trailing), AT, &wal_id()),
        Err(WalError::InvalidPayload {
            kind: "Commit",
            expected: 12,
            actual: 13
        })
    );
}

fn sample_journal() -> (Vec<Record>, Vec<u8>, Vec<usize>, Vec<usize>) {
    let records = vec![
        rec(
            1,
            1,
            RecordBody::Begin {
                goal: "first".to_owned(),
                confirmed_through: 0,
            },
        ),
        rec(
            2,
            1,
            RecordBody::Put {
                key: b"client/1".to_vec(),
                value: b"price=69".to_vec(),
            },
        ),
        rec(
            3,
            1,
            RecordBody::Commit {
                commit_time: 1_700_000_000,
                change_count: 1,
            },
        ),
        rec(
            4,
            2,
            RecordBody::Begin {
                goal: "second".to_owned(),
                confirmed_through: 42,
            },
        ),
        rec(
            5,
            2,
            RecordBody::Delete {
                key: b"client/1".to_vec(),
            },
        ),
        rec(
            6,
            2,
            RecordBody::Commit {
                commit_time: 1_700_000_001,
                change_count: 1,
            },
        ),
    ];
    let (bytes, starts, ends) = build(&records);
    (records, bytes, starts, ends)
}

#[test]
fn empty_and_clean_journals_have_no_damage() {
    let empty = read_bytes(&[], &wal_id());
    assert_eq!(empty.records, Vec::new());
    assert_eq!(empty.damaged, None);
    assert_eq!(empty.after_damage, Vec::new());
    assert_eq!(empty.max_confirmed_through(), 0);

    let (records, bytes, _, _) = sample_journal();
    let read = read_bytes(&bytes, &wal_id());
    assert_eq!(read.records, records);
    assert_eq!(read.damaged, None);
    assert_eq!(read.after_damage, Vec::new());
    assert_eq!(read.max_confirmed_through(), 42);
}

#[test]
fn truncating_at_every_byte_never_yields_a_false_record() {
    let (records, bytes, starts, ends) = sample_journal();
    for cut in 0..=bytes.len() {
        let read = read_bytes(&bytes[..cut], &wal_id());
        let complete = ends.iter().filter(|end| **end <= cut).count();
        assert_eq!(
            read.records,
            records[..complete],
            "cut {cut} gave the wrong set of records"
        );
        assert!(
            read.after_damage.is_empty(),
            "cut {cut} found a record after damage"
        );
        if ends.contains(&cut) || cut == 0 {
            assert_eq!(read.damaged, None, "cut {cut} should be clean");
        } else {
            let damaged = read
                .damaged
                .as_ref()
                .expect("cut inside a record is damage");
            assert_eq!(damaged.offset, off(starts[complete]), "cut {cut}");
        }
    }
}

#[test]
fn valid_records_after_damage_are_found_byte_by_byte() {
    let (records, bytes, starts, _) = sample_journal();
    let damaged_record = 2;
    let mut broken = bytes.clone();
    broken[starts[damaged_record]..starts[damaged_record] + 4].copy_from_slice(&[0xFF; 4]);

    let read = read_bytes(&broken, &wal_id());
    assert_eq!(read.records, records[..damaged_record]);
    let damage = read.damaged.as_ref().unwrap();
    assert_eq!(damage.offset, off(starts[damaged_record]));
    let found: Vec<&Record> = read
        .after_damage
        .iter()
        .map(|found| &found.record)
        .collect();
    assert_eq!(
        found,
        records[damaged_record + 1..].iter().collect::<Vec<_>>()
    );
    assert_eq!(
        read.after_damage
            .iter()
            .map(|found| found.offset)
            .collect::<Vec<_>>(),
        starts[damaged_record + 1..]
            .iter()
            .map(|start| off(*start))
            .collect::<Vec<_>>()
    );
    assert_eq!(read.max_confirmed_through(), 42);
}

#[test]
fn a_corrupted_record_is_skipped_and_later_ones_are_found() {
    let (records, bytes, starts, _) = sample_journal();
    let mut broken = bytes.clone();
    let byte = starts[1] + HEADER_SIZE;
    broken[byte] ^= 0x80;

    let read = read_bytes(&broken, &wal_id());
    assert_eq!(read.records, records[..1]);
    assert_eq!(read.damaged.as_ref().unwrap().offset, off(starts[1]));
    assert_eq!(
        read.after_damage
            .iter()
            .map(|found| found.record.clone())
            .collect::<Vec<_>>(),
        records[2..]
    );
}

#[test]
fn scan_finds_a_record_after_leading_garbage() {
    let record = rec(
        5,
        5,
        RecordBody::Put {
            key: b"k".to_vec(),
            value: b"v".to_vec(),
        },
    );
    let encoded = encode_at(&record, 1);
    let mut bytes = vec![0xAA];
    bytes.extend_from_slice(&encoded);

    let read = read_bytes(&bytes, &wal_id());
    assert_eq!(read.records, Vec::new());
    assert_eq!(read.damaged.as_ref().unwrap().offset, 0);
    assert_eq!(read.after_damage.len(), 1);
    assert_eq!(read.after_damage[0].offset, 1);
    assert_eq!(read.after_damage[0].record, record);
}

#[test]
fn out_of_order_lsn_stops_the_sequence_and_is_not_recovered() {
    let records = vec![
        rec(
            1,
            1,
            RecordBody::Put {
                key: b"a".to_vec(),
                value: b"1".to_vec(),
            },
        ),
        rec(3, 1, RecordBody::Delete { key: b"a".to_vec() }),
    ];
    let (bytes, starts, _) = build(&records);
    let read = read_bytes(&bytes, &wal_id());
    assert_eq!(read.records, records[..1]);
    assert_eq!(
        read.damaged,
        Some(crashdb::wal::Corruption {
            offset: off(starts[1]),
            error: WalError::UnexpectedLsn {
                expected: 2,
                found: 3
            }
        })
    );
    assert_eq!(read.after_damage, Vec::new());
}

#[test]
fn old_lsn_after_damage_is_not_treated_as_recovered() {
    let record_low = rec(
        1,
        1,
        RecordBody::Begin {
            goal: "forged".to_owned(),
            confirmed_through: 777,
        },
    );
    let record_high = rec(
        3,
        1,
        RecordBody::Commit {
            commit_time: 5,
            change_count: 0,
        },
    );
    let first = encode_at(
        &rec(
            1,
            1,
            RecordBody::Put {
                key: b"a".to_vec(),
                value: b"1".to_vec(),
            },
        ),
        0,
    );
    let mut bytes = first.clone();
    let low_offset = bytes.len().saturating_add(1);
    bytes.push(0xAA);
    bytes.extend_from_slice(&encode_at(&record_low, low_offset));
    let high_offset = bytes.len().saturating_add(1);
    bytes.push(0xAA);
    bytes.extend_from_slice(&encode_at(&record_high, high_offset));

    let read = read_bytes(&bytes, &wal_id());
    assert_eq!(read.records.len(), 1);
    assert_eq!(read.damaged.as_ref().unwrap().offset, off(first.len()));
    assert_eq!(read.after_damage.len(), 1);
    assert_eq!(read.after_damage[0].record, record_high);
    assert_eq!(read.max_confirmed_through(), 0);
}

#[test]
fn record_hidden_in_a_value_is_not_recognized() {
    let inner = rec(
        99,
        99,
        RecordBody::Begin {
            goal: "forged".to_owned(),
            confirmed_through: 999,
        },
    );
    let hidden = inner.encode(0, &wal_id()).unwrap();

    let records = vec![
        rec(
            1,
            1,
            RecordBody::Begin {
                goal: "real".to_owned(),
                confirmed_through: 7,
            },
        ),
        rec(
            2,
            1,
            RecordBody::Put {
                key: b"key".to_vec(),
                value: hidden.clone(),
            },
        ),
        rec(
            3,
            1,
            RecordBody::Commit {
                commit_time: 10,
                change_count: 1,
            },
        ),
    ];
    let (bytes, _, _) = build(&records);
    let read = read_bytes(&bytes, &wal_id());
    assert_eq!(read.records, records);
    assert_eq!(read.damaged, None);
    assert_eq!(read.after_damage, Vec::new());
    assert_eq!(read.max_confirmed_through(), 7);

    let put = records[1].clone();
    let put_offset = 1;
    let outer = put.encode(put_offset, &wal_id()).unwrap();
    let mut broken = vec![0xAA];
    broken.extend_from_slice(&outer);
    let read = read_bytes(&broken, &wal_id());
    assert_eq!(read.records, Vec::new());
    assert_eq!(read.damaged.as_ref().unwrap().offset, 0);
    assert_eq!(read.after_damage.len(), 1);
    assert_eq!(read.after_damage[0].record, put);
    assert_eq!(read.max_confirmed_through(), 0);

    let key = b"key".to_vec();
    let value_offset = put_offset + off(HEADER_SIZE + 4 + key.len());
    let planted = rec(
        99,
        99,
        RecordBody::Begin {
            goal: "forged".to_owned(),
            confirmed_through: 999,
        },
    )
    .encode(value_offset, &wal_id())
    .unwrap();
    let carrier = rec(
        2,
        1,
        RecordBody::Put {
            key,
            value: planted,
        },
    );
    let mut broken = vec![0xAA];
    broken.extend_from_slice(&carrier.encode(1, &wal_id()).unwrap());
    let read = read_bytes(&broken, &wal_id());
    assert_eq!(read.records, Vec::new());
    assert_eq!(read.after_damage.len(), 1);
    assert_eq!(read.after_damage[0].record, carrier);
    assert_eq!(read.max_confirmed_through(), 0);
}

#[test]
fn hidden_record_does_not_match_at_another_position() {
    let inner = rec(
        50,
        50,
        RecordBody::Begin {
            goal: "hidden".to_owned(),
            confirmed_through: 500,
        },
    );
    let hidden = inner.encode(0, &wal_id()).unwrap();
    let mut corrupted = raw_record(0, 1, 1, TYPE_PUT, &hidden);
    corrupted[0] = b'X';
    let read = read_bytes(&corrupted, &wal_id());
    assert_eq!(read.records, Vec::new());
    assert!(read.damaged.is_some());
    assert_eq!(read.after_damage, Vec::new());
    assert_eq!(read.max_confirmed_through(), 0);
}

#[test]
fn reads_through_the_disk_gate_and_propagates_errors() {
    let disk = SimDisk::new(7);
    let mut file = disk.create(WAL_FILE).unwrap();
    let record = rec(
        1,
        1,
        RecordBody::Put {
            key: b"k".to_vec(),
            value: b"v".to_vec(),
        },
    );
    let encoded = encode_at(&record, 0);
    file.write_at(0, &encoded).unwrap();
    file.sync().unwrap();
    let loaded = read(&file, &wal_id()).unwrap();
    assert_eq!(loaded.records, [record]);
    assert_eq!(loaded.damaged, None);

    assert_eq!(
        read(&FailingFile { fail_len: true }, &wal_id())
            .unwrap_err()
            .kind(),
        ErrorKind::BrokenPipe
    );
    assert_eq!(
        read(&FailingFile { fail_len: false }, &wal_id())
            .unwrap_err()
            .kind(),
        ErrorKind::PermissionDenied
    );
}

#[test]
fn lsn_at_the_top_of_the_range_cannot_repeat() {
    let records = vec![
        rec(
            u64::MAX - 1,
            1,
            RecordBody::Put {
                key: b"a".to_vec(),
                value: b"1".to_vec(),
            },
        ),
        rec(u64::MAX, 1, RecordBody::Delete { key: b"a".to_vec() }),
        rec(
            u64::MAX,
            1,
            RecordBody::Commit {
                commit_time: 5,
                change_count: 0,
            },
        ),
    ];
    let (bytes, starts, _) = build(&records);
    let read = read_bytes(&bytes, &wal_id());
    assert_eq!(read.records, records[..2]);
    assert_eq!(
        read.damaged,
        Some(crashdb::wal::Corruption {
            offset: off(starts[2]),
            error: WalError::LsnExhausted { found: u64::MAX }
        })
    );
    assert_eq!(read.after_damage, Vec::new());
}

#[test]
fn lsn_exhausted_reports_the_previous_lsn_not_the_next_one() {
    let records = vec![
        rec(
            u64::MAX - 1,
            1,
            RecordBody::Put {
                key: b"a".to_vec(),
                value: b"1".to_vec(),
            },
        ),
        rec(u64::MAX, 1, RecordBody::Delete { key: b"a".to_vec() }),
        rec(
            42,
            1,
            RecordBody::Commit {
                commit_time: 5,
                change_count: 0,
            },
        ),
    ];
    let (bytes, starts, _) = build(&records);
    let read = read_bytes(&bytes, &wal_id());
    assert_eq!(read.records, records[..2]);
    assert_eq!(
        read.damaged,
        Some(crashdb::wal::Corruption {
            offset: off(starts[2]),
            error: WalError::LsnExhausted { found: u64::MAX }
        })
    );
    assert_eq!(read.after_damage, Vec::new());
}

struct MeasuredFile {
    bytes: Vec<u8>,
    largest_read: Cell<usize>,
    reads: Cell<usize>,
}

impl DiskFile for MeasuredFile {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.largest_read
            .set(self.largest_read.get().max(buf.len()));
        self.reads.set(self.reads.get().saturating_add(1));
        let start = usize::try_from(offset).map_err(io::Error::other)?;
        let mut tail = self.bytes.get(start..).unwrap_or_default();
        tail.read(buf)
    }

    fn write_at(&mut self, _offset: u64, _buf: &[u8]) -> io::Result<()> {
        Err(io::Error::from(ErrorKind::Unsupported))
    }

    fn sync(&mut self) -> io::Result<()> {
        Err(io::Error::from(ErrorKind::Unsupported))
    }

    fn sync_soon(&mut self) -> io::Result<()> {
        Err(io::Error::from(ErrorKind::Unsupported))
    }

    fn check_sync(&self) -> io::Result<()> {
        Ok(())
    }

    fn set_len(&mut self, _len: u64) -> io::Result<()> {
        Err(io::Error::from(ErrorKind::Unsupported))
    }

    fn len(&self) -> io::Result<u64> {
        u64::try_from(self.bytes.len()).map_err(io::Error::other)
    }

    fn try_lock(&mut self) -> io::Result<bool> {
        Err(io::Error::from(ErrorKind::Unsupported))
    }
}

#[test]
fn a_long_journal_is_read_in_pieces_with_the_same_result() {
    let mut bytes = Vec::new();
    for lsn in 0..400_u64 {
        let short = usize::try_from(lsn % 7).unwrap_or_default();
        let record = rec(
            lsn,
            1,
            RecordBody::Put {
                key: vec![b'k'; MAX_KEY_LEN],
                value: vec![b'v'; MAX_VALUE_LEN.saturating_sub(short)],
            },
        );
        let encoded = encode_at(&record, bytes.len());
        bytes.extend(encoded);
    }
    for damaged in [None, Some(100), Some(bytes.len() / 2)] {
        let mut copy = bytes.clone();
        if let Some(byte) = damaged.and_then(|position| copy.get_mut(position)) {
            *byte ^= 1;
        }
        let file = MeasuredFile {
            bytes: copy,
            largest_read: Cell::new(0),
            reads: Cell::new(0),
        };
        let from_file = read(&file, &wal_id()).unwrap();
        assert_eq!(from_file, read_bytes(&file.bytes, &wal_id()));
        assert!(file.largest_read.get() <= 64 * 1024);
        assert!(
            file.reads.get()
                <= (file.bytes.len() / (63 * 1024))
                    .saturating_add(1)
                    .saturating_mul(2)
        );
        assert_eq!(
            from_file
                .records
                .len()
                .saturating_add(from_file.after_damage.len()),
            if damaged.is_some() { 399 } else { 400 }
        );
    }
}

#[test]
fn a_short_journal_is_read_from_disk_once() {
    let mut bytes = Vec::new();
    for lsn in 0..30_u64 {
        let record = rec(lsn, 1, RecordBody::Delete { key: b"k".to_vec() });
        let encoded = encode_at(&record, bytes.len());
        bytes.extend(encoded);
    }
    let file = MeasuredFile {
        bytes,
        largest_read: Cell::new(0),
        reads: Cell::new(0),
    };
    assert_eq!(read(&file, &wal_id()).unwrap().records.len(), 30);
    assert_eq!(file.reads.get(), 1);
}

#[test]
fn encode_into_matches_reference_bytes_for_every_variant_and_offset() {
    let cases = [
        (
            0_u64,
            rec(
                1,
                1,
                RecordBody::Begin {
                    goal: "holiday discount".to_owned(),
                    confirmed_through: 0,
                },
            ),
            TYPE_BEGIN,
            {
                let mut p = Vec::new();
                p.extend_from_slice(&0_u64.to_le_bytes());
                p.extend_from_slice(&16_u16.to_le_bytes());
                p.extend_from_slice(b"holiday discount");
                p
            },
        ),
        (
            37_u64,
            rec(
                2,
                1,
                RecordBody::Put {
                    key: b"item/1".to_vec(),
                    value: vec![0xAB; MAX_VALUE_LEN],
                },
            ),
            TYPE_PUT,
            {
                let mut p = Vec::new();
                p.extend_from_slice(&6_u16.to_le_bytes());
                p.extend_from_slice(&u16::try_from(MAX_VALUE_LEN).unwrap().to_le_bytes());
                p.extend_from_slice(b"item/1");
                p.extend_from_slice(&vec![0xAB; MAX_VALUE_LEN]);
                p
            },
        ),
        (
            5000_u64,
            rec(
                3,
                1,
                RecordBody::Delete {
                    key: vec![b'd'; MAX_KEY_LEN],
                },
            ),
            TYPE_DELETE,
            {
                let mut p = Vec::new();
                p.extend_from_slice(&u16::try_from(MAX_KEY_LEN).unwrap().to_le_bytes());
                p.extend_from_slice(&[b'd'; MAX_KEY_LEN]);
                p
            },
        ),
        (
            12_345_u64,
            rec(
                4,
                1,
                RecordBody::Commit {
                    commit_time: 1_700_000_000,
                    change_count: 2,
                },
            ),
            TYPE_COMMIT,
            {
                let mut p = Vec::new();
                p.extend_from_slice(&1_700_000_000_u64.to_le_bytes());
                p.extend_from_slice(&2_u32.to_le_bytes());
                p
            },
        ),
    ];

    let mut journal = b"prefix".to_vec();
    for (offset, record, kind, payload) in cases {
        let expected = raw_record(offset, record.lsn, record.tx_id, kind, &payload);
        let record_ref = RecordRef {
            lsn: record.lsn,
            tx_id: record.tx_id,
            body: record.body.as_ref(),
        };
        assert_eq!(record_ref.encoded_len().unwrap(), expected.len());
        assert_eq!(record.encode(offset, &wal_id()).unwrap(), expected);

        let mut buf = Vec::new();
        record.encode_into(&mut buf, offset, &wal_id()).unwrap();
        assert_eq!(buf, expected);

        let start = journal.len();
        record_ref
            .encode_into(&mut journal, offset, &wal_id())
            .unwrap();
        assert_eq!(&journal[start..], expected.as_slice());
        let (decoded, consumed) = decode_record(&journal[start..], offset, &wal_id()).unwrap();
        assert_eq!(consumed, expected.len());
        assert_eq!(decoded, record);
    }
}

#[test]
fn encode_into_leaves_buffer_untouched_on_validation_error() {
    let invalid = [
        rec(
            1,
            1,
            RecordBody::Begin {
                goal: "a".repeat(MAX_GOAL_CHARS + 1),
                confirmed_through: 0,
            },
        ),
        rec(
            1,
            1,
            RecordBody::Begin {
                goal: "é".repeat((MAX_GOAL_BYTES / 2) + 1),
                confirmed_through: 0,
            },
        ),
        rec(
            1,
            1,
            RecordBody::Put {
                key: vec![b'k'; MAX_KEY_LEN + 1],
                value: b"v".to_vec(),
            },
        ),
        rec(
            1,
            1,
            RecordBody::Put {
                key: b"k".to_vec(),
                value: vec![b'v'; MAX_VALUE_LEN + 1],
            },
        ),
        rec(
            1,
            1,
            RecordBody::Delete {
                key: vec![b'k'; MAX_KEY_LEN + 1],
            },
        ),
        rec(
            1,
            1,
            RecordBody::Commit {
                commit_time: 1,
                change_count: u32::try_from(MAX_TX_CHANGES + 1).unwrap(),
            },
        ),
    ];

    for record in invalid {
        let mut buf = b"sentinel".to_vec();
        let err = record.encode_into(&mut buf, 0, &wal_id()).unwrap_err();
        assert_ne!(err.to_string(), "");
        assert_eq!(buf, b"sentinel");
        let record_ref = RecordRef {
            lsn: record.lsn,
            tx_id: record.tx_id,
            body: record.body.as_ref(),
        };
        assert_eq!(record_ref.encoded_len(), Err(err));
    }
}
