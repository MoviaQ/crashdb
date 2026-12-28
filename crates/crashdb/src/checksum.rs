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
fn crc32c_sw(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in data {
        let [low, ..] = (crc ^ u32::from(byte)).to_le_bytes();
        crc = (crc >> 8) ^ CRC32C_TABLE[usize::from(low)];
    }
    !crc
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "crc")]
fn crc32c_aarch64(data: &[u8]) -> u32 {
    use std::arch::aarch64::{__crc32cb, __crc32cd};

    let mut crc = !0u32;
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
                c0 = __crc32cd(c0, u64::from_le_bytes(*w0));
                c1 = __crc32cd(c1, u64::from_le_bytes(*w1));
                c2 = __crc32cd(c2, u64::from_le_bytes(*w2));
            }
            crc = gf2_apply(&SHIFT_BLOCK, c0) ^ c1;
            crc = gf2_apply(&SHIFT_BLOCK, crc) ^ c2;
        }
    }
    let (chunks, remainder) = rest.as_chunks::<8>();
    for chunk in chunks {
        crc = __crc32cd(crc, u64::from_le_bytes(*chunk));
    }
    for &byte in remainder {
        crc = __crc32cb(crc, byte);
    }
    !crc
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.2")]
fn crc32c_x86_64(data: &[u8]) -> u32 {
    use std::arch::x86_64::{_mm_crc32_u8, _mm_crc32_u64};

    let mut crc = !0u32;
    let (triples, rest) = data.as_chunks::<PARALLEL_STRIDE>();
    for triple in triples {
        if let ([lane0, lane1, lane2], _) = triple.as_chunks::<PARALLEL_BLOCK>() {
            let mut c0 = u64::from(crc);
            let mut c1 = 0u64;
            let mut c2 = 0u64;
            let (a, _) = lane0.as_chunks::<8>();
            let (b, _) = lane1.as_chunks::<8>();
            let (c, _) = lane2.as_chunks::<8>();
            for ((w0, w1), w2) in a.iter().zip(b.iter()).zip(c.iter()) {
                c0 = _mm_crc32_u64(c0, u64::from_le_bytes(*w0));
                c1 = _mm_crc32_u64(c1, u64::from_le_bytes(*w1));
                c2 = _mm_crc32_u64(c2, u64::from_le_bytes(*w2));
            }
            let [a0, a1, a2, a3, ..] = c0.to_le_bytes();
            let [b0, b1, b2, b3, ..] = c1.to_le_bytes();
            let [d0, d1, d2, d3, ..] = c2.to_le_bytes();
            crc = gf2_apply(&SHIFT_BLOCK, u32::from_le_bytes([a0, a1, a2, a3]))
                ^ u32::from_le_bytes([b0, b1, b2, b3]);
            crc = gf2_apply(&SHIFT_BLOCK, crc) ^ u32::from_le_bytes([d0, d1, d2, d3]);
        }
    }
    let mut acc = u64::from(crc);
    let (chunks, remainder) = rest.as_chunks::<8>();
    for chunk in chunks {
        acc = _mm_crc32_u64(acc, u64::from_le_bytes(*chunk));
    }
    let [b0, b1, b2, b3, ..] = acc.to_le_bytes();
    let mut crc = u32::from_le_bytes([b0, b1, b2, b3]);
    for &byte in remainder {
        crc = _mm_crc32_u8(crc, byte);
    }
    !crc
}

pub fn crc32c(data: &[u8]) -> u32 {
    #[cfg(target_arch = "aarch64")]
    if std::arch::is_aarch64_feature_detected!("crc") {
        #[expect(
            unsafe_code,
            reason = "hardware CRC32C intrinsic requires target feature verified at runtime"
        )]
        // SAFETY: is_aarch64_feature_detected!("crc") confirmed the CPU supports CRC32C instructions.
        return unsafe { crc32c_aarch64(data) };
    }
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("sse4.2") {
        #[expect(
            unsafe_code,
            reason = "hardware CRC32C intrinsic requires target feature verified at runtime"
        )]
        // SAFETY: is_x86_feature_detected!("sse4.2") confirmed the CPU supports SSE4.2 CRC32C instructions.
        return unsafe { crc32c_x86_64(data) };
    }
    crc32c_sw(data)
}

#[cfg(test)]
mod tests {
    use super::{crc32c, crc32c_sw};

    #[test]
    fn matches_standard_test_vector() {
        assert_eq!(crc32c(b"123456789"), 0xE306_9283);
        assert_eq!(crc32c_sw(b"123456789"), 0xE306_9283);
    }

    #[test]
    fn empty_input_returns_zero() {
        assert_eq!(crc32c(&[]), 0);
        assert_eq!(crc32c_sw(&[]), 0);
    }

    #[test]
    fn hardware_and_software_match_across_lengths() {
        let mut buf = [0u8; 8192];
        for (idx, slot) in buf.iter_mut().enumerate() {
            *slot = u8::try_from((idx.wrapping_mul(37).wrapping_add(13)) & 0xFF).unwrap();
        }
        for len in (0..=65).chain([127, 128, 255, 1024, 4079, 4080, 4081, 4092, 8192]) {
            assert_eq!(crc32c(&buf[..len]), crc32c_sw(&buf[..len]), "len={len}");
        }
    }

    #[test]
    fn detects_single_bit_flip() {
        let original = b"crashdb checksum check";
        let expected = crc32c(original);
        assert_eq!(crc32c_sw(original), expected);
        for i in 0..original.len() {
            for bit in 0..8 {
                let mut mutated = *original;
                mutated[i] ^= 1 << bit;
                assert_ne!(crc32c(&mutated), expected);
                assert_ne!(crc32c_sw(&mutated), expected);
            }
        }
    }
}
