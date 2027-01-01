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

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
const PARALLEL_BLOCK: usize = 1360;

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
const PARALLEL_STRIDE: usize = 4080;

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
const _: () = assert!(PARALLEL_STRIDE == PARALLEL_BLOCK * 3);

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
const SHIFT_BLOCK: [u32; 32] = [
    0x7911_3270,
    0xF222_64E0,
    0xE1A8_BF31,
    0xC6BD_0893,
    0x8896_67D7,
    0x14C0_B95F,
    0x2981_72BE,
    0x5302_E57C,
    0xA605_CAF8,
    0x49E7_E301,
    0x93CF_C602,
    0x2273_FAF5,
    0x44E7_F5EA,
    0x89CF_EBD4,
    0x1673_A159,
    0x2CE7_42B2,
    0x59CE_8564,
    0xB39D_0AC8,
    0x62D6_6361,
    0xC5AC_C6C2,
    0x8EB5_FB75,
    0x1887_801B,
    0x310F_0036,
    0x621E_006C,
    0xC43C_00D8,
    0x8D94_7741,
    0x1EC4_9873,
    0x3D89_30E6,
    0x7B12_61CC,
    0xF624_C398,
    0xE9A5_F1C1,
    0xD6A7_9573,
];

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
fn gf2_apply(mat: &[u32; 32], vec: u32) -> u32 {
    let mut sum = 0u32;
    for (i, &row) in mat.iter().enumerate() {
        if (vec >> i) & 1 != 0 {
            sum ^= row;
        }
    }
    sum
}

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

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
#[cfg_attr(target_arch = "aarch64", target_feature(enable = "crc"))]
#[cfg_attr(target_arch = "x86_64", target_feature(enable = "sse4.2"))]
fn add_u64(crc: u32, word: u64) -> u32 {
    #[cfg(target_arch = "aarch64")]
    {
        std::arch::aarch64::__crc32cd(crc, word)
    }
    #[cfg(target_arch = "x86_64")]
    {
        let [b0, b1, b2, b3, ..] =
            std::arch::x86_64::_mm_crc32_u64(u64::from(crc), word).to_le_bytes();
        u32::from_le_bytes([b0, b1, b2, b3])
    }
}

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
#[cfg_attr(target_arch = "aarch64", target_feature(enable = "crc"))]
#[cfg_attr(target_arch = "x86_64", target_feature(enable = "sse4.2"))]
fn update_by_processor(mut crc: u32, data: &[u8]) -> u32 {
    #[cfg(target_arch = "aarch64")]
    use std::arch::aarch64::__crc32cb as add_byte;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::_mm_crc32_u8 as add_byte;

    let (triples, rest) = data.as_chunks::<PARALLEL_STRIDE>();
    for triple in triples {
        if let ([lane0, lane1, lane2], _) = triple.as_chunks::<PARALLEL_BLOCK>() {
            let mut c0 = crc;
            let mut c1 = 0u32;
            let mut c2 = 0u32;
            let (a, _) = lane0.as_chunks::<8>();
            let (b, _) = lane1.as_chunks::<8>();
            let (c, _) = lane2.as_chunks::<8>();
            for ((w0, w1), w2) in a.iter().zip(b.iter()).zip(c.iter()) {
                c0 = add_u64(c0, u64::from_le_bytes(*w0));
                c1 = add_u64(c1, u64::from_le_bytes(*w1));
                c2 = add_u64(c2, u64::from_le_bytes(*w2));
            }
            crc = gf2_apply(&SHIFT_BLOCK, c0) ^ c1;
            crc = gf2_apply(&SHIFT_BLOCK, crc) ^ c2;
        }
    }
    let (chunks, remainder) = rest.as_chunks::<8>();
    for chunk in chunks {
        crc = add_u64(crc, u64::from_le_bytes(*chunk));
    }
    for &byte in remainder {
        crc = add_byte(crc, byte);
    }
    crc
}

pub fn crc32c(data: &[u8]) -> u32 {
    crc32c_parts(&[data])
}

fn crc32c_parts_by_table(parts: &[&[u8]]) -> u32 {
    let mut crc = !0u32;
    for part in parts {
        crc = update_by_table(crc, part);
    }
    !crc
}

pub fn crc32c_parts(parts: &[&[u8]]) -> u32 {
    #[cfg(target_arch = "aarch64")]
    let supported = std::arch::is_aarch64_feature_detected!("crc");
    #[cfg(target_arch = "x86_64")]
    let supported = std::arch::is_x86_feature_detected!("sse4.2");

    #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
    if supported {
        let mut crc = !0u32;
        for part in parts {
            #[expect(
                unsafe_code,
                reason = "the processor instruction for CRC32C may be called only after detecting it"
            )]
            // SAFETY: the processor feature that the function enables was detected above.
            let next = unsafe { update_by_processor(crc, part) };
            crc = next;
        }
        return !crc;
    }
    crc32c_parts_by_table(parts)
}

#[cfg(test)]
mod tests {
    use super::{CRC32C_POLY, crc32c, crc32c_parts, crc32c_parts_by_table, update_by_table};

    #[test]
    fn both_ways_of_counting_agree_at_every_length_and_alignment() {
        let data: Vec<u8> = (0..64_u8).map(|byte| byte.wrapping_mul(151)).collect();
        for start in 0..8 {
            for end in start..=data.len() {
                let part = &data[start..end];
                assert_eq!(crc32c(part), !update_by_table(!0, part));
            }
        }
    }

    #[test]
    fn matches_standard_test_vector() {
        assert_eq!(crc32c(b"123456789"), 0xE306_9283);
        assert_eq!(!update_by_table(!0, b"123456789"), 0xE306_9283);
    }

    #[test]
    fn empty_input_returns_zero() {
        assert_eq!(crc32c(&[]), 0);
        assert_eq!(!update_by_table(!0, &[]), 0);
    }

    #[test]
    fn hardware_and_software_match_across_lengths() {
        let mut buf = [0u8; 8192];
        for (idx, slot) in buf.iter_mut().enumerate() {
            *slot = u8::try_from((idx.wrapping_mul(37).wrapping_add(13)) & 0xFF).unwrap();
        }
        for len in (0..=65).chain([127, 128, 255, 1024, 4079, 4080, 4081, 4092, 8192]) {
            assert_eq!(
                crc32c(&buf[..len]),
                !update_by_table(!0, &buf[..len]),
                "len={len}"
            );
        }
    }

    fn bit_by_bit(data: &[u8]) -> u32 {
        !data.iter().fold(!0u32, |crc, &byte| {
            (0..8).fold(crc ^ u32::from(byte), |crc, _| {
                (crc >> 1) ^ (CRC32C_POLY & (crc & 1).wrapping_neg())
            })
        })
    }

    #[test]
    fn both_ways_of_counting_match_the_bit_by_bit_definition() {
        let data: Vec<u8> = (0..8200_u32)
            .map(|i| i.wrapping_mul(2_654_435_761).to_le_bytes()[3])
            .collect();
        for start in 0..8 {
            for len in (0..=80).chain([4079, 4080, 4081, 4096, 8160]) {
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
    fn detects_single_bit_flip() {
        let original = b"crashdb checksum check";
        let expected = crc32c(original);
        assert_eq!(!update_by_table(!0, original), expected);
        for i in 0..original.len() {
            for bit in 0..8 {
                let mut mutated = *original;
                mutated[i] ^= 1 << bit;
                assert_ne!(crc32c(&mutated), expected);
                assert_ne!(!update_by_table(!0, &mutated), expected);
            }
        }
    }

    #[test]
    fn parts_matches_single_buffer_across_splits_and_lengths() {
        assert_eq!(crc32c_parts(&[]), crc32c(&[]));
        assert_eq!(crc32c_parts(&[b""]), crc32c(&[]));
        assert_eq!(crc32c_parts(&[b"123456789"]), 0xE306_9283);
        assert_eq!(crc32c_parts(&[b"123", b"", b"4567", b"89"]), 0xE306_9283);

        let data: Vec<u8> = (0..8200_u32)
            .map(|i| i.wrapping_mul(2_654_435_761).to_le_bytes()[3])
            .collect();
        for &(a, b, c) in &[
            (0, 0, 16),
            (1, 3, 7),
            (16, 24, 64),
            (16, 24, 4120),
            (13, 21, 5000),
            (4079, 4081, 8200),
            (4080, 4088, 8200),
        ] {
            let expected = crc32c(&data[..c]);
            let parts = [&data[..a], &data[a..b], &data[b..c]];
            assert_eq!(crc32c_parts(&parts), expected, "splits {a}, {b}, {c}");
            assert_eq!(
                crc32c_parts_by_table(&parts),
                expected,
                "table splits {a}, {b}, {c}"
            );
        }
    }
}
