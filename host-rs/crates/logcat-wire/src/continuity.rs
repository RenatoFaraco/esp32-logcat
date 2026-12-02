//! Continuity of the stream: lost lines, reordered ones, restarts.
//!
//! The firmware numbers every line it keeps (`seq`, modulo 1e6, assigned after the tag filter),
//! so lost lines can be told from filtered ones (ADR-004). The shared cases are in
//! `conformance/stream_cases.tsv`.
//!
//! Each connection starts over: lines written while no one was reading were never sent, so a
//! jump across a reconnect is not a loss. The first line of a new connection is still compared
//! with the last one before it, only to catch a restart: on the native USB the reset drops the
//! port, and the ROM banner is gone before the host can open it again.
//!
//! A restart of any ESP-IDF firmware is seen too, without lines of ours: by the ROM's `rst:` line,
//! or by the clock of the ESP-IDF lines going back. Whatever shows it first tells it, once. The
//! shared cases of this are in `conformance/restart_cases.tsv` (this host only, ADR-014).

use alloc::borrow::ToOwned;
use alloc::collections::VecDeque;
use alloc::string::String;

use crate::line::{Line, LogLine};

const SEQ_MODULO: u32 = 1_000_000;
/// Depth of the firmware's log queue: how far out of order a line can be written.
const REORDER_WINDOW: u32 = 32;
const UPTIME_TOLERANCE_MS: u32 = 1000;
const UPTIME_WRAP_MARGIN_MS: u32 = 60_000;
const ROM_BANNER: &str = "ESP-ROM:";

/// Where a line is in the stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    /// Boot counter.
    pub boot: u16,
    /// Sequence number.
    pub seq: u32,
    /// Milliseconds since boot.
    pub uptime_ms: u32,
}

impl From<&LogLine> for Position {
    fn from(line: &LogLine) -> Self {
        Self {
            boot: line.boot,
            seq: line.seq % SEQ_MODULO,
            uptime_ms: line.uptime_ms,
        }
    }
}

/// Something that happened just before a line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    /// Lines lost: the device's queue was full, or the wire.
    Gap {
        /// How many.
        lines: u32,
        /// The line that showed it.
        before_seq: u32,
    },
    /// Lines written before the connection: not received, but not lost either.
    Missed {
        /// How many.
        lines: u32,
        /// The line that showed it.
        before_seq: u32,
    },
    /// Written out of order by the device.
    Reorder {
        /// The late line.
        seq: u32,
        /// The newest one so far.
        after: u32,
        /// It had been reported lost.
        was_lost: bool,
    },
    /// The device restarted.
    Restart {
        /// Its number in the session, from 1.
        number: u64,
        /// What showed it.
        cause: RestartCause,
    },
    /// In sequence, but the uptime went back: a corrupted line?
    UptimeBack {
        /// The line.
        seq: u32,
        /// How much.
        by_ms: u32,
    },
    /// Far behind in sequence with the uptime going forward: a corrupted `seq`?
    SeqBack {
        /// The newest one so far.
        from: u32,
        /// The odd one.
        to: u32,
    },
}

/// What showed a restart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RestartCause {
    /// The ROM's `rst:` line. Device text: escape it before showing it.
    Rom {
        /// Why the chip was reset.
        reason: String,
    },
    /// The clock of the ESP-IDF lines went back.
    Clock {
        /// Milliseconds of the last line before.
        from_ms: u64,
        /// Milliseconds of the first line after.
        to_ms: u64,
    },
    /// A line of ours.
    Log {
        /// The last line before.
        from: Position,
        /// The first line after.
        to: Position,
    },
}

/// Totals of a session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// Lines lost.
    pub lost: u64,
    /// Lines written before the connection.
    pub missed: u64,
    /// Lines out of order.
    pub reordered: u64,
    /// Restarts of the device.
    pub restarts: u64,
    /// Uptime going back in sequence.
    pub uptime_back: u64,
    /// `seq` far behind.
    pub seq_back: u64,
    /// Connections after the first.
    pub reconnects: u64,
    /// Lines cut by the splitter.
    pub overflows: u64,
}

/// Follows the sequence of the stream.
#[derive(Debug, Default)]
pub struct Continuity {
    counters: Counters,
    connected: bool,
    last: Option<Position>,
    /// The last line may have been sitting in the native port's FIFO.
    last_maybe_stale: bool,
    before_reconnect: Option<Position>,
    /// A ROM banner since the last log line.
    booted: bool,
    /// Recently reported lost: a late arrival undoes the loss.
    recent_lost: VecDeque<u32>,
    /// The clock of the last ESP-IDF line. It starts before the `uptime` of ours (the bootloader
    /// counts): they are never compared. It survives a reconnection.
    last_idf_ms: Option<u64>,
    /// No ESP-IDF line yet since the connection or the ROM banner: any step back is a restart.
    idf_strict: bool,
    /// Something of a boot was seen: a ROM line is not the beginning of the log.
    seen: bool,
}

impl Continuity {
    /// The totals so far.
    #[must_use]
    pub fn counters(&self) -> Counters {
        self.counters
    }

    /// The port was opened.
    pub fn connected(&mut self) {
        if self.connected {
            self.counters.reconnects += 1;
        }
        self.connected = true;
        if let Some(last) = self.last.take() {
            self.before_reconnect = Some(last);
        }
        self.recent_lost.clear();
        self.idf_strict = true;
    }

    /// The splitter cut a line.
    pub fn overflow(&mut self) {
        self.counters.overflows += 1;
    }

    /// Takes the next line. The notice describes what happened before it.
    pub fn observe(&mut self, line: &Line, maybe_stale: bool) -> Option<Notice> {
        match line {
            Line::Raw(text) if text.starts_with(ROM_BANNER) => {
                self.booted = true;
                self.idf_strict = true;
                None
            }
            Line::Raw(text) => rom_reset(text).and_then(|reason| self.observe_rom(reason)),
            Line::Log(line) => {
                self.seen = true;
                self.observe_log(line.into(), maybe_stale)
            }
            Line::Idf(line) => {
                self.seen = true;
                self.observe_idf(line.timestamp_ms)
            }
            Line::Invalid { .. } | Line::Reply(_) => {
                self.seen = true;
                None
            }
        }
    }

    fn observe_rom(&mut self, reason: &str) -> Option<Notice> {
        // A log may begin with a boot: that is not a restart. A connection was there before it.
        let known = self.connected || self.seen;
        self.seen = true;
        self.last_idf_ms = None;
        self.forget_our_lines();
        known.then(|| {
            self.restart(RestartCause::Rom {
                reason: reason.to_owned(),
            })
        })
    }

    fn observe_idf(&mut self, now: u64) -> Option<Notice> {
        let last = self.last_idf_ms.replace(now);
        // Lines of two tasks may come a little out of order, but not across a reconnection or a boot.
        let tolerance = if core::mem::take(&mut self.idf_strict) {
            0
        } else {
            UPTIME_TOLERANCE_MS
        };
        let last = last.filter(|&last| went_back(last, now, tolerance))?;
        self.forget_our_lines();
        Some(self.restart(RestartCause::Clock {
            from_ms: last,
            to_ms: now,
        }))
    }

    /// The restart is told: our first line after it does not tell it again.
    fn forget_our_lines(&mut self) {
        self.last = None;
        self.before_reconnect = None;
    }

    fn observe_log(&mut self, line: Position, maybe_stale: bool) -> Option<Notice> {
        let last = self.last.replace(line);
        let last_maybe_stale = core::mem::replace(&mut self.last_maybe_stale, maybe_stale);
        let booted = core::mem::take(&mut self.booted);
        let Some(last) = last else {
            let before = self.before_reconnect.take()?;
            return (booted || restarted_meanwhile(before, line))
                .then(|| self.restart_by_line(before, line));
        };
        if booted {
            return Some(self.restart_by_line(last, line));
        }
        let ahead = distance(last.seq, line.seq);
        let behind = distance(line.seq, last.seq);
        let went_back = uptime_went_back(last.uptime_ms, line.uptime_ms);
        if line.boot != last.boot || (ahead != 1 && went_back) {
            return Some(self.restart_by_line(last, line));
        }
        if ahead == 1 {
            return went_back.then(|| {
                self.counters.uptime_back += 1;
                Notice::UptimeBack {
                    seq: line.seq,
                    by_ms: last.uptime_ms.saturating_sub(line.uptime_ms),
                }
            });
        }
        if behind <= REORDER_WINDOW {
            self.keep(last, last_maybe_stale); // the newest seq stays
            return Some(self.reorder(last, line));
        }
        if ahead > SEQ_MODULO / 2 {
            if line.uptime_ms < last.uptime_ms {
                return Some(self.restart_by_line(last, line));
            }
            self.keep(last, last_maybe_stale); // trust the older one
            self.counters.seq_back += 1;
            return Some(Notice::SeqBack {
                from: last.seq,
                to: line.seq,
            });
        }
        Some(self.gap(last, line, ahead - 1, last_maybe_stale))
    }

    fn keep(&mut self, last: Position, maybe_stale: bool) {
        self.last = Some(last);
        self.last_maybe_stale = maybe_stale;
    }

    fn reorder(&mut self, last: Position, line: Position) -> Notice {
        self.counters.reordered += 1;
        let found = self.recent_lost.iter().position(|&seq| seq == line.seq);
        if let Some(index) = found {
            self.recent_lost.remove(index);
            self.counters.lost -= 1;
        }
        Notice::Reorder {
            seq: line.seq,
            after: last.seq,
            was_lost: found.is_some(),
        }
    }

    fn gap(&mut self, last: Position, line: Position, lines: u32, stale: bool) -> Notice {
        let before_seq = line.seq;
        if stale {
            self.counters.missed += u64::from(lines);
            return Notice::Missed { lines, before_seq };
        }
        self.counters.lost += u64::from(lines);
        for offset in lines.saturating_sub(REORDER_WINDOW) + 1..=lines {
            if self.recent_lost.len() == REORDER_WINDOW as usize {
                self.recent_lost.pop_front();
            }
            self.recent_lost.push_back((last.seq + offset) % SEQ_MODULO);
        }
        Notice::Gap { lines, before_seq }
    }

    fn restart_by_line(&mut self, from: Position, to: Position) -> Notice {
        // The same, the other way around.
        self.last_idf_ms = None;
        self.restart(RestartCause::Log { from, to })
    }

    fn restart(&mut self, cause: RestartCause) -> Notice {
        self.counters.restarts += 1;
        self.recent_lost.clear();
        Notice::Restart {
            number: self.counters.restarts,
            cause,
        }
    }
}

/// The reason in a line that starts like `rst:0x1 (POWERON),boot:0xc (SPI_FAST_FLASH_BOOT)`.
fn rom_reset(text: &str) -> Option<&str> {
    let (code, rest) = text.strip_prefix("rst:0x")?.split_once(" (")?;
    let (reason, boot) = rest.split_once("),boot:0x")?;
    let hex = |text: &str| text.starts_with(|digit: char| digit.is_ascii_hexdigit());
    let whole = hex(code) && code.bytes().all(|digit| digit.is_ascii_hexdigit()) && hex(boot);
    (whole && !reason.is_empty()).then_some(reason)
}

/// How far ahead `to` is, going around the modulo.
fn distance(from: u32, to: u32) -> u32 {
    (to + SEQ_MODULO - from) % SEQ_MODULO
}

/// Across a reconnect no reorder is possible: unsent lines are dropped, not kept.
fn restarted_meanwhile(before: Position, line: Position) -> bool {
    let ahead = distance(before.seq, line.seq);
    line.boot != before.boot
        || uptime_went_back(before.uptime_ms, line.uptime_ms)
        || ahead == 0
        || ahead > SEQ_MODULO / 2
}

fn uptime_went_back(previous: u32, current: u32) -> bool {
    went_back(previous.into(), current.into(), UPTIME_TOLERANCE_MS)
}

fn went_back(previous: u64, current: u64, tolerance_ms: u32) -> bool {
    let before_the_wrap = u64::from(u32::MAX - UPTIME_WRAP_MARGIN_MS) + 1..=u64::from(u32::MAX);
    if before_the_wrap.contains(&previous) && current < u64::from(UPTIME_WRAP_MARGIN_MS) {
        return false; // 32-bit milliseconds wrap after about 49.7 days
    }
    previous.saturating_sub(current) > u64::from(tolerance_ms)
}
