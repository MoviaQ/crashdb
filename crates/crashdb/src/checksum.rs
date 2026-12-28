const CRC32C_POLY: u32 = 0x82F6_3B78;

#[expect(
    clippy::cast_possible_truncation,
    clippy::as_conversions,
    clippy::indexing_slicing,
    reason = "the table is built at compile time: overflow or a bad index would break the build"
)]
const CRC32C_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut j = 0;
        while j < 8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ CRC32C_POLY;
            } else {
                crc >>= 1;
            }
            j += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

#[expect(
    clippy::indexing_slicing,
    reason = "the index is one byte, and the table has 256 positions"
)]
fn update_by_table(mut crc: u32, data: &[u8]) -> u32 {
    for &byte in data {
        let [low, ..] = (crc ^ u32::from(byte)).to_le_bytes();
        crc = (crc >> 8) ^ CRC32C_TABLE[usize::from(low)];
    }
    crc
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "crc")]
fn update_by_processor(crc: u32, data: &[u8]) -> u32 {
    use std::arch::aarch64::{__crc32cb, __crc32cd};

    let (words, rest) = data.as_chunks::<8>();
    let crc = words
        .iter()
        .fold(crc, |crc, word| __crc32cd(crc, u64::from_le_bytes(*word)));
    rest.iter().fold(crc, |crc, byte| __crc32cb(crc, *byte))
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.2")]
fn update_by_processor(crc: u32, data: &[u8]) -> u32 {
    use std::arch::x86_64::{_mm_crc32_u8, _mm_crc32_u64};

    let (words, rest) = data.as_chunks::<8>();
    let crc = words.iter().fold(u64::from(crc), |crc, word| {
        _mm_crc32_u64(crc, u64::from_le_bytes(*word))
    });
    let [a, b, c, d, ..] = crc.to_le_bytes();
    rest.iter()
        .fold(u32::from_le_bytes([a, b, c, d]), |crc, byte| {
            _mm_crc32_u8(crc, *byte)
        })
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
    use super::{crc32c, update, update_by_table};

    #[test]
    fn both_ways_of_counting_agree_at_every_length_and_alignment() {
        let data: Vec<u8> = (0..64_u8).map(|byte| byte.wrapping_mul(151)).collect();
        for start in 0..8 {
            for end in start..=data.len() {
                let part = &data[start..end];
                assert_eq!(update(!0, part), update_by_table(!0, part));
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
