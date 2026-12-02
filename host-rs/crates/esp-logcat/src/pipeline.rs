//! Device bytes to what is shown: split, classify, follow the sequence, count.
//! The shared cases are in `conformance/pipeline_cases.tsv`.

use std::collections::BTreeMap;

use logcat_wire::continuity::{self, Continuity, Counters, RestartCause};
use logcat_wire::fifo::Fifo;
use logcat_wire::line::{Line, classify};
use logcat_wire::splitter::{LineSplitter, MAX_PENDING};

/// What a notice is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeKind {
    /// The port was opened.
    Connected,
    /// The port was lost.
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
        }
    }
}

/// Something to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A device line.
    Line(Line),
    /// About the stream.
    Notice(NoticeKind, String),
}

/// From bytes and connections to events, with the statistics of the session.
#[derive(Debug, Default)]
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
}

impl Pipeline {
    /// The port was opened. `text` says so.
    pub fn connected(&mut self, text: String) -> Vec<Event> {
        self.continuity.connected();
        self.fifo.connected();
        vec![Event::Notice(NoticeKind::Connected, text)]
    }

    /// The port was lost: the torn tail comes first.
    pub fn disconnected(&mut self, text: String) -> Vec<Event> {
        let mut out = self.finish();
        out.push(Event::Notice(NoticeKind::Disconnected, text));
        out
    }

    /// Takes bytes of the device.
    pub fn feed(&mut self, data: &[u8]) -> Vec<Event> {
        let mut out = Vec::new();
        // A line at a time, so that the notice of a cut comes right before its line.
        for piece in data.split_inclusive(|&byte| byte == b'\n') {
            let cuts = self.splitter.overflows();
            let lines = self.splitter.feed(piece);
            for _ in cuts..self.splitter.overflows() {
                self.continuity.overflow();
                let text =
                    format!("over {MAX_PENDING} bytes without a newline: line cut, rest discarded");
                out.push(Event::Notice(NoticeKind::Overflow, text));
            }
            for line in lines {
                self.received(&line, &mut out);
            }
        }
        out
    }

    /// The input ended: what is left.
    pub fn finish(&mut self) -> Vec<Event> {
        let mut out = Vec::new();
        if let Some(tail) = self.splitter.flush() {
            self.received(&tail, &mut out);
        }
        out
    }

    /// The totals of the sequence.
    #[must_use]
    pub fn counters(&self) -> Counters {
        self.continuity.counters()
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

    fn received(&mut self, line: &[u8], out: &mut Vec<Event>) {
        for (piece, maybe_stale) in self.fifo.pieces(line) {
            let line = classify(piece);
            self.count(&line);
            // It describes what happened before this line: it comes first.
            let notice = self.continuity.observe(&line, maybe_stale);
            out.extend(notice.map(describe));
            out.push(Event::Line(line));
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
