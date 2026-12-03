//! Session files (wire-format section 4): every line the device sent, with the PC time.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use crate::line::digits;

/// The first record of a session file, exactly.
pub const HEADER: &[u8] = b"# esp-logcat session v1\n";

const UNKNOWN_TIME: &str = "-";
const TIME_LENGTH: usize = 23;
/// `2026-11-08T10:15:02.120`, with `D` for a digit.
const TIME_TEMPLATE: &[u8; TIME_LENGTH] = b"DDDD-DD-DDTDD:DD:DD.DDD";

/// The PC's local time, to the millisecond. Always a real date.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Timestamp {
    year: u16,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    second: u8,
    millisecond: u16,
}

impl Timestamp {
    /// `0001-01-01T00:00:00.000`, the first time there is.
    pub const MIN: Self = Self {
        year: 1,
        month: 1,
        day: 1,
        hour: 0,
        minute: 0,
        second: 0,
        millisecond: 0,
    };

    /// A time from its parts. `None` for a date or a time that does not exist.
    #[must_use]
    pub fn new(date: (u16, u8, u8), time: (u8, u8, u8), millisecond: u16) -> Option<Self> {
        let ((year, month, day), (hour, minute, second)) = (date, time);
        let moment = Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
            millisecond,
        };
        (millisecond < 1000 && moment.exists()).then_some(moment)
    }

    /// `HH:MM:SS.mmm`, the PC time column of `--time`.
    #[must_use]
    pub fn time_of_day(&self) -> String {
        format!(
            "{:02}:{:02}:{:02}.{:03}",
            self.hour, self.minute, self.second, self.millisecond
        )
    }

    /// Parses `AAAA-MM-DDTHH:MM:SS.mmm`. `None` for another shape, or a date that does not exist.
    #[must_use]
    pub fn parse(data: &[u8]) -> Option<Self> {
        if !has_time_shape(data) || data.len() != TIME_LENGTH {
            return None;
        }
        let number = |from, to| digits(data.get(from..to)?);
        let small = |from, to| u8::try_from(number(from, to)?).ok();
        let time = Self {
            year: number(0, 4)?.try_into().ok()?,
            month: small(5, 7)?,
            day: small(8, 10)?,
            hour: small(11, 13)?,
            minute: small(14, 16)?,
            second: small(17, 19)?,
            millisecond: number(20, 23)?.try_into().ok()?,
        };
        time.exists().then_some(time)
    }

    fn exists(self) -> bool {
        let leap = self.year.is_multiple_of(4)
            && (!self.year.is_multiple_of(100) || self.year.is_multiple_of(400));
        let days = match self.month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 => 28 + u8::from(leap),
            _ => 0,
        };
        self.year >= 1
            && (1..=days).contains(&self.day)
            && self.hour < 24
            && self.minute < 60
            && self.second < 60
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            out,
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}",
            self.year, self.month, self.day, self.hour, self.minute, self.second, self.millisecond
        )
    }
}

/// The transport notices a session keeps. The others are computed again from the lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeKind {
    /// The port was opened.
    Connected,
    /// The port was lost.
    Disconnected,
    /// The port is absent or busy.
    Waiting,
    /// A line was cut.
    Overflow,
}

impl NoticeKind {
    /// The name in the file.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Connected => "connected",
            Self::Disconnected => "disconnected",
            Self::Waiting => "waiting",
            Self::Overflow => "overflow",
        }
    }

    /// The kind of a name, if a session keeps it.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        [
            Self::Connected,
            Self::Disconnected,
            Self::Waiting,
            Self::Overflow,
        ]
        .into_iter()
        .find(|kind| kind.name() == name)
    }
}

/// One record of a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Record {
    /// A device line: the exact bytes the splitter gave.
    Line {
        /// When it was received; `None` when unknown.
        time: Option<Timestamp>,
        /// The bytes.
        raw: Vec<u8>,
    },
    /// What the transport reported.
    Notice {
        /// When; `None` only for a date that does not exist.
        time: Option<Timestamp>,
        /// What.
        kind: NoticeKind,
        /// In words.
        text: String,
    },
}

/// Whether the first bytes of a file make it a session. Otherwise it is a plain log, and even
/// its `#` lines come from the device.
#[must_use]
pub fn is_session(first_bytes: &[u8]) -> bool {
    first_bytes.starts_with(HEADER)
}

/// The record of a device line.
#[must_use]
pub fn write_line(time: Option<Timestamp>, raw: &[u8]) -> Vec<u8> {
    if let Some(time) = time
        && raw.ends_with(b"\n")
        && !raw.contains(&b'\r')
    {
        let mut record = format!("{time} ").into_bytes();
        record.extend_from_slice(raw);
        return record;
    }
    // Bytes that a plain record cannot carry unchanged.
    let mut record = match time {
        Some(time) => format!("# {time} raw "),
        None => format!("# {UNKNOWN_TIME} raw "),
    };
    for byte in raw {
        record.push_str(&format!("{byte:02x}"));
    }
    record.push('\n');
    record.into_bytes()
}

/// The record of a transport notice.
#[must_use]
pub fn write_notice(time: Timestamp, kind: NoticeKind, text: &str) -> Vec<u8> {
    let text = text.replace(['\r', '\n'], " ");
    format!("# {time} notice {} {text}\n", kind.name()).into_bytes()
}

/// Reads a record of a session, after its header. `None`: unknown or damaged, ignored.
#[must_use]
pub fn read_record(record: &[u8]) -> Option<Record> {
    if record.starts_with(b"#") {
        return read_metadata(record);
    }
    let unknown = || Record::Line {
        time: None,
        raw: record.to_vec(),
    };
    let Some((stamp, rest)) = record.split_at_checked(TIME_LENGTH) else {
        return Some(unknown());
    };
    let Some(raw) = rest.strip_prefix(b" ").filter(|_| has_time_shape(stamp)) else {
        return Some(unknown());
    };
    // The right shape with a date that does not exist: it goes, and the time is unknown.
    Some(Record::Line {
        time: Timestamp::parse(stamp),
        raw: raw.to_vec(),
    })
}

fn read_metadata(record: &[u8]) -> Option<Record> {
    // Without its newline, it was cut while being written.
    if !record.ends_with(b"\n") {
        return None;
    }
    let text = String::from_utf8_lossy(record);
    let text = text.trim_end_matches(['\r', '\n']);
    let mut parts = text.splitn(4, ' ');
    if parts.next() != Some("#") {
        return None;
    }
    let stamp = parts.next()?.as_bytes();
    let kind = parts.next()?;
    let has_time = stamp.len() == TIME_LENGTH && has_time_shape(stamp);
    if !has_time && (kind != "raw" || stamp != UNKNOWN_TIME.as_bytes()) {
        return None; // only a raw record may have no time
    }
    let time = Timestamp::parse(stamp);
    let rest = parts.next()?;
    match kind {
        "notice" => {
            let (name, text) = rest.split_once(' ').unwrap_or((rest, ""));
            Some(Record::Notice {
                time,
                kind: NoticeKind::from_name(name)?,
                text: String::from(text),
            })
        }
        "raw" => Some(Record::Line {
            time,
            raw: from_hex(rest.as_bytes())?,
        }),
        _ => None,
    }
}

/// Lowercase, without separators.
fn from_hex(data: &[u8]) -> Option<Vec<u8>> {
    let (pairs, []) = data.as_chunks::<2>() else {
        return None;
    };
    pairs
        .iter()
        .map(|[high, low]| Some((hex_digit(*high)? << 4) | hex_digit(*low)?))
        .collect()
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

fn has_time_shape(data: &[u8]) -> bool {
    data.len() >= TIME_LENGTH
        && data
            .iter()
            .zip(TIME_TEMPLATE)
            .all(|(byte, expected)| match expected {
                b'D' => byte.is_ascii_digit(),
                literal => byte == literal,
            })
}
