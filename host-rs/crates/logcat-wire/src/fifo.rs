//! The FIFO of the native USB port (`docs/context/hardware.md`, item 7).
//!
//! While nobody reads, the USB-Serial-JTAG keeps the first 64 bytes written: short lines, and the
//! head of a line whose tail the device then dropped. They leave with the next write, glued to
//! it, and the result can pass for a valid line with a bogus message and a false gap.

use crate::line::{Level, is_header};

/// What the FIFO can keep.
pub const FIFO_BYTES: usize = 64;

const ROM_BANNER: &[u8] = b"ESP-ROM:";

/// Follows how much arrived since the port was opened.
#[derive(Debug, Default)]
pub struct Fifo {
    /// `None` before any connection: a file has no FIFO.
    since_connect: Option<usize>,
}

impl Fifo {
    /// The port was opened.
    pub fn connected(&mut self) {
        self.since_connect = Some(0);
    }

    /// The pieces of a line, and whether each may have been sitting in the FIFO. A line that
    /// starts in the first bytes of a connection is cut where another one visibly starts; the
    /// rest is live.
    pub fn pieces<'a>(
        &mut self,
        line: &'a [u8],
    ) -> impl Iterator<Item = (&'a [u8], bool)> + use<'a> {
        let in_fifo = self.since_connect.is_some_and(|seen| seen < FIFO_BYTES);
        if let Some(seen) = &mut self.since_connect {
            *seen = seen.saturating_add(line.len());
        }
        let (head, tail) = match in_fifo.then(|| split_glued(line)).flatten() {
            Some((head, tail)) => (head, Some(tail)),
            None => (line, None),
        };
        core::iter::once((head, in_fifo)).chain(tail.map(|tail| (tail, false)))
    }
}

fn split_glued(line: &[u8]) -> Option<(&[u8], &[u8])> {
    (1..line.len())
        .filter_map(|at| line.split_at_checked(at))
        .find(|(_, rest)| starts_line(rest))
}

/// A whole header of ours, or the ROM banner of a boot.
fn starts_line(data: &[u8]) -> bool {
    data.starts_with(ROM_BANNER)
        || (is_header(data)
            && data
                .get(23)
                .is_some_and(|&letter| Level::from_letter(letter).is_some()))
}
