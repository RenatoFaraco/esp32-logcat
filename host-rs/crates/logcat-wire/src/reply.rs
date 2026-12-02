//! Console reply lines and dump markers (wire-format sections 2.2 and 3).

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use crate::line::{digits, text};

const MAX_KEY: usize = 32;
const MAX_CODE: usize = 32;
const MAX_NAME: usize = 64;

/// The id of a request, echoed in every line of its reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RequestId {
    /// `-`: typed by a person.
    Manual,
    /// 1 to 9999.
    Number(u16),
}

impl RequestId {
    /// The id of a word, if it is one: `-`, or 1 to 9999 without a leading zero.
    #[must_use]
    pub fn parse(word: &[u8]) -> Option<Self> {
        if word == b"-" {
            return Some(Self::Manual);
        }
        if word.len() > 4 || word.starts_with(b"0") {
            return None;
        }
        Some(Self::Number(digits(word)?.try_into().ok()?))
    }
}

impl fmt::Display for RequestId {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Manual => out.write_str("-"),
            Self::Number(number) => write!(out, "{number}"),
        }
    }
}

/// One line of a console reply. Exact or nothing: a malformed one is raw text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    /// `#> <id> <key=value ...>`, in wire order, each key once.
    Data {
        /// The request.
        id: RequestId,
        /// Keys and values.
        fields: Vec<(String, String)>,
    },
    /// `#. <id> ok` or `#! <id> <code> [text]`: the end of the reply.
    End {
        /// The request.
        id: RequestId,
        /// `ok`, or the error code.
        code: String,
        /// For people only.
        text: String,
    },
    /// `#BEGIN <id> <name> <bytes>`
    DumpBegin {
        /// The request.
        id: RequestId,
        /// A label, not a path.
        name: String,
        /// Bytes of content that follow.
        size: u64,
    },
    /// `#END <id> <crc32>`
    DumpEnd {
        /// The request.
        id: RequestId,
        /// CRC-32 of the content.
        crc32: u32,
    },
}

impl Reply {
    /// Parses a line without its newline.
    #[must_use]
    pub fn parse(body: &[u8]) -> Option<Self> {
        let (mark, rest) = split_space(body)?;
        let (id, rest) = split_space(rest)?;
        let id = RequestId::parse(id)?;
        match mark {
            b"#>" => Some(Self::Data {
                id,
                fields: parse_fields(rest)?,
            }),
            b"#." => (rest == b"ok").then(|| Self::End {
                id,
                code: text(rest),
                text: String::new(),
            }),
            b"#!" => parse_error(id, rest),
            b"#BEGIN" => parse_begin(id, rest),
            b"#END" => parse_end(id, rest),
            _ => None,
        }
    }
}

fn split_space(data: &[u8]) -> Option<(&[u8], &[u8])> {
    let space = data.iter().position(|&byte| byte == b' ')?;
    let (head, tail) = data.split_at_checked(space)?;
    Some((head, tail.strip_prefix(b" ")?))
}

fn parse_fields(data: &[u8]) -> Option<Vec<(String, String)>> {
    let mut fields: Vec<(String, String)> = Vec::new();
    for item in data.split(|&byte| byte == b' ') {
        let equals = item.iter().position(|&byte| byte == b'=')?;
        let (key, value) = item.split_at_checked(equals)?;
        let value = value.strip_prefix(b"=")?;
        let (first, others) = key.split_first()?;
        let valid = first.is_ascii_lowercase()
            && key.len() <= MAX_KEY
            && others
                .iter()
                .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.'))
            && !value.is_empty()
            && value.iter().all(u8::is_ascii_graphic);
        let key = text(key);
        // A repeated key: which value would be the right one?
        if !valid || fields.iter().any(|(known, _)| *known == key) {
            return None;
        }
        fields.push((key, text(value)));
    }
    Some(fields)
}

fn parse_error(id: RequestId, rest: &[u8]) -> Option<Reply> {
    let (code, message) = match split_space(rest) {
        Some((code, message)) => {
            let starts_well = message.first().is_some_and(u8::is_ascii_graphic);
            if !starts_well || !message.iter().all(|byte| matches!(byte, 0x20..=0x7E)) {
                return None;
            }
            (code, message)
        }
        None => (rest, &b""[..]),
    };
    let valid = !code.is_empty()
        && code.len() <= MAX_CODE
        && code != b"ok"
        && code.iter().all(|byte| matches!(byte, b'a'..=b'z' | b'_'));
    valid.then(|| Reply::End {
        id,
        code: text(code),
        text: text(message),
    })
}

fn parse_begin(id: RequestId, rest: &[u8]) -> Option<Reply> {
    let (name, size) = split_space(rest)?;
    let (first, others) = name.split_first()?;
    let valid = name.len() <= MAX_NAME
        && (first.is_ascii_alphanumeric() || *first == b'_')
        && others
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if !valid || (size.len() > 1 && size.starts_with(b"0")) {
        return None;
    }
    Some(Reply::DumpBegin {
        id,
        name: text(name),
        size: digits(size)?,
    })
}

fn parse_end(id: RequestId, rest: &[u8]) -> Option<Reply> {
    if rest.len() != 8 {
        return None;
    }
    let crc32 = rest.iter().try_fold(0u32, |value, &byte| {
        Some((value << 4) | char::from(byte).to_digit(16)?)
    })?;
    Some(Reply::DumpEnd { id, crc32 })
}
