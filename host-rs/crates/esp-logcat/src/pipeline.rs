//! Device bytes to what is shown: split, classify, follow the sequence, count. Shared by
//! `stream` and `replay`, and it is where `--save` records: on the input of the processing (each
//! line as the splitter gave it, and the notices of the transport), so that a replay of the
//! file runs the same input through the same code and shows the same thing.
//!
//! The shared cases are in `conformance/`: `pipeline`, `restart`, `replay` and `save`.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, Write};

use logcat_wire::continuity::{self, Continuity, Counters, RestartCause};
use logcat_wire::encoding::Decoder;
use logcat_wire::fifo::Fifo;
use logcat_wire::line::{Line, classify_with};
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

    /// The port was lost, or the file could not be read: the torn tail comes first.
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
