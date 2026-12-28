use std::sync::LazyLock;

const CRC32C_POLY: u32 = 0x82F6_3B78;

const SLICES: usize = 16;

static CRC32C_TABLES: LazyLock<[[u32; 256]; SLICES]> = LazyLock::new(crc32c_tables);

#[expect(
    clippy::indexing_slicing,
    reason = "the index is one byte, and the table has 256 positions"
)]
fn crc32c_tables() -> [[u32; 256]; SLICES] {
    let mut first = [0u32; 256];
    for (entry, byte) in first.iter_mut().zip(0u32..) {
        *entry = (0..8).fold(byte, |crc, _| {
            if crc & 1 != 0 {
                (crc >> 1) ^ CRC32C_POLY
            } else {
                crc >> 1
            }
        });
    }
    let mut tables = [[0u32; 256]; SLICES];
    let mut previous = first;
    for table in &mut tables {
        *table = previous;
        previous = previous.map(|crc| {
            let [low, ..] = crc.to_le_bytes();
            (crc >> 8) ^ first[usize::from(low)]
        });
    }
    tables
}

#[expect(
    clippy::indexing_slicing,
    reason = "every index is one byte, and each table has 256 positions"
)]
pub fn crc32c(data: &[u8]) -> u32 {
    let (blocks, tail) = data.as_chunks::<SLICES>();
    let mut crc = !0u32;
    for block in blocks {
        let mut mixed = *block;
        for (byte, state) in mixed.iter_mut().zip(crc.to_le_bytes()) {
            *byte ^= state;
        }
        crc = mixed
            .iter()
            .zip(CRC32C_TABLES.iter().rev())
            .fold(0, |sum, (&byte, table)| sum ^ table[usize::from(byte)]);
    }
    for &byte in tail {
        let [low, ..] = (crc ^ u32::from(byte)).to_le_bytes();
        crc = (crc >> 8) ^ CRC32C_TABLES[0][usize::from(low)];
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::{CRC32C_POLY, crc32c};

    fn bit_by_bit(data: &[u8]) -> u32 {
        !data.iter().fold(!0u32, |crc, &byte| {
            (0..8).fold(crc ^ u32::from(byte), |crc, _| {
                (crc >> 1) ^ (CRC32C_POLY & (crc & 1).wrapping_neg())
            })
        })
    }

    #[test]
    fn every_length_and_alignment_matches_the_bit_by_bit_definition() {
        let data: Vec<u8> = (0..4200_u32)
            .map(|i| i.wrapping_mul(2_654_435_761).to_le_bytes()[3])
            .collect();
        for start in 0..17 {
            for len in (0..=80).chain([4092, 4096]) {
                let part = &data[start..start + len];
                assert_eq!(crc32c(part), bit_by_bit(part), "start {start}, len {len}");
            }
        }
    }

    #[test]
    fn matches_standard_test_vector() {
        assert_eq!(crc32c(b"123456789"), 0xE306_9283);
    }

    #[test]
    fn empty_input_returns_zero() {
        assert_eq!(crc32c(&[]), 0);
    }

    #[test]
    fn detects_single_bit_flip() {
        let original = b"crashdb checksum check";
        let expected = crc32c(original);
        for i in 0..original.len() {
            for bit in 0..8 {
                let mut mutated = *original;
                mutated[i] ^= 1 << bit;
                assert_ne!(crc32c(&mutated), expected);
            }
        }
    }
}
