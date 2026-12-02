//! Console requests (wire-format section 2.1): what the host writes and the device reads.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::line::{Level, MAX_TAG, text};
use crate::reply::RequestId;

/// Longest request, without its line ending.
pub const MAX_REQUEST: usize = 64;

/// What a request asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// `info`
    Info,
    /// `stats`
    Stats,
    /// `log dump`
    LogDump,
    /// `log tail`
    LogTail,
    /// `log clear`
    LogClear,
    /// `log sync`
    LogSync,
    /// `log level <tag> <L>`
    LogLevel {
        /// The tag, or `*` for the default.
        tag: String,
        /// `None` silences the tag.
        level: Option<Level>,
    },
    /// `reboot`
    Reboot,
    /// `crash panic`
    CrashPanic,
    /// `crash wdt`
    CrashWdt,
}

/// A console request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// Its id, echoed by the reply.
    pub id: RequestId,
    /// What it asks for.
    pub command: Command,
}

/// Why a line is not a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestError {
    /// Blank: the device ignores it, without a reply.
    Empty,
    /// The first word is not an id.
    BadId,
    /// An unknown command, answered to this id.
    BadCommand(RequestId),
    /// Wrong arguments; `Manual` too when the line is damaged and no id can be trusted.
    BadArgs(RequestId),
}

impl Request {
    /// The line to send, or `None` when it would not be a valid request: an id out of 1 to
    /// 9999, a tag that is empty, not printable or with spaces, or a line over the limit.
    #[must_use]
    pub fn to_line(&self) -> Option<String> {
        if matches!(self.id, RequestId::Number(number) if !(1..=9999).contains(&number)) {
            return None;
        }
        let command = match &self.command {
            Command::Info => String::from("info"),
            Command::Stats => String::from("stats"),
            Command::LogDump => String::from("log dump"),
            Command::LogTail => String::from("log tail"),
            Command::LogClear => String::from("log clear"),
            Command::LogSync => String::from("log sync"),
            Command::LogLevel { tag, level } => {
                if tag.is_empty() || !tag.bytes().all(|byte| byte.is_ascii_graphic()) {
                    return None;
                }
                format!("log level {tag} {}", level.map_or('N', Level::letter))
            }
            Command::Reboot => String::from("reboot"),
            Command::CrashPanic => String::from("crash panic"),
            Command::CrashWdt => String::from("crash wdt"),
        };
        let line = format!("{} {command}\n", self.id);
        (line.len() <= MAX_REQUEST + 1).then_some(line)
    }

    /// Parses a request line as the device does, with or without its line ending.
    pub fn parse(line: &[u8]) -> Result<Self, RequestError> {
        let body = line.strip_suffix(b"\n").unwrap_or(line);
        let body = body.strip_suffix(b"\r").unwrap_or(body);
        if body.iter().all(|&byte| byte == b' ') {
            return Err(RequestError::Empty);
        }
        // A damaged or overlong line has no id worth trusting.
        if body.len() > MAX_REQUEST || !body.iter().all(|byte| matches!(byte, 0x20..=0x7E)) {
            return Err(RequestError::BadArgs(RequestId::Manual));
        }
        let words: Vec<&[u8]> = body
            .split(|&byte| byte == b' ')
            .filter(|word| !word.is_empty())
            .collect();
        let (first, words) = words.split_first().ok_or(RequestError::Empty)?;
        let id = RequestId::parse(first).ok_or(RequestError::BadId)?;
        let command = parse_command(id, words)?;
        Ok(Self { id, command })
    }
}

fn parse_command(id: RequestId, words: &[&[u8]]) -> Result<Command, RequestError> {
    match words {
        [b"info"] => Ok(Command::Info),
        [b"stats"] => Ok(Command::Stats),
        [b"reboot"] => Ok(Command::Reboot),
        [b"crash", b"panic"] => Ok(Command::CrashPanic),
        [b"crash", b"wdt"] => Ok(Command::CrashWdt),
        [b"log", b"dump"] => Ok(Command::LogDump),
        [b"log", b"tail"] => Ok(Command::LogTail),
        [b"log", b"clear"] => Ok(Command::LogClear),
        [b"log", b"sync"] => Ok(Command::LogSync),
        [b"log", b"level", tag, level] => match parse_threshold(level) {
            Some(level) => Ok(Command::LogLevel {
                tag: text(tag.get(..MAX_TAG).unwrap_or(tag)),
                level,
            }),
            None => Err(RequestError::BadArgs(id)),
        },
        // Known commands with the wrong arguments; `log` takes its second word as its name.
        [b"info" | b"stats" | b"reboot" | b"crash", ..]
        | [b"log"]
        | [
            b"log",
            b"dump" | b"tail" | b"clear" | b"sync" | b"level",
            ..,
        ] => Err(RequestError::BadArgs(id)),
        _ => Err(RequestError::BadCommand(id)),
    }
}

/// `N` silences: it is a threshold, never the level of a line.
fn parse_threshold(word: &[u8]) -> Option<Option<Level>> {
    match word {
        b"N" => Some(None),
        [letter] => Level::from_letter(*letter).map(Some),
        _ => None,
    }
}
