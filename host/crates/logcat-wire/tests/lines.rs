//! conformance/: log lines, classification, console replies and requests.
#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod support;

use logcat_wire::crc::crc32;
use logcat_wire::line::{IdfLine, Level, Line, LogLine, classify, parse_log};
use logcat_wire::reply::{Reply, RequestId};
use logcat_wire::request::{Command, Request, RequestError};
use support::{Row, bytes, check, same, utf8};

fn level(letter: &str) -> Level {
    Level::from_letter(letter.as_bytes()[0]).expect("a level")
}

fn log_line(fields: &[String]) -> LogLine {
    LogLine {
        boot: fields[0].parse().unwrap(),
        seq: fields[1].parse().unwrap(),
        uptime_ms: fields[2].parse().unwrap(),
        level: level(&fields[3]),
        tag: fields[4].clone(),
        msg: utf8(&fields[5]),
        truncated: fields[6] == "1",
    }
}

#[test]
fn strict_lines() {
    check("line", |row| {
        let got = parse_log(&bytes(&row[2])).map_err(|reason| reason.name().to_owned());
        let expected = match row[1].as_str() {
            "ok" => Ok(log_line(&row[3..])),
            status => Err(status.to_owned()),
        };
        same(&got, &expected)
    });
}

fn classified(row: &Row) -> Result<(), String> {
    let data = bytes(&row[2]);
    let got = classify(&data);
    let fields = &row[3..];
    match row[1].as_str() {
        "log" => same(&got, &Line::Log(log_line(fields))),
        "invalid" => match &got {
            Line::Invalid { reason, raw } if *raw == data => {
                same(&reason.name(), &fields[0].as_str())
            }
            _ => Err(format!("got {got:?}")),
        },
        "idf" => same(
            &got,
            &Line::Idf(IdfLine {
                level: level(&fields[0]),
                timestamp_ms: fields[1].parse().unwrap(),
                tag: utf8(&fields[2]),
                msg: utf8(&fields[3]),
            }),
        ),
        "raw" => same(&got, &Line::Raw(utf8(&fields[0]))),
        kind => {
            let got_kind = match &got {
                Line::Reply(Reply::Data { .. }) => "data",
                Line::Reply(Reply::End { .. }) => "end",
                Line::Reply(Reply::DumpBegin { .. }) => "dump_begin",
                Line::Reply(Reply::DumpEnd { .. }) => "dump_end",
                _ => return Err(format!("got {got:?}")),
            };
            same(&got_kind, &kind)
        }
    }
}

#[test]
fn classification() {
    check("classify", classified);
}

fn id(word: &str) -> RequestId {
    RequestId::parse(word.as_bytes()).expect("an id")
}

#[test]
fn replies() {
    check("reply", |row| {
        let data = bytes(&row[2]);
        let fields = &row[3..];
        let expected = match row[1].as_str() {
            "block_crc" => return same(&format!("{:08x}", crc32(0, &data)), &fields[0]),
            "raw" => {
                return match classify(&data) {
                    Line::Raw(_) => Ok(()),
                    other => Err(format!("got {other:?}")),
                };
            }
            "data" => Reply::Data {
                id: id(&fields[0]),
                fields: fields[1]
                    .split(' ')
                    .map(|item| item.split_once('=').unwrap())
                    .map(|(key, value)| (key.to_owned(), value.to_owned()))
                    .collect(),
            },
            "end" => Reply::End {
                id: id(&fields[0]),
                code: fields[1].clone(),
                text: utf8(&fields[2]),
            },
            "dump_begin" => Reply::DumpBegin {
                id: id(&fields[0]),
                name: fields[1].clone(),
                size: fields[2].parse().unwrap(),
            },
            "dump_end" => Reply::DumpEnd {
                id: id(&fields[0]),
                crc32: u32::from_str_radix(&fields[1], 16).unwrap(),
            },
            kind => panic!("unknown kind {kind}"),
        };
        same(&classify(&data), &Line::Reply(expected))
    });
}

fn command(kind: &str, tag: &str, letter: &str) -> Command {
    match kind {
        "info" => Command::Info,
        "stats" => Command::Stats,
        "log_dump" => Command::LogDump,
        "log_tail" => Command::LogTail,
        "log_clear" => Command::LogClear,
        "log_sync" => Command::LogSync,
        "log_level" => Command::LogLevel {
            tag: tag.to_owned(),
            level: (letter != "N").then(|| level(letter)),
        },
        "reboot" => Command::Reboot,
        "crash_panic" => Command::CrashPanic,
        "crash_wdt" => Command::CrashWdt,
        other => panic!("unknown command {other}"),
    }
}

#[test]
fn requests() {
    check("request", |row| {
        let got = Request::parse(&bytes(&row[2]));
        let expected = match row[1].as_str() {
            "ok" => Ok(Request {
                id: id(&row[3]),
                command: command(&row[4], &row[5], &row[6]),
            }),
            "empty" => Err(RequestError::Empty),
            "bad_id" => Err(RequestError::BadId),
            "bad_command" => Err(RequestError::BadCommand(id(&row[3]))),
            "bad_args" => Err(RequestError::BadArgs(id(&row[3]))),
            status => panic!("unknown status {status}"),
        };
        same(&got, &expected)?;
        // What the host writes is what the device reads.
        if let Ok(request) = expected {
            let line = request.to_line().ok_or("no line")?;
            same(&Request::parse(line.as_bytes()), &Ok(request))?;
        }
        Ok(())
    });
}

#[test]
fn a_request_that_the_device_would_reject_is_not_written() {
    let with_tag = |tag: &str| Request {
        id: RequestId::Number(9999),
        command: Command::LogLevel {
            tag: tag.to_owned(),
            level: None,
        },
    };
    let cut = "t".repeat(48);
    for tag in ["", "a b", "a\n", "not ascii: é", cut.as_str()] {
        assert_eq!(with_tag(tag).to_line(), None, "{tag:?}");
    }
    assert_eq!(with_tag(&"t".repeat(47)).to_line().unwrap().len(), 65);
}
