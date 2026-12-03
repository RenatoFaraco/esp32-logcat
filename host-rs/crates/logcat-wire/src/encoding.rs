//! The encoding of a saved file (wire-format section 4, reading rule): a byte order mark is
//! honored and removed, and UTF-16 without one is recognized by its NUL bytes. UTF-16 comes out
//! as UTF-8, so a file rewritten by Windows PowerShell 5.1 replays like the original.
//!
//! The bytes can come in pieces of any size: the result does not depend on how they are cut.

use alloc::vec::Vec;

const BOM_UTF8: &[u8] = b"\xef\xbb\xbf";
const BOM_UTF16_LE: &[u8] = b"\xff\xfe";
const BOM_UTF16_BE: &[u8] = b"\xfe\xff";
/// Enough to recognize UTF-16 without a byte order mark.
pub const SNIFF_BYTES: usize = 64;
const REPLACEMENT: char = '\u{fffd}';

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Encoding {
    /// UTF-8, or any bytes: passed on as they are.
    Bytes,
    Utf16Le,
    Utf16Be,
}

/// Turns the bytes of a file into what the pipeline reads.
#[derive(Debug, Default)]
pub struct Decoder {
    /// The first bytes, until the encoding is known.
    head: Vec<u8>,
    encoding: Option<Encoding>,
    /// Half of a UTF-16 unit.
    odd: Option<u8>,
    /// A high surrogate waiting for its pair.
    high: Option<u16>,
}

impl Decoder {
    /// A decoder for a new file.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The next bytes of the file.
    pub fn feed(&mut self, data: &[u8]) -> Vec<u8> {
        if self.encoding.is_some() {
            return self.decode(data);
        }
        self.head.extend_from_slice(data);
        if self.head.len() < SNIFF_BYTES {
            return Vec::new();
        }
        self.sniff()
    }

    /// The file ended: what is left, with a replacement character for half a character.
    pub fn finish(&mut self) -> Vec<u8> {
        let mut out = if self.encoding.is_none() {
            self.sniff()
        } else {
            Vec::new()
        };
        // A surrogate and a lone byte at the end are one cut character: one replacement.
        let high = self.high.take().is_some();
        let odd = self.odd.take().is_some();
        if high || odd {
            push(&mut out, REPLACEMENT);
        }
        out
    }

    fn sniff(&mut self) -> Vec<u8> {
        let head = core::mem::take(&mut self.head);
        // Only the first bytes decide, however many came in the first read.
        let (encoding, bom) = detect(head.get(..SNIFF_BYTES).unwrap_or(&head));
        self.encoding = Some(encoding);
        self.decode(head.get(bom..).unwrap_or_default())
    }

    fn decode(&mut self, data: &[u8]) -> Vec<u8> {
        let little = match self.encoding {
            Some(Encoding::Utf16Le) => true,
            Some(Encoding::Utf16Be) => false,
            _ => return data.to_vec(),
        };
        let mut out = Vec::with_capacity(data.len());
        for &byte in data {
            let Some(first) = self.odd.take() else {
                self.odd = Some(byte);
                continue;
            };
            let unit = if little {
                u16::from_le_bytes([first, byte])
            } else {
                u16::from_be_bytes([first, byte])
            };
            self.unit(unit, &mut out);
        }
        out
    }

    fn unit(&mut self, unit: u16, out: &mut Vec<u8>) {
        if let Some(high) = self.high.take() {
            if is_low(unit) {
                let code =
                    0x1_0000 + ((u32::from(high) - 0xd800) << 10) + (u32::from(unit) - 0xdc00);
                push(out, char::from_u32(code).unwrap_or(REPLACEMENT));
                return;
            }
            push(out, REPLACEMENT);
        }
        if is_high(unit) {
            self.high = Some(unit);
        } else {
            // A lone low surrogate has no char: it is replaced.
            push(out, char::from_u32(u32::from(unit)).unwrap_or(REPLACEMENT));
        }
    }
}

fn is_high(unit: u16) -> bool {
    (0xd800..0xdc00).contains(&unit)
}

fn is_low(unit: u16) -> bool {
    (0xdc00..0xe000).contains(&unit)
}

fn push(out: &mut Vec<u8>, character: char) {
    let mut buffer = [0; 4];
    out.extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
}

/// The encoding, and the length of the byte order mark.
fn detect(head: &[u8]) -> (Encoding, usize) {
    for (bom, encoding) in [
        (BOM_UTF8, Encoding::Bytes),
        (BOM_UTF16_LE, Encoding::Utf16Le),
        (BOM_UTF16_BE, Encoding::Utf16Be),
    ] {
        if head.starts_with(bom) {
            return (encoding, bom.len());
        }
    }
    // ASCII in UTF-16 has a NUL in every other byte. Device lines never have a NUL, so a half
    // that is mostly NUL (over 40%) next to one that hardly has any (under 10%) is a safe sign.
    if head.len() >= 4 {
        let nuls = |start: usize| -> (usize, usize) {
            let half = head.iter().skip(start).step_by(2);
            let total = half.clone().count();
            (half.filter(|&&byte| byte == 0).count(), total)
        };
        let (even, even_total) = nuls(0);
        let (odd, odd_total) = nuls(1);
        if odd * 10 > odd_total * 4 && even * 10 < even_total {
            return (Encoding::Utf16Le, 0);
        }
        if even * 10 > even_total * 4 && odd * 10 < odd_total {
            return (Encoding::Utf16Be, 0);
        }
    }
    (Encoding::Bytes, 0)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::indexing_slicing)]

    use super::*;
    use alloc::vec;

    fn decoded(data: &[u8], cut: usize) -> Vec<u8> {
        let mut decoder = Decoder::new();
        let mut out = Vec::new();
        for piece in data.chunks(cut) {
            out.extend(decoder.feed(piece));
        }
        out.extend(decoder.finish());
        out
    }

    fn le(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn bytes_pass_through() {
        assert_eq!(decoded(b"a\xffb\n", 1), b"a\xffb\n");
        assert_eq!(decoded(b"", 1), b"");
    }

    #[test]
    fn a_short_file_is_sniffed_at_its_end() {
        assert_eq!(decoded(&le("ab"), 1), b"ab");
        assert_eq!(decoded(&le("a"), 1), b"a\0"); // under 4 bytes: not enough to tell
    }

    #[test]
    fn a_pair_split_across_pieces() {
        let mut data = vec![0xff, 0xfe];
        data.extend(le("x\u{1f600}y"));
        for cut in [1, 2, 3, 5] {
            assert_eq!(decoded(&data, cut), "x\u{1f600}y".as_bytes());
        }
    }

    #[test]
    fn half_characters_are_replaced() {
        let mut data = vec![0xff, 0xfe];
        data.extend(le("a"));
        data.extend([0x00, 0xdc, 0x00, 0xd8]); // a lone low, then a high at the end
        assert_eq!(decoded(&data, 1), "a\u{fffd}\u{fffd}".as_bytes());
        data.push(b'x'); // and half a unit after it: the same cut character
        assert_eq!(decoded(&data, 1), "a\u{fffd}\u{fffd}".as_bytes());
    }
}
