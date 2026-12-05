//! Console requests and replies (ADR-012, wire-format sections 2-3): ids, pending requests,
//! replies, and how the shell prints them. No I/O and no clock of its own: the caller passes
//! `now`, the time since any start it likes.
//!
//! Rules from ADR-012 sections 1 and 6, as the Python host (up to v0.4.0) had them:
//! - ids rotate over 1-9999 from a random start, and an id is not used again while a request with
//!   it is pending, or within the reply timeout after it was taken;
//! - a reply line whose id has no pending request is out of context: shown as raw, never acted
//!   on. So is the first line after connecting, when its request was sent before that connection
//!   (it may be the cut end of something older);
//! - a restart of the device while `reboot` or `crash` is pending is their success; for any other
//!   command it means the reply is lost. A restart is seen by the port closing, by the pipeline
//!   (seq, uptime, boot), or by the ROM banner, which needs no log line before it.
//!
//! The shared cases are in `conformance/exchange_cases.tsv`.

use std::collections::BTreeMap;
use std::time::Duration;

use anstyle::{AnsiColor, Effects, Style};
use logcat_wire::crc::crc32;
use logcat_wire::frame::{Block, BlockState};
use logcat_wire::line::{Line, parse_log};
use logcat_wire::reply::{Reply as Wire, RequestId};

use crate::pipeline::{Event, NoticeKind};
use crate::render::{self, Styled};

/// The first word of every command the device knows (wire-format 2.1).
pub const COMMANDS: [&str; 5] = ["info", "stats", "log", "reboot", "crash"];
/// The commands whose success is a restart.
const RESTARTING: [&str; 2] = ["reboot", "crash"];
/// How long a reply may take, and a block may go without bytes (ADR-012 section 6).
pub const REPLY_TIMEOUT: Duration = Duration::from_secs(2);
/// Boot to the first line takes about 1 s; a USB re-enumeration a few more.
pub const RESTART_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_ID: u16 = 9999;
/// What the ROM prints at every reset.
const ROM_BANNER: &str = "ESP-ROM:";
/// Commands whose reply carries blocks: their JSON always has "blocks", empty or not.
const BLOCK_COMMANDS: [&str; 2] = ["log tail", "log dump"];
/// The blocks of one reply, at most: the flash of the boards is 4 MiB.
const MAX_REPLY_BYTES: usize = 64 * 1024 * 1024;
/// Why a block aborted by the device is not used.
const ABORTED: &str = "aborted by the device";

/// Hands out request ids: 1-9999, rotating from a start.
#[derive(Clone, Debug)]
pub struct RequestIds {
    next: u16,
}

impl RequestIds {
    /// From `start` (1-9999).
    #[must_use]
    pub fn starting_at(start: u16) -> Self {
        Self {
            next: start.clamp(1, MAX_ID),
        }
    }

    /// From a random start: two shells in a row do not reuse each other's ids.
    #[must_use]
    pub fn random() -> Self {
        use std::hash::BuildHasher;
        let random = std::collections::hash_map::RandomState::new().hash_one(std::process::id());
        let start = u16::try_from(random % u64::from(MAX_ID)).unwrap_or(0) + 1;
        Self::starting_at(start)
    }

    fn take(&mut self, busy: impl Fn(u16) -> bool) -> Option<u16> {
        for _ in 0..MAX_ID {
            let candidate = self.next;
            self.next = self.next % MAX_ID + 1;
            if !busy(candidate) {
                return Some(candidate);
            }
        }
        None
    }
}

/// A block of a reply, and why it cannot be used, if it cannot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplyBlock {
    /// The block.
    pub block: Block,
    /// Why it is not the file's content (wire-format 3: the host discards it). `None`: it is.
    pub problem: Option<String>,
}

impl ReplyBlock {
    fn new(block: Block, aborted: bool) -> Self {
        let problem = if aborted {
            Some(ABORTED.to_owned())
        } else {
            problem(&block)
        };
        Self { block, problem }
    }

    /// Whether the content can be used.
    #[must_use]
    pub fn ok(&self) -> bool {
        self.problem.is_none()
    }

    /// The lines of the content through the parser of wire-format 1: garbage and torn lines are
    /// classified, never shown as records.
    #[must_use]
    pub fn lines(&self) -> Vec<Line> {
        // Without a final newline, the last piece is a torn line.
        self.block
            .content
            .split_inclusive(|&byte| byte == b'\n')
            .map(|piece| match parse_log(piece) {
                Ok(line) => Line::Log(line),
                Err(reason) => Line::Invalid {
                    reason,
                    raw: piece.to_vec(),
                },
            })
            .collect()
    }
}

/// Why a block cannot be used, in the words the Python host used.
fn problem(block: &Block) -> Option<String> {
    match block.state {
        BlockState::Good => None,
        BlockState::WrongCrc => Some(format!(
            "CRC mismatch: #END says {:08x}, content is {:08x}",
            block.crc32.unwrap_or_default(),
            crc32(0, &block.content)
        )),
        BlockState::NoEnd => Some("no #END after the content".to_owned()),
        BlockState::Lost => Some("connection lost inside the block".to_owned()),
    }
}

/// What came back for one request, complete or not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    /// Its id.
    pub id: u16,
    /// The request without its id, as `log level APP D`.
    pub command: String,
    /// Every data line, in order.
    pub fields: Vec<(String, String)>,
    /// The end: `ok`, or the error code and its text.
    pub end: Option<(String, String)>,
    /// `log dump` sends one per file.
    pub blocks: Vec<ReplyBlock>,
    /// The device restarted while it was pending.
    pub restarted: bool,
    /// Why there is no complete reply; empty when there is one.
    pub failure: String,
    /// From the request to its end.
    pub elapsed: Duration,
}

impl Reply {
    fn new(id: u16, command: String) -> Self {
        Self {
            id,
            command,
            fields: Vec::new(),
            end: None,
            blocks: Vec::new(),
            restarted: false,
            failure: String::new(),
            elapsed: Duration::ZERO,
        }
    }

    /// A request that ended without a reply, for `why`.
    #[must_use]
    pub fn failed(id: u16, command: &str, why: &str) -> Self {
        let mut reply = Self::new(id, command.to_owned());
        reply.failure = why.to_owned();
        reply
    }

    /// The first word of the command.
    #[must_use]
    pub fn verb(&self) -> &str {
        self.command.split(' ').next().unwrap_or_default()
    }

    /// Whether it worked.
    #[must_use]
    pub fn ok(&self) -> bool {
        if !self.failure.is_empty() {
            return false;
        }
        if RESTARTING.contains(&self.verb()) {
            // The `#.` of a reboot can be lost when the port drops at the reset: the restart is
            // what counts. (A `#!` ends the request at once, so it never reaches a restart.)
            return self.restarted;
        }
        self.end.as_ref().is_some_and(|(code, _)| code == "ok")
    }

    /// The error of the device, if it ended with one.
    fn error(&self) -> Option<(&str, &str)> {
        self.end
            .as_ref()
            .filter(|(code, _)| code != "ok")
            .map(|(code, text)| (code.as_str(), text.as_str()))
    }
}

#[derive(Debug)]
struct Pending {
    reply: Reply,
    started: Duration,
    deadline: Duration,
    /// `reboot` said ok: now waiting for the restart.
    acknowledged: bool,
    /// A block of this reply failed its CRC: the reply fails at its terminator.
    damaged: String,
}

/// The requests in flight, and what the device says about them.
#[derive(Debug)]
pub struct Exchange {
    ids: RequestIds,
    pending: BTreeMap<u16, Pending>,
    /// Recent ids: not used again within the timeout.
    taken_at: BTreeMap<u16, Duration>,
    /// The next line is the first after connecting.
    fresh: bool,
    connected_at: Option<Duration>,
    /// A ROM banner ended this boot's restart: the restart the pipeline sees after it (at the
    /// ROM's reset line, or at the first log line of the new boot) is the same one, and must not
    /// end the requests sent during the boot.
    banner_restart: bool,
}

impl Default for Exchange {
    fn default() -> Self {
        Self::new(RequestIds::random())
    }
}

impl Exchange {
    /// With these ids.
    #[must_use]
    pub fn new(ids: RequestIds) -> Self {
        Self {
            ids,
            pending: BTreeMap::new(),
            taken_at: BTreeMap::new(),
            fresh: false,
            connected_at: None,
            banner_restart: false,
        }
    }

    /// Registers a request and gives its id: register before writing it to the port. `None`
    /// when every id is in use.
    pub fn start(&mut self, command: &str, now: Duration) -> Option<u16> {
        let pending = &self.pending;
        self.taken_at.retain(|id, taken| {
            now.saturating_sub(*taken) < REPLY_TIMEOUT || pending.contains_key(id)
        });
        let taken = &self.taken_at;
        let id = self.ids.take(|candidate| taken.contains_key(&candidate))?;
        self.taken_at.insert(id, now);
        let timeout = if command.split(' ').next() == Some("crash") {
            RESTART_TIMEOUT
        } else {
            REPLY_TIMEOUT
        };
        self.pending.insert(
            id,
            Pending {
                reply: Reply::new(id, command.to_owned()),
                started: now,
                deadline: now + timeout,
                acknowledged: false,
                damaged: String::new(),
            },
        );
        Some(id)
    }

    /// Ends a request that will get no reply: its write failed, or it was abandoned.
    pub fn cancel(&mut self, id: u16, failure: &str, now: Duration) -> Option<Reply> {
        let pending = self.pending.remove(&id)?;
        Some(finish(pending, now, failure.to_owned()))
    }

    /// Whether a request with this id waits for its reply: the framer's question.
    #[must_use]
    pub fn expects(&self, id: RequestId) -> bool {
        matches!(id, RequestId::Number(number) if self.pending.contains_key(&number))
    }

    /// Bytes are arriving for this request's block: its time starts again (ADR-012 section 6:
    /// at most 2 s without bytes inside a block), but not past `limit`.
    pub fn touch(&mut self, id: u16, now: Duration, limit: Duration) {
        if let Some(pending) = self.pending.get_mut(&id) {
            pending.deadline = pending.deadline.max((now + REPLY_TIMEOUT).min(limit));
        }
    }

    /// Takes one event of the pipeline. Gives the requests it ended, and whether the event is a
    /// reply line out of context, to be shown as raw.
    pub fn observe(&mut self, event: &Event, now: Duration) -> (Vec<Reply>, bool) {
        match event {
            Event::Notice(NoticeKind::Connected, _) => {
                self.fresh = true;
                self.banner_restart = false;
                self.connected_at = Some(now);
                (Vec::new(), false)
            }
            Event::Notice(NoticeKind::Disconnected, _) => {
                (self.restart_or_lose("the port closed", now), false)
            }
            Event::Notice(NoticeKind::Restart, _) => {
                if std::mem::take(&mut self.banner_restart) {
                    return (Vec::new(), false);
                }
                (self.restart_or_lose("the device restarted", now), false)
            }
            Event::Notice(..) => (Vec::new(), false),
            Event::Block { block, aborted } => {
                self.fresh = false;
                self.block(block, *aborted, now)
            }
            Event::Line(line, _) => {
                let fresh = std::mem::take(&mut self.fresh);
                match line {
                    Line::Reply(reply) => self.reply_line(reply, now, fresh),
                    Line::Raw(text) if text.starts_with(ROM_BANNER) => {
                        // The ROM prints it at every reset. A one-command shell may see no log
                        // line before a `reboot` lands (about 0.1 s after `ok`): the banner is
                        // the only sign.
                        self.banner_restart = true;
                        (self.restart_or_lose("the device restarted", now), false)
                    }
                    Line::Log(_) => {
                        self.banner_restart = false;
                        (Vec::new(), false)
                    }
                    _ => (Vec::new(), false),
                }
            }
        }
    }

    /// Ends the requests whose time is up.
    pub fn expire(&mut self, now: Duration) -> Vec<Reply> {
        let late: Vec<u16> = self
            .pending
            .iter()
            .filter(|(_, pending)| now >= pending.deadline)
            .map(|(id, _)| *id)
            .collect();
        let mut done = Vec::new();
        for id in late {
            let Some(pending) = self.pending.remove(&id) else {
                continue;
            };
            let failure = if pending.acknowledged || pending.reply.verb() == "crash" {
                format!("no restart seen in {} s", RESTART_TIMEOUT.as_secs())
            } else {
                format!("no reply in {} s", REPLY_TIMEOUT.as_secs())
            };
            done.push(finish(pending, now, failure));
        }
        done
    }

    fn reply_line(&mut self, line: &Wire, now: Duration, fresh: bool) -> (Vec<Reply>, bool) {
        let id = match line {
            Wire::Data { id, .. }
            | Wire::End { id, .. }
            | Wire::DumpBegin { id, .. }
            | Wire::DumpEnd { id, .. } => *id,
        };
        let RequestId::Number(id) = id else {
            return (Vec::new(), true);
        };
        let connected_at = self.connected_at;
        let Some(pending) = self
            .pending
            .get_mut(&id)
            .filter(|pending| !(fresh && connected_at.is_some_and(|at| pending.started < at)))
        else {
            return (Vec::new(), true);
        };
        match line {
            // A #BEGIN or #END that reaches us as a line was not framed as a block.
            Wire::DumpBegin { .. } | Wire::DumpEnd { .. } => (Vec::new(), true),
            Wire::Data { fields, .. } => {
                pending.reply.fields.extend(fields.iter().cloned());
                (Vec::new(), false)
            }
            Wire::End { code, text, .. } => {
                pending.reply.end = Some((code.clone(), text.clone()));
                if pending.reply.verb() == "reboot" && code == "ok" {
                    pending.acknowledged = true; // done when the restart shows up
                    pending.deadline = now + RESTART_TIMEOUT;
                    return (Vec::new(), false);
                }
                let Some(pending) = self.pending.remove(&id) else {
                    return (Vec::new(), false);
                };
                let failure = pending.damaged.clone();
                (vec![finish(pending, now, failure)], false)
            }
        }
    }

    fn block(&mut self, block: &Block, aborted: bool, now: Duration) -> (Vec<Reply>, bool) {
        let RequestId::Number(id) = block.id else {
            return (Vec::new(), true);
        };
        let Some(pending) = self.pending.get_mut(&id) else {
            return (Vec::new(), true);
        };
        let added = ReplyBlock::new(block.clone(), aborted);
        let problem = added.problem.clone();
        pending.reply.blocks.push(added);
        let total: usize = pending
            .reply
            .blocks
            .iter()
            .map(|block| block.block.content.len())
            .sum();
        if total > MAX_REPLY_BYTES {
            // The flash is a few MiB: a device that sends more is broken, and memory is not.
            let Some(pending) = self.pending.remove(&id) else {
                return (Vec::new(), false);
            };
            let failure = format!(
                "reply too large: over {} MiB of blocks",
                MAX_REPLY_BYTES >> 20
            );
            return (vec![finish(pending, now, failure)], false);
        }
        if aborted {
            // Its `#!` comes next, and ends the reply with the device's reason.
            return (Vec::new(), false);
        }
        if problem.is_none() || block.crc32.is_some() {
            // A wrong CRC still came with its #END: the framing held, so the next blocks and the
            // terminator are still ours. The reply fails when it ends, not now: ending it now
            // would hand the rest of a `log dump` to the stream as live log.
            if let Some(problem) = problem
                && pending.damaged.is_empty()
            {
                pending.damaged = format!("dump block damaged: {problem}");
            }
            pending.deadline = pending.deadline.max(now + REPLY_TIMEOUT);
            return (Vec::new(), false);
        }
        // No #END after the content: its terminator may have gone into the byte count.
        let Some(pending) = self.pending.remove(&id) else {
            return (Vec::new(), false);
        };
        let failure = format!("dump block damaged: {}", problem.unwrap_or_default());
        (vec![finish(pending, now, failure)], false)
    }

    fn restart_or_lose(&mut self, why: &str, now: Duration) -> Vec<Reply> {
        let pending = std::mem::take(&mut self.pending);
        pending
            .into_values()
            .map(|mut pending| {
                if RESTARTING.contains(&pending.reply.verb()) {
                    pending.reply.restarted = true;
                    finish(pending, now, String::new())
                } else {
                    finish(pending, now, format!("no reply: {why}"))
                }
            })
            .collect()
    }
}

fn finish(pending: Pending, now: Duration, failure: String) -> Reply {
    let mut reply = pending.reply;
    reply.failure = failure;
    reply.elapsed = now.saturating_sub(pending.started);
    reply
}

// ------------------------------------------------------------------ printing a reply

/// What the shell prints for a reply.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Printed {
    /// To stdout.
    pub out: Vec<Styled>,
    /// To stderr.
    pub err: Vec<Styled>,
    /// The exit code: 0 when it worked, 1 otherwise.
    pub code: u8,
}

const BOLD: Style = Style::new().effects(Effects::BOLD);
const DIM: Style = Style::new().effects(Effects::DIMMED);
const GREEN: Style = Style::new().fg_color(Some(anstyle::Color::Ansi(AnsiColor::Green)));
const ERROR: Style = Style::new()
    .fg_color(Some(anstyle::Color::Ansi(AnsiColor::Red)))
    .effects(Effects::BOLD);

fn styled(text: &str, style: Style) -> Styled {
    let mut out = Styled::default();
    out.device(text, style);
    out
}

/// The reply as text: the fields with their keys aligned, the blocks, and the error or the ok.
#[must_use]
pub fn printed(reply: &Reply) -> Printed {
    let mut printed = Printed {
        code: exit_code(reply),
        ..Printed::default()
    };
    let width = reply
        .fields
        .iter()
        .map(|(key, _)| key.chars().count())
        .max()
        .unwrap_or(0);
    for (key, value) in &reply.fields {
        let mut line = Styled::default();
        line.device(&format!("{key:width$}"), BOLD);
        line.push("  ", Style::new());
        line.device(value, Style::new());
        printed.out.push(line);
    }
    for block in &reply.blocks {
        // A file's block (`log dump`) says which file it closes; the RAM tail needs no name.
        let name = if block.block.name == "ram" {
            String::new()
        } else {
            format!("{}: ", block.block.name)
        };
        if let Some(problem) = &block.problem {
            // Not the file's content: only what went wrong.
            let text = format!("{name}{} bytes, {problem}", block.block.size);
            printed.out.push(styled(&text, DIM));
            continue;
        }
        let lines = block.lines();
        for line in &lines {
            printed.out.push(render::styled(line, None));
        }
        let text = format!(
            "{name}{} lines, {} bytes, CRC ok",
            lines.len(),
            block.block.size
        );
        printed.out.push(styled(&text, DIM));
    }
    if !reply.failure.is_empty() {
        printed
            .err
            .push(styled(&format!("error: {}", reply.failure), ERROR));
    } else if let Some((code, text)) = reply.error() {
        let detail = if text.is_empty() {
            String::new()
        } else {
            format!(": {text}")
        };
        printed
            .err
            .push(styled(&format!("error: {code}{detail}"), ERROR));
    } else if reply.restarted {
        printed.out.push(styled("ok: the device restarted", GREEN));
    } else if reply.fields.is_empty() && reply.blocks.is_empty() {
        printed.out.push(styled("ok", GREEN));
    }
    printed
}

/// 0 when the reply worked, 1 otherwise.
#[must_use]
pub fn exit_code(reply: &Reply) -> u8 {
    u8::from(!reply.ok())
}

// ------------------------------------------------------------------ JSON

/// The reply as a JSON object, spaced as Python's `json.dumps` (ADR-012 section 6: JSON is made
/// on the host, never on the wire). A key that comes more than once (one line per sink) becomes
/// a list of its values.
#[must_use]
pub fn reply_json(reply: &Reply) -> String {
    let mut object = Object::default();
    object.raw("id", reply.id.to_string());
    object.string("command", &reply.command);
    object.raw("ok", reply.ok().to_string());
    if !reply.fields.is_empty() {
        let mut keys: Vec<(&str, Vec<String>)> = Vec::new();
        for (key, value) in &reply.fields {
            let value = field_value(value);
            match keys.iter_mut().find(|(seen, _)| seen == key) {
                Some((_, values)) => values.push(value),
                None => keys.push((key, vec![value])),
            }
        }
        let mut fields = Object::default();
        for (key, values) in keys {
            let value = match <[String; 1]>::try_from(values) {
                Ok([one]) => one,
                Err(values) => format!("[{}]", values.join(", ")),
            };
            fields.raw(key, value);
        }
        object.raw("fields", fields.end());
    }
    if !reply.blocks.is_empty() || BLOCK_COMMANDS.contains(&reply.command.as_str()) {
        let blocks: Vec<String> = reply.blocks.iter().map(block_json).collect();
        object.raw("blocks", format!("[{}]", blocks.join(", ")));
    }
    if let Some((code, text)) = reply.error() {
        object.string("code", code);
        if !text.is_empty() {
            object.string("text", text);
        }
    }
    if RESTARTING.contains(&reply.verb()) {
        object.raw("restarted", reply.restarted.to_string());
    }
    if !reply.failure.is_empty() {
        object.string("error", &reply.failure);
    }
    let elapsed = (reply.elapsed.as_secs_f64() * 1000.0).round_ties_even();
    object.raw("elapsed_ms", format!("{elapsed:.0}"));
    object.end()
}

/// One block: a damaged block's content is not the file's, so it comes without lines and with
/// the problem.
fn block_json(block: &ReplyBlock) -> String {
    let mut object = Object::default();
    object.string("name", &block.block.name);
    object.raw("bytes", block.block.size.to_string());
    object.raw("ok", block.ok().to_string());
    match &block.problem {
        None => {
            let lines: Vec<String> = block
                .block
                .content
                .split(|&byte| byte == b'\n')
                .filter(|line| !line.is_empty())
                .map(|line| json_string(&ascii_escaped(line)))
                .collect();
            object.raw("lines", format!("[{}]", lines.join(", ")));
        }
        Some(problem) => object.string("problem", problem),
    }
    object.end()
}

/// A value as JSON wants it: digits become a number (values on the wire are never signed).
fn field_value(value: &str) -> String {
    if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
        let number = value.trim_start_matches('0');
        return if number.is_empty() { "0" } else { number }.to_owned();
    }
    json_string(value)
}

/// The bytes as text, bytes outside ASCII as `\xNN` (Python's `backslashreplace`).
fn ascii_escaped(data: &[u8]) -> String {
    let mut out = String::new();
    for &byte in data {
        if byte.is_ascii() {
            out.push(char::from(byte));
        } else {
            out += &format!("\\x{byte:02x}");
        }
    }
    out
}

/// A JSON string as Python's `json.dumps` writes it: ASCII only.
fn json_string(text: &str) -> String {
    let mut out = String::from("\"");
    for char in text.chars() {
        match char {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            ' '..='~' => out.push(char),
            _ => {
                let mut units = [0; 2];
                for unit in char.encode_utf16(&mut units) {
                    out += &format!("\\u{unit:04x}");
                }
            }
        }
    }
    out.push('"');
    out
}

/// A JSON object in the making.
#[derive(Default)]
struct Object(Vec<String>);

impl Object {
    fn raw(&mut self, key: &str, value: String) {
        self.0.push(format!("{}: {value}", json_string(key)));
    }

    fn string(&mut self, key: &str, value: &str) {
        self.raw(key, json_string(value));
    }

    fn end(self) -> String {
        format!("{{{}}}", self.0.join(", "))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    const fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    #[test]
    fn ids_rotate_and_skip_the_ones_in_use() {
        let mut ids = RequestIds::starting_at(9998);
        assert_eq!(ids.take(|_| false), Some(9998));
        assert_eq!(ids.take(|id| id == 9999), Some(1));
        assert_eq!(ids.take(|_| true), None);
    }

    #[test]
    fn a_random_start_is_an_id() {
        for _ in 0..100 {
            let mut ids = RequestIds::random();
            let id = ids.take(|_| false).unwrap();
            assert!((1..=MAX_ID).contains(&id));
        }
    }

    #[test]
    fn an_id_is_not_taken_again_within_the_timeout() {
        let mut exchange = Exchange::new(RequestIds::starting_at(5));
        let first = exchange.start("info", ms(0)).unwrap();
        exchange.cancel(first, "gone", ms(10));
        exchange.ids = RequestIds::starting_at(5);
        assert_eq!(exchange.start("info", ms(1999)), Some(6));
        exchange.ids = RequestIds::starting_at(5);
        assert_eq!(exchange.start("info", ms(2000)), Some(5));
    }

    #[test]
    fn touch_extends_up_to_the_limit() {
        let mut exchange = Exchange::new(RequestIds::starting_at(7));
        exchange.start("log dump", ms(0));
        exchange.touch(7, ms(1500), ms(2500));
        assert!(exchange.expire(ms(2499)).is_empty());
        assert_eq!(exchange.expire(ms(2500)).len(), 1);
    }

    #[test]
    fn a_reply_with_too_many_blocks_fails() {
        let mut exchange = Exchange::new(RequestIds::starting_at(7));
        exchange.start("log dump", ms(0));
        let block = |size: usize| Block {
            id: RequestId::Number(7),
            name: "f".to_owned(),
            size: size as u64,
            content: vec![b'a'; size],
            crc32: Some(0), // the state says it is good
            state: BlockState::Good,
        };
        let event = |size| Event::Block {
            block: block(size),
            aborted: false,
        };
        for _ in 0..4 {
            assert!(exchange.observe(&event(16 << 20), ms(1)).0.is_empty());
        }
        let (done, _) = exchange.observe(&event(1), ms(2));
        assert_eq!(done[0].failure, "reply too large: over 64 MiB of blocks");
        // What comes after is no longer this reply's.
        assert!(!exchange.expects(RequestId::Number(7)));
    }

    #[test]
    fn json_strings_are_those_of_python() {
        assert_eq!(json_string("a\"b\\c"), r#""a\"b\\c""#);
        // Built from pieces: the escapes are what is tested.
        let b = '\\';
        // As Python: everything outside space to `~`, DEL too.
        assert_eq!(
            json_string("\u{0}\u{1b}\u{7f}"),
            format!("\"{b}u0000{b}u001b{b}u007f\"")
        );
        assert_eq!(
            json_string("\u{e9}\u{1f600}"),
            format!("\"{b}u00e9{b}ud83d{b}ude00\"")
        );
        assert_eq!(field_value("007"), "7");
        assert_eq!(field_value("000"), "0");
        assert_eq!(field_value("1.2"), "\"1.2\"");
    }
}
