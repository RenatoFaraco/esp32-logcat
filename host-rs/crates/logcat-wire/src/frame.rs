//! Device bytes into lines and dump blocks (wire-format section 3).
//!
//! A block carries file content as it is: DEL marks, erased flash, NULs, runs without a newline.
//! It is read by byte count and never searched for markers, so nothing in it can end it early.

use alloc::string::String;
use alloc::vec::Vec;
use core::mem;

use crate::crc::crc32;
use crate::line::{Line, classify};
use crate::reply::{Reply, RequestId};
use crate::splitter::LineSplitter;

/// A `#BEGIN` announcing more is not a block: the board's flash is 4 MiB, and a corrupted size
/// must not make us swallow the stream for good.
pub const MAX_BLOCK: u64 = 16 * 1024 * 1024;

/// How much of the line after the content is kept while waiting for the `#END`.
const END_LINE_LIMIT: usize = 64;

/// Whether a block arrived whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockState {
    /// Whole, and its CRC matches.
    Good,
    /// Whole, but this is not its CRC.
    WrongCrc,
    /// No `#END` after the content.
    NoEnd,
    /// The connection dropped inside it.
    Lost,
}

/// The content of one dump block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    /// The request it answers.
    pub id: RequestId,
    /// Its label.
    pub name: String,
    /// Bytes announced.
    pub size: u64,
    /// Bytes received.
    pub content: Vec<u8>,
    /// The CRC-32 of its `#END`, when there was one.
    pub crc32: Option<u32>,
    /// Whether it can be used.
    pub state: BlockState,
}

/// What comes out of the framer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    /// A line, as the splitter gives it.
    Line(Vec<u8>),
    /// A dump block.
    Block(Block),
}

#[derive(Debug)]
struct Open {
    id: RequestId,
    name: String,
    size: u64,
    received: u64,
    content: Vec<u8>,
    /// After the content: the line that should be the `#END`.
    end_line: Vec<u8>,
    /// Given up on: its bytes are dropped, and it makes no block.
    skipping: bool,
}

/// Splits device bytes into lines, and reads the blocks of pending requests by count.
#[derive(Debug, Default)]
pub struct Framer {
    splitter: LineSplitter,
    open: Option<Open>,
    blocks_begun: u64,
}

impl Framer {
    /// Lines cut so far.
    #[must_use]
    pub fn overflows(&self) -> u64 {
        self.splitter.overflows()
    }

    /// How many blocks have begun: tells two blocks of the same reply apart.
    #[must_use]
    pub fn blocks_begun(&self) -> u64 {
        self.blocks_begun
    }

    /// The request and the announced size of the block being read, if any.
    #[must_use]
    pub fn block(&self) -> Option<(RequestId, u64)> {
        self.open.as_ref().map(|open| (open.id, open.size))
    }

    /// Gives up on the block being read: the rest of it and its `#END` are dropped without
    /// becoming lines, so old flash lines never reach the statistics.
    pub fn cancel_block(&mut self) {
        if let Some(open) = &mut self.open {
            open.skipping = true;
            open.content = Vec::new();
        }
    }

    /// Takes more bytes. `expects` says whether a request is waiting for a reply: only then
    /// does its `#BEGIN` start a block.
    pub fn feed(&mut self, chunk: &[u8], expects: impl Fn(RequestId) -> bool) -> Vec<Item> {
        let mut out = Vec::new();
        let mut rest = chunk;
        while !rest.is_empty() {
            rest = match self.open.take() {
                None => self.feed_line(rest, &expects, &mut out),
                Some(open) if open.received < open.size => self.feed_content(open, rest),
                Some(open) => self.feed_end_line(open, rest, &expects, &mut out),
            };
        }
        out
    }

    /// The connection dropped: a block in progress is reported, then the torn tail.
    pub fn flush(&mut self) -> Vec<Item> {
        let mut out = Vec::new();
        if let Some(mut open) = self.open.take() {
            let end_line = mem::take(&mut open.end_line);
            if !open.skipping {
                out.push(Item::Block(open.close(None, BlockState::Lost)));
            }
            out.extend(self.splitter.feed(&end_line).into_iter().map(Item::Line));
        }
        out.extend(self.splitter.flush().map(Item::Line));
        out
    }

    /// Up to the next newline only: if the line opens a block, what follows is content.
    fn feed_line<'a>(
        &mut self,
        data: &'a [u8],
        expects: &impl Fn(RequestId) -> bool,
        out: &mut Vec<Item>,
    ) -> &'a [u8] {
        let (line, rest) = through_newline(data);
        for line in self.splitter.feed(line) {
            match open_block(&line, expects) {
                Some(open) => {
                    self.open = Some(open);
                    self.blocks_begun += 1;
                }
                None => out.push(Item::Line(line)),
            }
        }
        rest
    }

    fn feed_content<'a>(&mut self, mut open: Open, data: &'a [u8]) -> &'a [u8] {
        let missing = usize::try_from(open.size - open.received).unwrap_or(usize::MAX);
        let (content, rest) = data.split_at_checked(missing).unwrap_or((data, &[]));
        if !open.skipping {
            open.content.extend_from_slice(content);
        }
        open.received += content.len() as u64;
        self.open = Some(open);
        rest
    }

    fn feed_end_line<'a>(
        &mut self,
        mut open: Open,
        data: &'a [u8],
        expects: &impl Fn(RequestId) -> bool,
        out: &mut Vec<Item>,
    ) -> &'a [u8] {
        let (piece, rest) = through_newline(data);
        open.end_line.extend_from_slice(piece);
        if !piece.ends_with(b"\n") && open.end_line.len() <= END_LINE_LIMIT {
            self.open = Some(open); // the line is not complete yet
            return rest;
        }
        let line = mem::take(&mut open.end_line);
        let end = end_marker(&line, open.id);
        if open.skipping {
            // An abandoned block takes its #END with it; anything else is data.
            if end.is_none() {
                self.feed_line(&line, expects, out);
            }
            return rest;
        }
        match end {
            Some(crc) => {
                let state = if crc == crc32(0, &open.content) {
                    BlockState::Good
                } else {
                    BlockState::WrongCrc
                };
                out.push(Item::Block(open.close(Some(crc), state)));
            }
            None => {
                // Not the #END: the block is lost, and the line is ordinary data again. It may
                // even open the next block.
                out.push(Item::Block(open.close(None, BlockState::NoEnd)));
                self.feed_line(&line, expects, out);
            }
        }
        rest
    }
}

impl Open {
    fn close(self, crc32: Option<u32>, state: BlockState) -> Block {
        Block {
            id: self.id,
            name: self.name,
            size: self.size,
            content: self.content,
            crc32,
            state,
        }
    }
}

fn through_newline(data: &[u8]) -> (&[u8], &[u8]) {
    data.iter()
        .position(|&byte| byte == b'\n')
        .and_then(|newline| data.split_at_checked(newline + 1))
        .unwrap_or((data, &[]))
}

fn open_block(line: &[u8], expects: &impl Fn(RequestId) -> bool) -> Option<Open> {
    match classify(line) {
        Line::Reply(Reply::DumpBegin { id, name, size }) if size <= MAX_BLOCK && expects(id) => {
            Some(Open {
                id,
                name,
                size,
                received: 0,
                content: Vec::new(),
                end_line: Vec::new(),
                skipping: false,
            })
        }
        _ => None,
    }
}

/// The CRC of the `#END` of this request, if the line is one.
fn end_marker(line: &[u8], expected: RequestId) -> Option<u32> {
    let body = line.strip_suffix(b"\n")?;
    let body = body.strip_suffix(b"\r").unwrap_or(body);
    match Reply::parse(body) {
        Some(Reply::DumpEnd { id, crc32 }) if id == expected => Some(crc32),
        _ => None,
    }
}
