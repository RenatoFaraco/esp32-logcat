//! One line of device output: the strict log format, and telling it from everything else.

use alloc::string::String;
use alloc::vec::Vec;

use crate::reply::Reply;

/// Longest line, newline included.
pub const MAX_LINE: usize = 170;
/// Longest tag.
pub const MAX_TAG: usize = 15;
/// Longest message.
pub const MAX_MESSAGE: usize = 127;

/// `BBBB:SSSSSS UUUUUUUUUU L `
const HEADER: usize = 25;
/// The header, a 1-byte tag, `": "` and the newline.
const MIN_LINE: usize = HEADER + 4;
const TRUNCATION_MARK: &str = "...";
/// The header as a template: `D` a digit, `L` any byte, the others literal.
const TEMPLATE: &[u8; HEADER] = b"DDDD:DDDDDD DDDDDDDDDD L ";
/// The fixed separators of the header.
const SEPARATORS: [(usize, u8); 4] = [(4, b':'), (11, b' '), (22, b' '), (24, b' ')];
/// The store closes a torn tail with DEL and a newline.
const TORN_MARK: u8 = 0x7F;
/// Noise before a header that still counts as a damaged line of ours.
const MAX_JUNK: usize = 8;

/// The level of a line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// `E`
    Error,
    /// `W`
    Warn,
    /// `I`
    Info,
    /// `D`
    Debug,
    /// `V`
    Verbose,
}

impl Level {
    /// The level of a letter, if it is one.
    #[must_use]
    pub fn from_letter(letter: u8) -> Option<Self> {
        Some(match letter {
            b'E' => Self::Error,
            b'W' => Self::Warn,
            b'I' => Self::Info,
            b'D' => Self::Debug,
            b'V' => Self::Verbose,
            _ => return None,
        })
    }

    /// The letter on the wire.
    #[must_use]
    pub fn letter(self) -> char {
        match self {
            Self::Error => 'E',
            Self::Warn => 'W',
            Self::Info => 'I',
            Self::Debug => 'D',
            Self::Verbose => 'V',
        }
    }
}

/// Why a line in our format is rejected. The same names as the firmware's parser.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum InvalidReason {
    /// No final newline, or closed by the store with DEL.
    Torn,
    /// A byte outside printable ASCII.
    Garbage,
    /// The header or the tag is not in the format.
    BadHeader,
    /// Not one of the level letters.
    BadLevel,
    /// Longer than a line can be.
    Overlong,
}

impl InvalidReason {
    /// The shared name (`conformance/line_cases.tsv`).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Torn => "torn",
            Self::Garbage => "garbage",
            Self::BadHeader => "bad_header",
            Self::BadLevel => "bad_level",
            Self::Overlong => "overlong",
        }
    }
}

/// A valid log line (wire-format section 1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogLine {
    /// Boot counter, 0 when the board could not read it.
    pub boot: u16,
    /// Sequence number within the boot, modulo 1e6.
    pub seq: u32,
    /// Milliseconds since boot.
    pub uptime_ms: u32,
    /// Level.
    pub level: Level,
    /// Tag, as printed.
    pub tag: String,
    /// Message, as printed.
    pub msg: String,
    /// The device cut the message.
    pub truncated: bool,
}

/// A line in ESP-IDF's own format, `I (253) TAG: message`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdfLine {
    /// Level.
    pub level: Level,
    /// ESP-IDF's timestamp.
    pub timestamp_ms: u64,
    /// Tag.
    pub tag: String,
    /// Message.
    pub msg: String,
}

/// What a line of device output is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Line {
    /// A log line.
    Log(LogLine),
    /// Ours, but damaged: never to be trusted.
    Invalid {
        /// Why.
        reason: InvalidReason,
        /// The bytes as received.
        raw: Vec<u8>,
    },
    /// ESP-IDF's own format.
    Idf(IdfLine),
    /// A console reply line.
    Reply(Reply),
    /// Anything else, as text without its newline and colors.
    Raw(String),
}

/// Parses a line that must be ours: the content of a dump, a file read from flash.
///
/// The same checks as the firmware's parser, in the same order: the order decides the reason.
pub fn parse_log(data: &[u8]) -> Result<LogLine, InvalidReason> {
    parse_log_with(data, false)
}

/// `lenient` accepts `TAG:` right before the newline, as an empty message: files edited by hand.
fn parse_log_with(data: &[u8], lenient: bool) -> Result<LogLine, InvalidReason> {
    if data.len() <= MAX_LINE + 1 && data.ends_with(&[TORN_MARK, b'\n']) {
        return Err(InvalidReason::Torn);
    }
    if data.len() > MAX_LINE {
        return Err(InvalidReason::Overlong);
    }
    let body = data.strip_suffix(b"\n").ok_or(InvalidReason::Torn)?;
    if !body.iter().all(|byte| matches!(byte, 0x20..=0x7E)) {
        return Err(InvalidReason::Garbage);
    }
    let lenient_empty = lenient && body.ends_with(b":");
    if data.len() < MIN_LINE - usize::from(lenient_empty) {
        return Err(InvalidReason::BadHeader);
    }
    let (header, rest) = body
        .split_at_checked(HEADER)
        .ok_or(InvalidReason::BadHeader)?;
    let header = parse_header(header).ok_or(InvalidReason::BadHeader)?;
    let level = Level::from_letter(header.level).ok_or(InvalidReason::BadLevel)?;

    let colon = rest
        .iter()
        .position(|&byte| byte == b':')
        .ok_or(InvalidReason::BadHeader)?;
    let (tag, after) = rest
        .split_at_checked(colon)
        .ok_or(InvalidReason::BadHeader)?;
    if tag.is_empty() || tag.len() > MAX_TAG || tag.contains(&b' ') {
        return Err(InvalidReason::BadHeader);
    }
    let message = match after.strip_prefix(b": ") {
        Some(message) => message,
        None if lenient && after == b":" => &[],
        None => return Err(InvalidReason::BadHeader),
    };
    if message.len() > MAX_MESSAGE {
        return Err(InvalidReason::Overlong);
    }
    let msg = text(message);
    let truncated = msg.len() == MAX_MESSAGE && msg.ends_with(TRUNCATION_MARK);
    Ok(LogLine {
        boot: header.boot,
        seq: header.seq,
        uptime_ms: header.uptime_ms,
        level,
        tag: text(tag),
        msg,
        truncated,
    })
}

/// Classifies one line of a live stream: the bytes with their final newline, which only an
/// unterminated tail lacks. Unknown input is raw text, never an error.
#[must_use]
pub fn classify(data: &[u8]) -> Line {
    classify_with(data, false)
}

/// [`classify`], and `lenient` takes `TAG:` right before the newline as an empty message
/// (`replay --lenient`, for files edited by hand).
#[must_use]
pub fn classify_with(data: &[u8], lenient: bool) -> Line {
    let (body, complete) = match data.strip_suffix(b"\n") {
        Some(body) => (body, true),
        None => (data, false),
    };
    // Protocol lines first, complete and exact: an error text with spaces in the right places
    // would pass for a damaged log line, and a torn "#BEGIN 4 f 4096" must not become a block.
    if complete
        && data.len() <= MAX_LINE
        && let Some(reply) = Reply::parse(body)
    {
        return Line::Reply(reply);
    }
    if looks_like_log(data) {
        return match parse_log_with(data, lenient) {
            Ok(line) => Line::Log(line),
            Err(reason) => Line::Invalid {
                reason,
                raw: data.to_vec(),
            },
        };
    }
    let plain = without_ansi(body);
    if complete && let Some(line) = parse_idf(&plain) {
        return Line::Idf(line);
    }
    Line::Raw(text(&plain))
}

struct Header {
    boot: u16,
    seq: u32,
    uptime_ms: u32,
    level: u8,
}

fn parse_header(header: &[u8]) -> Option<Header> {
    if !separators(header).all(|found| found) {
        return None;
    }
    Some(Header {
        boot: digits(header.get(0..4)?)?.try_into().ok()?,
        seq: digits(header.get(5..11)?)?.try_into().ok()?,
        uptime_ms: digits(header.get(12..22)?)?.try_into().ok()?,
        level: *header.get(23)?,
    })
}

fn separators(data: &[u8]) -> impl Iterator<Item = bool> + '_ {
    SEPARATORS
        .iter()
        .map(|&(index, value)| data.get(index) == Some(&value))
}

/// A run of ASCII digits as a number: no signs, no spaces, at most 10.
pub(crate) fn digits(data: &[u8]) -> Option<u64> {
    if data.is_empty() || data.len() > 10 {
        return None;
    }
    data.iter().try_fold(0u64, |value, byte| {
        byte.is_ascii_digit()
            .then(|| value * 10 + u64::from(byte - b'0'))
    })
}

/// Our format, whole or damaged. Each case is strict enough to leave ordinary text alone:
/// a header with one broken separator, a torn prefix of a header, a header after a little noise.
fn looks_like_log(data: &[u8]) -> bool {
    if data.len() >= HEADER && separators(data).filter(|&found| found).count() >= 3 {
        return true;
    }
    let torn = !data.ends_with(b"\n") || data.ends_with(&[TORN_MARK, b'\n']);
    let head = data.strip_suffix(b"\n").unwrap_or(data);
    let head = head.strip_suffix(&[TORN_MARK]).unwrap_or(head);
    if torn && !head.is_empty() && head.len() < HEADER && matches_template(head) {
        return true;
    }
    (1..=MAX_JUNK).any(|junk| data.get(junk..junk + HEADER).is_some_and(matches_template))
}

/// Whether the data starts with a whole header; the level letter may be any byte.
pub(crate) fn is_header(data: &[u8]) -> bool {
    data.get(..HEADER).is_some_and(matches_template)
}

fn matches_template(data: &[u8]) -> bool {
    data.iter()
        .zip(TEMPLATE)
        .all(|(byte, expected)| match expected {
            b'D' => byte.is_ascii_digit(),
            b'L' => true,
            literal => byte == literal,
        })
}

fn parse_idf(plain: &[u8]) -> Option<IdfLine> {
    let (&letter, rest) = plain.split_first()?;
    let level = Level::from_letter(letter)?;
    let rest = rest.strip_prefix(b" (")?;
    let close = rest.iter().position(|&byte| byte == b')')?;
    let (stamp, rest) = rest.split_at_checked(close)?;
    let timestamp_ms = digits(stamp)?;
    let rest = rest.strip_prefix(b") ")?;
    let colon = rest.iter().position(|&byte| byte == b':')?;
    let (tag, rest) = rest.split_at_checked(colon)?;
    if tag.is_empty() || tag.contains(&b'\n') {
        return None;
    }
    Some(IdfLine {
        level,
        timestamp_ms,
        tag: text(tag),
        msg: text(rest.strip_prefix(b": ")?),
    })
}

/// Drops the color sequences ESP-IDF prints: ESC `[`, digits and `;`, a letter.
fn without_ansi(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut rest = data;
    while let Some((&byte, tail)) = rest.split_first() {
        if let Some(after) = ansi_sequence(rest) {
            rest = after;
        } else {
            out.push(byte);
            rest = tail;
        }
    }
    out
}

/// What follows an ANSI sequence at the start of `data`.
fn ansi_sequence(data: &[u8]) -> Option<&[u8]> {
    let parameters = data.strip_prefix(b"\x1b[")?;
    let end = parameters
        .iter()
        .position(|byte| !byte.is_ascii_digit() && *byte != b';')?;
    let (_, rest) = parameters.split_at_checked(end)?;
    let (last, after) = rest.split_first()?;
    last.is_ascii_alphabetic().then_some(after)
}

pub(crate) fn text(data: &[u8]) -> String {
    String::from_utf8_lossy(data).into_owned()
}
