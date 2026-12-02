//! conformance/: filters, a line on the screen, and the whole way from bytes to the screen.
#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

#[path = "../../logcat-wire/tests/support/mod.rs"]
mod support;

use std::fmt::Write as _;

use esp_logcat::filter::{Filter, Problem};
use esp_logcat::pipeline::{Event, Pipeline};
use esp_logcat::render;
use logcat_wire::line::{IdfLine, Level, Line, LogLine, classify};
use support::{Row, bytes, check, same, utf8};

fn log(tag: &str, level: Level) -> Line {
    Line::Log(LogLine {
        boot: 0,
        seq: 1,
        uptime_ms: 1,
        level,
        tag: tag.to_owned(),
        msg: "m".to_owned(),
        truncated: false,
    })
}

fn idf(tag: &str, level: Level) -> Line {
    Line::Idf(IdfLine {
        level,
        timestamp_ms: 1,
        tag: tag.to_owned(),
        msg: "m".to_owned(),
    })
}

fn filter_case(row: &Row) -> Result<(), String> {
    let specs: Vec<String> = row[1]
        .split(',')
        .filter(|spec| !spec.is_empty())
        .map(|spec| utf8(spec.strip_prefix('x').expect("x")))
        .collect();
    let expected = &row[3..];
    let parsed = Filter::parse(&specs);
    if row[2] == "error" {
        let problem = match expected[0].as_str() {
            "empty" => Problem::Empty,
            "missing_tag" => Problem::MissingTag,
            "colon" => Problem::Colon,
            "level" => Problem::Level,
            "fatal" => Problem::Fatal,
            other => panic!("unknown reason {other}"),
        };
        return same(&parsed.map_err(|error| error.problem()), &Err(problem));
    }
    let filter = parsed.map_err(|error| error.to_string())?;
    match row[2].as_str() {
        "levels" => {
            for line in [log, idf] {
                let shown: String = "EWIDV"
                    .bytes()
                    .filter_map(Level::from_letter)
                    .filter(|&level| filter.accepts(&line(&expected[0], level)))
                    .map(Level::letter)
                    .collect();
                same(&shown, &expected[1])?;
            }
            Ok(())
        }
        "line" => same(
            &filter.accepts(&classify(&bytes(&expected[0]))),
            &(expected[1] == "1"),
        ),
        "describe" => {
            same(&filter.to_string(), &expected[0])?;
            same(&Filter::parse(&[filter.to_string()]), &Ok(filter))
        }
        "trivial" => same(&filter.is_trivial(), &(expected[0] == "1")),
        other => panic!("unknown kind {other}"),
    }
}

#[test]
fn filters() {
    check("filter", filter_case);
}

#[test]
fn screen() {
    check("screen", |row| {
        same(&render::line(&classify(&bytes(&row[1]))), &utf8(&row[2]))
    });
}

fn hex(text: &str) -> String {
    text.bytes().fold(String::new(), |mut out, byte| {
        write!(out, "{byte:02x}").unwrap();
        out
    })
}

fn described(event: &Event) -> String {
    match event {
        Event::Line(line) => format!("line:{}", hex(&render::line(line))),
        Event::Notice(_, text) if text == "connect" || text == "drop" => text.clone(),
        Event::Notice(kind, text) => format!("note:{}:{}", kind.name(), hex(text)),
    }
}

fn pipeline_case(row: &Row, cut: usize) -> Result<(), String> {
    let mut pipeline = Pipeline::default();
    let mut events = Vec::new();
    for step in row[1].split_whitespace() {
        match step {
            "connect" => events.extend(pipeline.connected(step.to_owned())),
            "drop" => events.extend(pipeline.disconnected(step.to_owned())),
            _ => {
                let data = bytes(step.strip_prefix("feed:").expect("a step"));
                for piece in data.chunks(cut) {
                    events.extend(pipeline.feed(piece));
                }
            }
        }
    }
    events.extend(pipeline.finish());
    let got: Vec<String> = events.iter().map(described).collect();
    same(&got.join(" "), &row[2])?;
    same(&pipeline.summary(), &row[3])
}

#[test]
fn pipeline() {
    for cut in [usize::MAX, 1, 7] {
        check("pipeline", |row| pipeline_case(row, cut));
    }
}

#[test]
fn restarts() {
    for cut in [usize::MAX, 1, 7] {
        check("restart", |row| pipeline_case(row, cut));
    }
}

/// The Python host puts the notice before the other lines of the same read.
#[test]
fn the_notice_of_a_cut_comes_right_before_its_line() {
    let mut pipeline = Pipeline::default();
    let mut data = b"a\n".to_vec();
    data.extend([b'x'; 1030]);
    data.extend(b"\nb\n");
    let kinds: Vec<bool> = pipeline
        .feed(&data)
        .iter()
        .map(|event| matches!(event, Event::Notice(..)))
        .collect();
    assert_eq!(kinds, [false, true, false, false]);
}
