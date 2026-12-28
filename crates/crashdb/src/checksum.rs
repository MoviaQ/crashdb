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
fn update_by_table(mut crc: u32, data: &[u8]) -> u32 {
    let (blocks, tail) = data.as_chunks::<SLICES>();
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
    crc
}

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
#[cfg_attr(target_arch = "aarch64", target_feature(enable = "crc"))]
#[cfg_attr(target_arch = "x86_64", target_feature(enable = "sse4.2"))]
fn update_by_processor(crc: u32, data: &[u8]) -> u32 {
    #[cfg(target_arch = "aarch64")]
    use std::arch::aarch64::{__crc32cb as add_byte, __crc32cd as add_word};
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::{_mm_crc32_u8 as add_byte, _mm_crc32_u64};

    #[cfg(target_arch = "x86_64")]
    let add_word = |crc: u32, word: u64| {
        let [a, b, c, d, ..] = _mm_crc32_u64(u64::from(crc), word).to_le_bytes();
        u32::from_le_bytes([a, b, c, d])
    };

    let (words, rest) = data.as_chunks::<8>();
    let crc = words
        .iter()
        .fold(crc, |crc, word| add_word(crc, u64::from_le_bytes(*word)));
    rest.iter().fold(crc, |crc, byte| add_byte(crc, *byte))
}

fn update(crc: u32, data: &[u8]) -> u32 {
    #[cfg(target_arch = "aarch64")]
    let supported = std::arch::is_aarch64_feature_detected!("crc");
    #[cfg(target_arch = "x86_64")]
    let supported = std::arch::is_x86_feature_detected!("sse4.2");

    #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
    if supported {
        #[expect(
            unsafe_code,
            reason = "the processor instruction for CRC32C may be called only after detecting it"
        )]
        // SAFETY: the processor feature that the function enables was detected above.
        return unsafe { update_by_processor(crc, data) };
    }
    update_by_table(crc, data)
}

pub fn crc32c(data: &[u8]) -> u32 {
    !update(!0, data)
}

#[cfg(test)]
mod tests {
    use super::{CRC32C_POLY, crc32c, update_by_table};

    fn bit_by_bit(data: &[u8]) -> u32 {
        !data.iter().fold(!0u32, |crc, &byte| {
            (0..8).fold(crc ^ u32::from(byte), |crc, _| {
                (crc >> 1) ^ (CRC32C_POLY & (crc & 1).wrapping_neg())
            })
        })
    }

    #[test]
    fn both_ways_of_counting_match_the_bit_by_bit_definition() {
        let data: Vec<u8> = (0..4200_u32)
            .map(|i| i.wrapping_mul(2_654_435_761).to_le_bytes()[3])
            .collect();
        for start in 0..17 {
            for len in (0..=80).chain([4092, 4096]) {
                let part = &data[start..start + len];
                let expected = bit_by_bit(part);
                assert_eq!(crc32c(part), expected, "start {start}, len {len}");
                assert_eq!(
                    !update_by_table(!0, part),
                    expected,
                    "start {start}, len {len}"
                );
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
