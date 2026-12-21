//! Suma kontrolna CRC32C (Castagnoli) do wykrywania uszkodzeń danych na dysku.

/// Odbity wielomian Castagnoli (RFC 3720 / iSCSI).
const CRC32C_POLY: u32 = 0x82F6_3B78;

#[expect(
    clippy::cast_possible_truncation,
    clippy::as_conversions,
    clippy::indexing_slicing,
    reason = "tablica powstaje przy kompilacji: przepełnienie albo zły indeks przerwie budowanie"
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

/// Oblicza sumę kontrolną CRC32C dla podanego ciągu bajtów.
#[expect(
    clippy::indexing_slicing,
    reason = "indeks to jeden bajt, a tablica ma 256 pozycji"
)]
pub fn crc32c(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in data {
        let [low, ..] = (crc ^ u32::from(byte)).to_le_bytes();
        crc = (crc >> 8) ^ CRC32C_TABLE[usize::from(low)];
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::crc32c;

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
