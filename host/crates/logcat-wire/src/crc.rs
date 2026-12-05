//! CRC-32 IEEE, the one of `zlib.crc32` (wire-format section 3).

/// Continues a CRC over more bytes. Start with 0.
///
/// Bit by bit: a full dump is under 512 KB, and a table is not worth its bytes on a chip.
#[must_use]
pub fn crc32(crc: u32, data: &[u8]) -> u32 {
    let mut value = !crc;
    for &byte in data {
        value ^= u32::from(byte);
        for _ in 0..8 {
            let low_bit = value & 1;
            value = (value >> 1) ^ (0xEDB8_8320 * low_bit);
        }
    }
    !value
}
