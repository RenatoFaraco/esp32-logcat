//! Device bytes to what is shown: split, classify, follow the sequence, count. Shared by
//! `stream` and `replay`, and it is where `--save` records: on the input of the processing (each
//! line as the splitter gave it, and the notices of the transport), so that a replay of the
//! file runs the same input through the same code and shows the same thing.
//!
//! The shell reads with the framer instead of the splitter ([`Pipeline::console`]): the dump
//! blocks of its requests are read by byte count (wire-format section 3).
//!
//! The shared cases are in `conformance/`: `pipeline`, `restart`, `replay`, `save` and
//! `exchange`.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, Write};

use logcat_wire::continuity::{self, Continuity, Counters, RestartCause};
use logcat_wire::encoding::Decoder;
use logcat_wire::fifo::Fifo;
use logcat_wire::frame::{Block, BlockState, Framer, Item};
use logcat_wire::line::{Line, MAX_LINE, classify_with};
use logcat_wire::reply::{Reply, RequestId};
use logcat_wire::session::{
    self, HEADER, Record, Timestamp, read_record, write_line, write_notice,
};
use logcat_wire::splitter::{LineSplitter, MAX_PENDING};

/// What a notice is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeKind {
    /// The port was opened.
    Connected,
    /// The port was lost, or the file could not be read.
    Disconnected,
    /// The port is absent or busy.
    Waiting,
    /// Lines lost.
    Gap,
    /// Lines written before the connection.
    Missed,
    /// Lines out of order.
    Reorder,
    /// The device restarted.
    Restart,
    /// In sequence, with the uptime going back.
    UptimeBack,
    /// A `seq` far behind.
    SeqBack,
    /// A line was cut.
    Overflow,
    /// The filter in use.
    Filter,
    /// The session file can no longer be written.
    SaveFailed,
    /// The file being replayed.
    Source,
}

impl NoticeKind {
    /// The name in the shared cases.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Connected => "connected",
            Self::Disconnected => "disconnected",
            Self::Waiting => "waiting",
            Self::Gap => "gap",
            Self::Missed => "missed",
            Self::Reorder => "reorder",
            Self::Restart => "restart",
            Self::UptimeBack => "uptime_back",
            Self::SeqBack => "seq_back",
            Self::Overflow => "overflow",
            Self::Filter => "filter",
            Self::SaveFailed => "save_failed",
            Self::Source => "source",
        }
    }

    /// The kind a session file keeps, if it keeps this one: the others are computed again.
    fn saved(self) -> Option<session::NoticeKind> {
        match self {
            Self::Connected => Some(session::NoticeKind::Connected),
            Self::Disconnected => Some(session::NoticeKind::Disconnected),
            Self::Waiting => Some(session::NoticeKind::Waiting),
            Self::Overflow => Some(session::NoticeKind::Overflow),
            _ => None,
        }
    }
}

impl From<session::NoticeKind> for NoticeKind {
    fn from(kind: session::NoticeKind) -> Self {
        match kind {
            session::NoticeKind::Connected => Self::Connected,
            session::NoticeKind::Disconnected => Self::Disconnected,
            session::NoticeKind::Waiting => Self::Waiting,
            session::NoticeKind::Overflow => Self::Overflow,
        }
    }
}

/// Something to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A device line, with the PC time it came at when it is known.
    Line(Line, Option<Timestamp>),
    /// About the stream.
    Notice(NoticeKind, String),
    /// A dump block of a request (console only).
    Block {
        /// The block.
        block: Block,
        /// The device ended the reply inside it: its `#!` line comes next.
        aborted: bool,
    },
}

/// The PC's local time, now.
pub type Clock = fn() -> Timestamp;

/// Where `--save` writes. A write error never stops the stream: the recorder turns itself off,
/// and the pipeline says so once.
struct Recorder {
    out: Box<dyn Write + Send>,
    clock: Clock,
    error: Option<String>,
    reported: bool,
}

impl Recorder {
    fn write(&mut self, record: &[u8]) {
        if self.error.is_some() {
            return;
        }
        // One flush a record: Ctrl+C or a crash keeps what was seen.
        if let Err(error) = self.out.write_all(record).and_then(|()| self.out.flush()) {
            self.error = Some(reason(&error));
        }
    }

    /// The first time a write failed.
    fn failure(&mut self) -> Option<Event> {
        let error = self.error.as_ref().filter(|_| !self.reported)?;
        self.reported = true;
        Some(Event::Notice(
            NoticeKind::SaveFailed,
            format!("save stopped: {error}"),
        ))
    }
}

/// The text of a system error, without Rust's "(os error N)".
#[must_use]
pub fn reason(error: &io::Error) -> String {
    let text = error.to_string();
    match text.rfind(" (os error ") {
        Some(at) if text.ends_with(')') => text.get(..at).unwrap_or(&text).to_owned(),
        _ => text,
    }
}

/// What a saved file can carry around the device bytes.
#[derive(Debug, Default)]
struct File {
    /// `TAG:` right before the newline, and a last line without its newline, are accepted.
    lenient: bool,
    /// A byte order mark, UTF-16: read before the header is looked at.
    decoder: Decoder,
    /// The first bytes, until there are enough to see the header.
    head: Vec<u8>,
    /// Decided by the first line.
    session: Option<bool>,
}

/// From bytes and connections to events, with the statistics of the session.
#[derive(Default)]
pub struct Pipeline {
    splitter: LineSplitter,
    fifo: Fifo,
    continuity: Continuity,
    log: u64,
    idf: u64,
    raw: u64,
    replies: u64,
    /// By reason, in alphabetical order.
    invalid: BTreeMap<&'static str, u64>,
    /// Live: when each line came.
    clock: Option<Clock>,
    /// Replay.
    file: Option<File>,
    recorder: Option<Recorder>,
    /// Console: reads the blocks of the requests.
    framer: Option<Framer>,
    /// After a dump aborted by the device, the start of a live line that went into the block.
    carry: Vec<u8>,
}

impl fmt::Debug for Pipeline {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("Pipeline")
            .field("summary", &self.summary())
            .finish_non_exhaustive()
    }
}

impl Pipeline {
    /// A live device. With a clock, each line has the PC time it came at.
    #[must_use]
    pub fn live(clock: Option<Clock>) -> Self {
        Self {
            clock,
            ..Self::default()
        }
    }

    /// A live device spoken to by the shell: the dump blocks of its requests are read by byte
    /// count ([`Pipeline::feed_framed`]).
    #[must_use]
    pub fn console(clock: Option<Clock>) -> Self {
        Self {
            clock,
            framer: Some(Framer::default()),
            ..Self::default()
        }
    }

    /// A saved file: a session, or a plain log.
    #[must_use]
    pub fn file(lenient: bool) -> Self {
        Self {
            // A session record can be longer than a device line (a cut line is 2 KiB of hex):
            // plain-log lines are cut at 1024 when they are taken.
            splitter: LineSplitter::new(MAX_PENDING * 64),
            file: Some(File {
                lenient,
                ..File::default()
            }),
            ..Self::default()
        }
    }

    /// Records the session into `out` from now on, starting with the header.
    pub fn record(&mut self, out: Box<dyn Write + Send>, clock: Clock) {
        let mut recorder = Recorder {
            out,
            clock,
            error: None,
            reported: false,
        };
        recorder.write(HEADER);
        self.recorder = Some(recorder);
    }

    /// What is being read, before its bytes. Not recorded: a save of a replay is a new session.
    pub fn source(&mut self, text: String) -> Vec<Event> {
        let mut out = Vec::new();
        self.notice(NoticeKind::Source, text, None, &mut out);
        out
    }

    /// The port was opened. `text` says so.
    pub fn connected(&mut self, text: String) -> Vec<Event> {
        let mut out = Vec::new();
        self.notice(NoticeKind::Connected, text, None, &mut out);
        out
    }

    /// The port was lost, or the file could not be read: the torn tail comes first (and the
    /// block being read, lost).
    pub fn disconnected(&mut self, text: String) -> Vec<Event> {
        let mut out = self.flush_tail();
        self.notice(NoticeKind::Disconnected, text, None, &mut out);
        out
    }

    /// The port cannot be opened for now.
    pub fn waiting(&mut self, text: String) -> Vec<Event> {
        let mut out = Vec::new();
        self.notice(NoticeKind::Waiting, text, None, &mut out);
        out
    }

    /// Takes bytes of the device read by the console. `expects` says whether a request waits for
    /// a reply: only then is its `#BEGIN` a block. Without a framer, the same as `feed`.
    pub fn feed_framed(&mut self, data: &[u8], expects: impl Fn(RequestId) -> bool) -> Vec<Event> {
        if self.framer.is_none() {
            return self.feed(data);
        }
        let mut out = Vec::new();
        // A line at a time, so that the notice of a cut comes right before its line.
        for piece in data.split_inclusive(|&byte| byte == b'\n') {
            let Some(framer) = &mut self.framer else {
                break;
            };
            let cuts = framer.overflows();
            let items = framer.feed(piece, &expects);
            for _ in cuts..framer.overflows() {
                self.notice(NoticeKind::Overflow, overflow_text(), None, &mut out);
            }
            for item in items {
                self.framed(item, &mut out);
            }
        }
        out
    }

    /// Gives up on the block being read, if it belongs to `id`: the rest of it is dropped.
    pub fn cancel_block(&mut self, id: RequestId) {
        if let Some(framer) = &mut self.framer
            && framer.block().is_some_and(|(open, _)| open == id)
        {
            framer.cancel_block();
        }
    }

    /// The block being read: its request, its announced size, and how many blocks have begun
    /// (two blocks of one reply have different numbers).
    #[must_use]
    pub fn block(&self) -> Option<(RequestId, u64, u64)> {
        let framer = self.framer.as_ref()?;
        let (id, size) = framer.block()?;
        Some((id, size, framer.blocks_begun()))
    }

    fn framed(&mut self, item: Item, out: &mut Vec<Event>) {
        match item {
            Item::Line(mut line) => {
                if !self.carry.is_empty() {
                    let mut whole = std::mem::take(&mut self.carry);
                    whole.append(&mut line);
                    line = whole;
                    // What the splitter would have kept of the whole line.
                    if line.strip_suffix(b"\n").unwrap_or(&line).len() > MAX_PENDING {
                        line.truncate(MAX_PENDING);
                        self.notice(NoticeKind::Overflow, overflow_text(), None, out);
                    }
                }
                self.received(line, out);
            }
            Item::Block(mut block) => {
                self.drop_carry(out);
                let Some((start, end)) = aborted_at(&block) else {
                    out.push(Event::Block {
                        block,
                        aborted: false,
                    });
                    return;
                };
                // wire-format 3: the `#!` ended the reply inside the block, and what came after
                // it is live log, read as content up to the byte count.
                let after: Vec<u8> = block.content.drain(start..).collect();
                out.push(Event::Block {
                    block,
                    aborted: true,
                });
                let (reply, rest) = after.split_at(end.saturating_sub(start).min(after.len()));
                self.received(reply.to_vec(), out);
                // Split as live lines are, with their cap.
                for piece in rest.split_inclusive(|&byte| byte == b'\n') {
                    let cuts = self.splitter.overflows();
                    let lines = self.splitter.feed(piece);
                    for _ in cuts..self.splitter.overflows() {
                        self.notice(NoticeKind::Overflow, overflow_text(), None, out);
                    }
                    for line in lines {
                        self.received(line, out);
                    }
                }
                // Its end comes as the next line of the framer.
                self.carry = self.splitter.flush().unwrap_or_default();
            }
        }
    }

    /// A carried start of a line that did not get its end: torn.
    fn drop_carry(&mut self, out: &mut Vec<Event>) {
        if !self.carry.is_empty() {
            let line = std::mem::take(&mut self.carry);
            self.received(line, out);
        }
    }

    /// Takes bytes of the device, or of the file.
    pub fn feed(&mut self, data: &[u8]) -> Vec<Event> {
        match &mut self.file {
            Some(file) => {
                let data = file.decoder.feed(data);
                self.split(&data)
            }
            None => self.split(data),
        }
    }

    fn split(&mut self, data: &[u8]) -> Vec<Event> {
        if let Some(file) = &mut self.file {
            let missing = HEADER.len().saturating_sub(file.head.len());
            file.head
                .extend_from_slice(data.get(..missing.min(data.len())).unwrap_or_default());
        }
        let mut out = Vec::new();
        // A line at a time, so that the notice of a cut comes right before its line.
        for piece in data.split_inclusive(|&byte| byte == b'\n') {
            let cuts = self.splitter.overflows();
            let lines = self.splitter.feed(piece);
            // In a file the cap is wider: received() says it (plain log), or the record is
            // ignored (session).
            let noticed = if self.file.is_some() {
                cuts
            } else {
                self.splitter.overflows()
            };
            for _ in cuts..noticed {
                self.notice(NoticeKind::Overflow, overflow_text(), None, &mut out);
            }
            for line in lines {
                self.received(line, &mut out);
            }
        }
        out
    }

    /// The input ended: what is left.
    pub fn finish(&mut self) -> Vec<Event> {
        if self.framer.is_some() {
            return self.flush_tail();
        }
        let mut out = match &mut self.file {
            Some(file) => {
                let rest = file.decoder.finish();
                self.split(&rest)
            }
            None => Vec::new(),
        };
        if let Some(mut tail) = self.splitter.flush() {
            let plain = |file: &File| file.lenient && !session::is_session(&file.head);
            if self.file.as_ref().is_some_and(plain) {
                // A plain log edited by hand often ends without a final newline: not a torn
                // line. In a session, a record without it was cut while being written, and is
                // ignored.
                tail.push(b'\n');
            }
            self.received(tail, &mut out);
        }
        out
    }

    fn flush_tail(&mut self) -> Vec<Event> {
        let mut out = Vec::new();
        if let Some(framer) = &mut self.framer {
            for item in framer.flush() {
                self.framed(item, &mut out);
            }
            self.drop_carry(&mut out);
            return out;
        }
        if let Some(tail) = self.splitter.flush() {
            self.received(tail, &mut out);
        }
        out
    }

    /// The totals of the sequence.
    #[must_use]
    pub fn counters(&self) -> Counters {
        self.continuity.counters()
    }

    /// Device lines so far, of every kind.
    #[must_use]
    pub fn lines(&self) -> u64 {
        self.log + self.idf + self.raw + self.replies + self.invalid()
    }

    /// Invalid lines so far.
    #[must_use]
    pub fn invalid(&self) -> u64 {
        self.invalid.values().sum()
    }

    /// The statistics in a line.
    #[must_use]
    pub fn summary(&self) -> String {
        let invalid: u64 = self.invalid.values().sum();
        let total = self.log + self.idf + self.raw + invalid + self.replies;
        let reasons: Vec<String> = self
            .invalid
            .iter()
            .map(|(reason, count)| format!("{reason} {count}"))
            .collect();
        let reasons = if reasons.is_empty() {
            String::new()
        } else {
            format!(" ({})", reasons.join(", "))
        };
        let Counters {
            lost,
            missed,
            reordered,
            restarts,
            uptime_back,
            seq_back,
            reconnects,
            overflows,
        } = self.counters();
        format!(
            "{total} lines, {} log, {} esp-idf, {} raw, {invalid} invalid{reasons}, {} replies | \
             lost {lost}, missed before connecting {missed}, reordered {reordered}, \
             restarts {restarts}, uptime back {uptime_back}, seq back {seq_back}, \
             reconnects {reconnects}, overflows {overflows}",
            self.log, self.idf, self.raw, self.replies
        )
    }

    /// A notice of the transport, or one read back from a session file (with its time): it is
    /// recorded, and it acts as it did live.
    fn notice(
        &mut self,
        kind: NoticeKind,
        text: String,
        time: Option<Timestamp>,
        out: &mut Vec<Event>,
    ) {
        if let (Some(recorder), Some(saved)) = (&mut self.recorder, kind.saved()) {
            let time = time.unwrap_or_else(recorder.clock);
            recorder.write(&write_notice(time, saved, &text));
            out.extend(recorder.failure());
        }
        match kind {
            NoticeKind::Connected => {
                self.continuity.connected();
                self.fifo.connected();
            }
            NoticeKind::Overflow => self.continuity.overflow(),
            _ => {}
        }
        out.push(Event::Notice(kind, text));
    }

    /// A line out of the splitter.
    fn received(&mut self, mut line: Vec<u8>, out: &mut Vec<Event>) {
        let Some(file) = &mut self.file else {
            let time = self.clock.map(|clock| clock());
            self.take(&line, time, out);
            return;
        };
        let session = *file
            .session
            .get_or_insert_with(|| session::is_session(&file.head));
        if session {
            match read_record(&line) {
                Some(Record::Line { time, raw }) => self.take(&raw, time, out),
                Some(Record::Notice { time, kind, text }) => {
                    self.notice(kind.into(), text, time, out);
                }
                None => {} // the header, a comment, a record this version does not know
            }
            return;
        }
        // Saved by `stream --time`: the PC time is not device data.
        if line.get(..PC_TIME.len()).is_some_and(is_pc_time) {
            line.drain(..PC_TIME.len());
        }
        if line.strip_suffix(b"\n").unwrap_or(&line).len() > MAX_PENDING {
            self.notice(NoticeKind::Overflow, overflow_text(), None, out);
            line.truncate(MAX_PENDING); // what the live splitter would have kept
        }
        self.take(&line, None, out);
    }

    /// A device line: recorded as it is, then shown.
    fn take(&mut self, line: &[u8], time: Option<Timestamp>, out: &mut Vec<Event>) {
        if let Some(recorder) = &mut self.recorder {
            recorder.write(&write_line(time, line));
            out.extend(recorder.failure());
        }
        let lenient = self.file.as_ref().is_some_and(|file| file.lenient);
        for (piece, maybe_stale) in self.fifo.pieces(line) {
            let line = classify_with(piece, lenient);
            self.count(&line);
            // It describes what happened before this line: it comes first.
            let notice = self.continuity.observe(&line, maybe_stale);
            out.extend(notice.map(describe));
            out.push(Event::Line(line, time));
        }
    }

    fn count(&mut self, line: &Line) {
        let counter = match line {
            Line::Log(_) => &mut self.log,
            Line::Idf(_) => &mut self.idf,
            Line::Raw(_) => &mut self.raw,
            Line::Reply(_) => &mut self.replies,
            Line::Invalid { reason, .. } => self.invalid.entry(reason.name()).or_default(),
        };
        *counter += 1;
    }
}

/// Where the `#!` that ended the reply inside a block is, if it did: the start of its line and
/// the end (after its newline). It may follow content without a newline: the device writes it
/// between two reads of the file.
///
/// The device writes it last, and only live log follows: the search goes from the end, and
/// tries a few candidates only, so a file that happens to hold `#! <id> ` earlier is not taken
/// for it, and no content makes the search slow. A candidate is a whole reply line: a newline
/// within [`MAX_LINE`] bytes, and the error of this request.
fn aborted_at(block: &Block) -> Option<(usize, usize)> {
    /// Candidates looked at, from the end.
    const TRIES: usize = 8;
    if block.state != BlockState::NoEnd {
        return None;
    }
    let marker = format!("#! {} ", block.id);
    let marker = marker.as_bytes();
    let content = &block.content;
    let candidates = content
        .windows(marker.len())
        .enumerate()
        .rev()
        .filter(|(_, window)| *window == marker)
        .take(TRIES);
    for (start, _) in candidates {
        let rest = content.get(start..)?;
        let Some(newline) = rest
            .iter()
            .take(MAX_LINE + 1)
            .position(|&byte| byte == b'\n')
        else {
            continue;
        };
        let body = rest.get(..newline)?;
        if matches!(Reply::parse(body), Some(Reply::End { id, code, .. }) if id == block.id && code != "ok")
        {
            return Some((start, start + newline + 1));
        }
    }
    None
}

/// `HH:MM:SS.mmm `, the column of `stream --time`, with `D` for a digit.
const PC_TIME: &[u8] = b"DD:DD:DD.DDD ";

fn is_pc_time(data: &[u8]) -> bool {
    data.iter()
        .zip(PC_TIME)
        .all(|(byte, expected)| match expected {
            b'D' => byte.is_ascii_digit(),
            literal => byte == literal,
        })
}

fn overflow_text() -> String {
    format!("over {MAX_PENDING} bytes without a newline: line cut, rest discarded")
}

fn describe(notice: continuity::Notice) -> Event {
    use continuity::Notice;
    let (kind, text) = match notice {
        Notice::Gap { lines, before_seq } => (
            NoticeKind::Gap,
            format!("{} lost before seq {before_seq:06}", count_of(lines)),
        ),
        Notice::Missed { lines, before_seq } => (
            NoticeKind::Missed,
            format!(
                "{} written before the connection not received (up to seq {before_seq:06})",
                count_of(lines)
            ),
        ),
        Notice::Reorder {
            seq,
            after,
            was_lost,
        } => {
            let note = if was_lost {
                " (not lost after all)"
            } else {
                ""
            };
            (
                NoticeKind::Reorder,
                format!("seq {seq:06} arrived after {after:06}{note}"),
            )
        }
        Notice::Restart { number, cause } => {
            let why = match cause {
                RestartCause::Rom { reason } => reason,
                RestartCause::Clock { from_ms, to_ms } => {
                    format!("timestamp went back ({from_ms} -> {to_ms} ms)")
                }
                RestartCause::Log { from, to } => format!(
                    "boot {:04} seq {:06} -> boot {:04} seq {:06}",
                    from.boot, from.seq, to.boot, to.seq
                ),
            };
            (
                NoticeKind::Restart,
                format!("restart #{number} \u{b7} {why}"),
            )
        }
        Notice::UptimeBack { seq, by_ms } => (
            NoticeKind::UptimeBack,
            format!("uptime went back {by_ms} ms at seq {seq:06} (corrupted line?)"),
        ),
        Notice::SeqBack { from, to } => (
            NoticeKind::SeqBack,
            format!(
                "seq went back from {from:06} to {to:06} with uptime going forward \
                 (corrupted line?)"
            ),
        ),
    };
    Event::Notice(kind, text)
}

fn count_of(lines: u32) -> String {
    format!("{lines} line{}", if lines == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn expects_7(id: RequestId) -> bool {
        id == RequestId::Number(7)
    }

    /// The events in words: blocks by name and state, lines as shown.
    fn words(events: &[Event]) -> Vec<String> {
        events
            .iter()
            .map(|event| match event {
                Event::Line(line, _) => crate::render::line(line),
                Event::Notice(_, text) => format!("-- {text}"),
                Event::Block { block, aborted } => {
                    format!("block {} {:?} {aborted}", block.name, block.state)
                }
            })
            .collect()
    }

    fn fed(pipeline: &mut Pipeline, data: &[u8], cut: usize) -> Vec<Event> {
        let mut events = Vec::new();
        for piece in data.chunks(cut) {
            events.extend(pipeline.feed_framed(piece, expects_7));
        }
        events
    }

    #[test]
    fn the_live_lines_after_an_aborted_dump_are_lines_again() {
        // The device read 17 bytes of the file, then the rotation removed it: the `#!`, and the
        // live log after it, are read as content up to the 60 bytes announced.
        let data = b"#BEGIN 7 log_001.txt 60\n0000:000003 00000\
            #! 7 failed log rotated during dump\n\
            0000:000008 0000000080 I T: x\n\
            0000:000009 0000000090 I T: y\n";
        for cut in [usize::MAX, 1, 7] {
            let mut pipeline = Pipeline::console(None);
            let events = fed(&mut pipeline, data, cut);
            assert_eq!(
                words(&events),
                [
                    "block log_001.txt NoEnd true",
                    "#! 7 failed log rotated during dump",
                    "0000:000008 0000000080 I T: x",
                    "0000:000009 0000000090 I T: y",
                ],
                "cut {cut}"
            );
            let Event::Block { block, .. } = &events[0] else {
                panic!("a block first");
            };
            assert_eq!(block.content, b"0000:000003 00000", "the file's part only");
            // Counted as the lines they are: no gap in the sequence, two log lines, one reply.
            assert!(
                pipeline
                    .summary()
                    .starts_with("3 lines, 2 log, 0 esp-idf, 0 raw")
            );
        }
    }

    #[test]
    fn a_block_without_end_and_without_a_reason_stays_what_it_is() {
        let data = b"#BEGIN 7 ram 4\nabcd0000:000001 0000000010 I T: x\n";
        let mut pipeline = Pipeline::console(None);
        let events = fed(&mut pipeline, data, usize::MAX);
        assert_eq!(
            words(&events),
            ["block ram NoEnd false", "0000:000001 0000000010 I T: x"]
        );
    }

    #[test]
    fn the_end_of_an_ok_is_not_a_reason() {
        // `#. 7 ok` inside the content is file content, and `#! 8` is not ours.
        let data = b"#BEGIN 7 ram 25\n#. 7 ok\n#! 8 failed x\nab\nzz\n";
        let mut pipeline = Pipeline::console(None);
        let events = fed(&mut pipeline, data, usize::MAX);
        assert_eq!(words(&events), ["block ram NoEnd false", "zz"]);
    }

    #[test]
    fn a_dropped_port_loses_the_block_and_its_carried_line() {
        let data = b"#BEGIN 7 ram 50\n#! 7 failed x\n0000:000008 00000";
        let mut pipeline = Pipeline::console(None);
        let mut events = fed(&mut pipeline, data, usize::MAX);
        events.extend(pipeline.disconnected("lost".to_owned()));
        assert_eq!(words(&events), ["block ram Lost false", "-- lost"]);
    }

    #[test]
    fn a_block_is_not_read_for_nobody() {
        let mut pipeline = Pipeline::console(None);
        let events = fed(&mut pipeline, b"#BEGIN 3 ram 0\n#END 3 00000000\n", 1);
        assert_eq!(words(&events), ["#BEGIN 3 ram 0", "#END 3 00000000"]);
    }

    #[test]
    fn a_reason_quoted_in_the_file_is_not_the_device_s() {
        // The file logged the text of an error; the device's own `#!` is the last one.
        let data = b"#BEGIN 7 f 73\n0000:000001 0000000010 I APP: got #! 7 failed x\n\
            0000:#! 7 failed real\nab\nzz\n";
        let mut pipeline = Pipeline::console(None);
        let events = fed(&mut pipeline, data, usize::MAX);
        assert_eq!(
            words(&events),
            ["block f NoEnd true", "#! 7 failed real", "ab", "zz"]
        );
    }

    #[test]
    fn a_long_line_after_the_reason_is_cut_as_live_lines_are() {
        // 14 + 2985 + 1 bytes: the long line ends inside the count.
        let mut data = b"#BEGIN 7 f 3000\n#! 7 failed x\n".to_vec();
        data.extend(std::iter::repeat_n(b'a', 2985));
        data.extend(b"\nzz\n");
        let mut pipeline = Pipeline::console(None);
        let events = fed(&mut pipeline, &data, usize::MAX);
        let shown = words(&events);
        assert_eq!(shown[0], "block f NoEnd true");
        assert_eq!(shown[1], "#! 7 failed x");
        assert!(shown[2].starts_with("-- over 1024 bytes"), "{shown:?}");
        assert_eq!(shown[3].len(), MAX_PENDING);
        assert_eq!(shown[4], "zz");
        assert_eq!(shown.len(), 5, "{shown:?}");
    }

    #[test]
    fn no_content_makes_the_search_slow() {
        let size = 4 * 1024 * 1024;
        let mut data = format!("#BEGIN 7 f {size}\n").into_bytes();
        data.extend(b"#! 7 a".iter().copied().cycle().take(size));
        data.extend(b"x\n");
        let mut pipeline = Pipeline::console(None);
        let start = std::time::Instant::now();
        let events = fed(&mut pipeline, &data, usize::MAX);
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
        assert!(matches!(events[0], Event::Block { aborted: false, .. }));
    }

    #[test]
    fn without_a_framer_blocks_are_lines() {
        let mut pipeline = Pipeline::default();
        let events = pipeline.feed_framed(b"#BEGIN 7 ram 0\n", expects_7);
        assert_eq!(words(&events), ["#BEGIN 7 ram 0"]);
    }
}
