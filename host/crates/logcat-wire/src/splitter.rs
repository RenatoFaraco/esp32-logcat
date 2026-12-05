//! A byte stream into lines.

use alloc::vec::Vec;
use core::mem;

/// Longest run without a newline that is kept: longer ones are cut.
pub const MAX_PENDING: usize = 1024;

/// Turns a byte stream into lines that end in a newline.
///
/// CRLF becomes a newline; a lone CR is kept, and the strict parser counts it as garbage like
/// the firmware does. A run over the limit is cut: its head is returned without a newline and
/// the rest is discarded up to the next one. The result never depends on how the bytes came.
#[derive(Debug)]
pub struct LineSplitter {
    max: usize,
    pending: Vec<u8>,
    discarding: bool,
    overflows: u64,
}

impl Default for LineSplitter {
    fn default() -> Self {
        Self::new(MAX_PENDING)
    }
}

impl LineSplitter {
    /// A splitter that cuts runs over `max` bytes.
    #[must_use]
    pub fn new(max: usize) -> Self {
        Self {
            max,
            pending: Vec::new(),
            discarding: false,
            overflows: 0,
        }
    }

    /// Lines cut so far.
    #[must_use]
    pub fn overflows(&self) -> u64 {
        self.overflows
    }

    /// Takes more bytes and returns the lines they complete.
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<Vec<u8>> {
        let mut lines = Vec::new();
        for piece in chunk.split_inclusive(|&byte| byte == b'\n') {
            if piece.ends_with(b"\n") {
                if !mem::take(&mut self.discarding) {
                    self.pending.extend_from_slice(piece);
                    let line = self.take_line();
                    lines.push(line);
                }
            } else if !self.discarding {
                self.pending.extend_from_slice(piece);
                // A final CR may be half of a CRLF still to come: it does not count yet.
                let counted = self.pending.len() - usize::from(self.pending.ends_with(b"\r"));
                if counted > self.max {
                    let mut head = mem::take(&mut self.pending);
                    head.truncate(self.max);
                    lines.push(head);
                    self.discarding = true;
                    self.overflows += 1;
                }
            }
        }
        lines
    }

    /// The unterminated tail, and starts over: the connection dropped, or the file ended.
    pub fn flush(&mut self) -> Option<Vec<u8>> {
        self.discarding = false;
        let tail = mem::take(&mut self.pending);
        (!tail.is_empty()).then_some(tail)
    }

    fn take_line(&mut self) -> Vec<u8> {
        let mut line = mem::take(&mut self.pending);
        if line.ends_with(b"\r\n") {
            line.truncate(line.len() - 2);
            line.push(b'\n');
        }
        if line.len().saturating_sub(1) > self.max {
            line.truncate(self.max);
            self.overflows += 1;
        }
        line
    }
}
