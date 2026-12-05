//! conformance/: continuity, framing and the session file; and no input makes a parser panic.
#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod support;

use std::fmt::Write as _;

use logcat_wire::continuity::{Continuity, Counters, Notice, Position, RestartCause};
use logcat_wire::frame::{BlockState, Framer, Item};
use logcat_wire::line::{InvalidReason, Level, Line, LogLine, classify, parse_log};
use logcat_wire::reply::RequestId;
use logcat_wire::request::{Command, Request};
use logcat_wire::session::{
    HEADER, NoticeKind, Record, Timestamp, is_session, read_record, write_line, write_notice,
};
use logcat_wire::splitter::LineSplitter;
use support::{Row, bytes, check, same, utf8};

fn kind(notice: Notice) -> &'static str {
    match notice {
        Notice::Gap { .. } => "gap",
        Notice::Missed { .. } => "missed",
        Notice::Reorder { .. } => "reorder",
        Notice::Restart { .. } => "restart",
        Notice::UptimeBack { .. } => "uptime_back",
        Notice::SeqBack { .. } => "seq_back",
    }
}

fn log_line(numbers: &[&str]) -> Line {
    Line::Log(LogLine {
        boot: numbers[0].parse().unwrap(),
        seq: numbers[1].parse().unwrap(),
        uptime_ms: numbers[2].parse().unwrap(),
        level: Level::Info,
        tag: "T".to_owned(),
        msg: "m".to_owned(),
        truncated: false,
    })
}

#[test]
fn continuity() {
    check("stream", |row| {
        let mut stream = Continuity::default();
        let mut notices = Vec::new();
        for step in row[1].split(' ') {
            let parts: Vec<&str> = step.split(':').collect();
            let (line, stale) = match parts[0] {
                "C" => {
                    stream.connected();
                    continue;
                }
                "O" => {
                    stream.overflow();
                    continue;
                }
                "B" => (Line::Raw("ESP-ROM:esp32c3".to_owned()), false),
                "R" => (Line::Raw("rom".to_owned()), false),
                "I" => (
                    Line::Invalid {
                        reason: InvalidReason::Torn,
                        raw: b"00".to_vec(),
                    },
                    false,
                ),
                "L" => (log_line(&parts[1..]), false),
                "S" => (log_line(&parts[1..]), true),
                other => panic!("unknown step {other}"),
            };
            notices.extend(stream.observe(&line, stale).map(kind));
        }
        same(&notices.join(" "), &row[2])?;
        let mut expected = Counters::default();
        for item in row[3].split_whitespace() {
            let (name, value) = item.split_once('=').unwrap();
            let counter = match name {
                "lost" => &mut expected.lost,
                "missed" => &mut expected.missed,
                "reordered" => &mut expected.reordered,
                "restarts" => &mut expected.restarts,
                "uptime_back" => &mut expected.uptime_back,
                "seq_back" => &mut expected.seq_back,
                "reconnects" => &mut expected.reconnects,
                "overflows" => &mut expected.overflows,
                other => panic!("unknown counter {other}"),
            };
            *counter = value.parse().unwrap();
        }
        same(&stream.counters(), &expected)
    });
}

fn hex(data: &[u8]) -> String {
    data.iter().fold(String::new(), |mut out, byte| {
        write!(out, "{byte:02x}").unwrap();
        out
    })
}

fn described(item: &Item) -> String {
    match item {
        Item::Line(line) => format!("line:{}", hex(line)),
        Item::Block(block) => {
            let crc = block
                .crc32
                .map_or("-".to_owned(), |crc| format!("{crc:08x}"));
            let state = match block.state {
                BlockState::Good => "ok",
                BlockState::WrongCrc => "crc",
                BlockState::NoEnd => "no_end",
                BlockState::Lost => "lost",
            };
            format!(
                "block:{}:{}:{}:{}:{crc}:{state}",
                block.id,
                block.name,
                block.size,
                hex(&block.content)
            )
        }
    }
}

fn framed(row: &Row, cut: usize) -> String {
    let pending: Vec<RequestId> = row[1]
        .split(',')
        .filter_map(|word| RequestId::parse(word.as_bytes()))
        .collect();
    let mut framer = Framer::default();
    let mut out = Vec::new();
    for operation in row[2].split(' ') {
        match operation.split_once(':') {
            Some(("feed", data)) => {
                for piece in bytes(data).chunks(cut) {
                    out.extend(framer.feed(piece, |id| pending.contains(&id)));
                }
            }
            None if operation == "cancel" => framer.cancel_block(),
            None if operation == "flush" => out.extend(framer.flush()),
            _ => panic!("unknown operation {operation}"),
        }
    }
    out.iter().map(described).collect::<Vec<_>>().join(" ")
}

#[test]
fn framing() {
    for cut in [usize::MAX, 1, 7] {
        check("frame", |row| same(&framed(row, cut), &row[3]));
    }
}

#[test]
fn a_cancelled_block_makes_no_items_nor_another_block() {
    let mut framer = Framer::default();
    framer.feed(b"#BEGIN 4 ram 1000000\nabc", |_| true);
    assert_eq!(framer.block(), Some((RequestId::Number(4), 1_000_000)));
    framer.cancel_block();
    assert!(framer.feed(&[b'x'; 10_000], |_| true).is_empty());
    assert_eq!(framer.blocks_begun(), 1);
}

#[test]
fn the_splitter_counts_what_it_cuts() {
    let mut splitter = LineSplitter::new(8);
    assert_eq!(
        splitter.feed(b"0123456789abcdef\nok\n"),
        [b"01234567".to_vec(), b"ok\n".to_vec()]
    );
    assert_eq!(splitter.overflows(), 1);
    let mut splitter = LineSplitter::new(8);
    for byte in b"0123456789abcdef\nok\n" {
        splitter.feed(&[*byte]);
    }
    assert_eq!(splitter.overflows(), 1);
}

#[test]
fn notices_carry_their_numbers() {
    let mut stream = Continuity::default();
    let mut observe = |boot: &str, seq: &str, uptime: &str, stale: bool| {
        stream.observe(&log_line(&[boot, seq, uptime]), stale)
    };
    assert_eq!(observe("1", "10", "5000", true), None);
    assert_eq!(
        observe("1", "13", "5000", false),
        Some(Notice::Missed {
            lines: 2,
            before_seq: 13
        })
    );
    assert_eq!(
        observe("1", "17", "5000", false),
        Some(Notice::Gap {
            lines: 3,
            before_seq: 17
        })
    );
    for (seq, was_lost) in [(15, true), (15, false)] {
        assert_eq!(
            observe("1", "15", "5000", false),
            Some(Notice::Reorder {
                seq,
                after: 17,
                was_lost
            })
        );
    }
    assert_eq!(
        observe("1", "18", "3000", false),
        Some(Notice::UptimeBack {
            seq: 18,
            by_ms: 2000
        })
    );
    assert_eq!(
        observe("1", "999900", "3000", false),
        Some(Notice::SeqBack {
            from: 18,
            to: 999_900
        })
    );
    let position = |boot, seq, uptime_ms| Position {
        boot,
        seq,
        uptime_ms,
    };
    assert_eq!(
        observe("2", "0", "30", false),
        Some(Notice::Restart {
            number: 1,
            cause: RestartCause::Log {
                from: position(1, 18, 3000),
                to: position(2, 0, 30)
            }
        })
    );
}

#[test]
fn an_id_out_of_range_is_not_a_request() {
    for (number, valid) in [(0, false), (1, true), (9999, true), (10000, false)] {
        let request = Request {
            id: RequestId::Number(number),
            command: Command::Info,
        };
        assert_eq!(request.to_line().is_some(), valid, "{number}");
    }
}

fn moment(stamp: &str) -> Option<Timestamp> {
    Timestamp::parse(stamp.as_bytes())
}

fn session_case(row: &Row) -> Result<(), String> {
    let record = bytes(&row[2]);
    let expected = &row[3..];
    let line = || Record::Line {
        time: moment(&expected[0]),
        raw: bytes(&expected[1]),
    };
    let notice_kind = || NoticeKind::from_name(&expected[1]).expect("a saved kind");
    let time = || moment(&expected[0]).expect("a time");
    match row[1].as_str() {
        "session" => same(&is_session(&record), &true),
        "plain" => same(&is_session(&record), &false),
        "ignored" => same(&read_record(&record), &None),
        "read_line" => same(&read_record(&record), &Some(line())),
        "line" => {
            same(&read_record(&record), &Some(line()))?;
            same(
                &write_line(moment(&expected[0]), &bytes(&expected[1])),
                &record,
            )
        }
        "notice" | "notice_written" => {
            let text = utf8(&expected[2]);
            same(&write_notice(time(), notice_kind(), &text), &record)?;
            if row[1] == "notice_written" {
                return Ok(());
            }
            same(
                &read_record(&record),
                &Some(Record::Notice {
                    time: Some(time()),
                    kind: notice_kind(),
                    text,
                }),
            )
        }
        other => panic!("unknown kind {other}"),
    }
}

#[test]
fn session() {
    check("session", session_case);
    assert!(is_session(HEADER));
}

/// xorshift: the same bytes on every run, without a dependency.
struct Noise(u64);

impl Noise {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// Bytes that get deep into the parsers: pieces of real lines, then damage.
    fn line(&mut self) -> Vec<u8> {
        const SEEDS: [&[u8]; 10] = [
            b"0042:000137 0000123456 W PRESSURE: reading out of range\n",
            b"I (253) APP: hello\n",
            b"\x1b[0;31mE (1) wifi: x\x1b[0m\n",
            b"#> 7 fw=0.3.0 proto=1\n",
            b"#BEGIN 4 log_003.txt 40\n",
            b"#END 4 1a2b3c4d\n",
            b"#BEGIN 4 nnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnn 0\n",
            b"# 2026-11-08T10:15:02.120 raw 303030\n",
            b"ESP-ROM:esp32c3-api1-20210207\n",
            b"rst:0x1 (POWERON),boot:0xc (SPI_FAST_FLASH_BOOT)\n",
        ];
        let mut data = match self.next() % 11 {
            10 => format!(
                "{:04}:{:06} {:010} I T: x\n",
                self.next() % 3,
                self.next() % 1_000_000,
                self.next() % 100_000
            )
            .into_bytes(),
            seed => SEEDS[seed as usize].to_vec(),
        };
        for _ in 0..self.next() % 6 {
            let at = (self.next() as usize) % (data.len() + 1);
            match self.next() % 4 {
                0 => data.truncate(at),
                1 => data.insert(at, self.next() as u8),
                2 if at < data.len() => data[at] = self.next() as u8,
                _ => data.extend_from_within(..at),
            }
        }
        data
    }
}

#[test]
fn no_input_makes_a_parser_panic() {
    let mut noise = Noise(2026);
    let mut framer = Framer::default();
    let mut stream = Continuity::default();
    for round in 0..50_000u32 {
        let data = noise.line();
        let line = classify(&data);
        stream.observe(&line, round % 3 == 0);
        let _ = parse_log(&data);
        let _ = Request::parse(&data);
        let _ = read_record(&data);
        framer.feed(&data, |_| true);
        match round % 97 {
            0 => drop(framer.flush()),
            1 => framer.cancel_block(),
            2 => stream.connected(),
            _ => {}
        }
    }
}

#[test]
fn the_cut_of_the_bytes_never_matters() {
    let mut noise = Noise(96);
    for _ in 0..5_000 {
        let mut data = Vec::new();
        for _ in 0..20 {
            data.extend(noise.line());
        }
        let mut whole = Framer::default();
        let mut expected = whole.feed(&data, |_| true);
        expected.extend(whole.flush());
        let mut pieces = Framer::default();
        let mut got = Vec::new();
        let mut rest = data.as_slice();
        while !rest.is_empty() {
            let size = (1 + noise.next() as usize % 90).min(rest.len());
            let (piece, after) = rest.split_at(size);
            got.extend(pieces.feed(piece, |_| true));
            rest = after;
        }
        got.extend(pieces.flush());
        assert_eq!(got, expected);
        assert_eq!(pieces.overflows(), whole.overflows());
    }
}
