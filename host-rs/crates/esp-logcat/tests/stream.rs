//! `stream` with fake outputs, and the program itself where it needs no port.
#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::io::{self, ErrorKind, Write};
use std::process::{Command, Output};
use std::time::Duration;

use esp_logcat::filter::Filter;
use esp_logcat::render;
use esp_logcat::stream::{Flow, Stream, follow};
use logcat_serial::{Bus, Event, Link, Options, PortInfo, Stop, Transport, Waiting};

const DEVICE: &[u8] =
    b"0000:000001 0000000010 I APP: hi\r\n0000:000003 0000000020 W PRESSURE: [bold]\r\n";

fn connected() -> Event {
    Event::Connected {
        port: "COM6".to_owned(),
        was: None,
    }
}

fn run(filter: &[&str], inputs: Vec<Event>) -> (String, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut stream = Stream::new(Filter::parse(filter).unwrap(), &mut out, &mut err);
    for input in inputs {
        assert_eq!(stream.take(input).unwrap(), Flow::Continue);
    }
    stream.summary();
    (
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

#[test]
fn lines_to_one_output_notices_and_summary_to_the_other() {
    let (out, err) = run(&[], vec![connected(), Event::Bytes(DEVICE.to_vec())]);
    assert_eq!(
        out,
        "0000:000001 0000000010 I APP: hi\n0000:000003 0000000020 W PRESSURE: [bold]\n"
    );
    let err: Vec<&str> = err.lines().collect();
    assert_eq!(
        err[..2],
        [
            "-- connected to COM6 --",
            "-- 1 line written before the connection not received (up to seq 000003) --"
        ]
    );
    assert!(err[2].starts_with("2 lines, 2 log, "), "{}", err[2]);
    assert_eq!(err.len(), 3);
}

#[test]
fn hidden_lines_still_count() {
    let inputs = vec![Event::Bytes(DEVICE.to_vec())];
    let (out, err) = run(&["*:S", "APP:I"], inputs);
    assert_eq!(out, "0000:000001 0000000010 I APP: hi\n");
    assert!(err.starts_with("-- filter: *:S APP:I --\n"), "{err}");
    assert!(err.contains("1 line lost"), "{err}");
    assert!(err.contains("lost 1,"), "{err}");
    assert!(err.ends_with(" | 1 hidden by filter\n"), "{err}");
}

#[test]
fn a_filter_that_hides_nothing_says_nothing() {
    let (_, err) = run(&["*:V"], vec![]);
    assert!(!err.contains("filter"), "{err}");
}

#[test]
fn the_reason_of_a_restart_is_escaped() {
    let bytes = b"rst:0x1 (\x07\x1b]0;x),boot:0xc\n".to_vec();
    let (_, err) = run(&[], vec![connected(), Event::Bytes(bytes)]);
    assert!(
        err.contains("-- restart #1 \u{b7} \\x07\\x1b]0;x --\n"),
        "{err}"
    );
}

#[test]
fn the_torn_tail_and_the_notices_of_a_drop() {
    let lost = Event::Disconnected {
        port: "COM6".to_owned(),
        reason: "bad\x1b[0m".to_owned(),
    };
    let waiting = Event::Waiting(Waiting::Busy("COM6".to_owned()));
    let inputs = vec![
        connected(),
        Event::Bytes(b"0000:00".to_vec()),
        lost,
        waiting,
    ];
    let (out, err) = run(&[], inputs);
    assert_eq!(out, "!! torn: 0000:00\n");
    assert!(
        err.contains("-- COM6: connection lost (bad\\x1b[0m) --\n"),
        "{err}"
    );
    assert!(
        err.contains("-- waiting for COM6: port busy (is a serial monitor open?) --\n"),
        "{err}"
    );
}

struct Broken(ErrorKind);

impl Write for Broken {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(self.0.into())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_closed_pipe_ends_the_stream_without_an_error() {
    let mut stream = Stream::new(Filter::default(), Broken(ErrorKind::BrokenPipe), io::sink());
    let flow = stream.take(Event::Bytes(DEVICE.to_vec())).unwrap();
    assert_eq!(flow, Flow::Closed);
}

#[test]
fn other_output_errors_are_errors() {
    let mut stream = Stream::new(
        Filter::default(),
        Broken(ErrorKind::StorageFull),
        io::sink(),
    );
    let error = stream.take(Event::Bytes(DEVICE.to_vec())).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::StorageFull);
}

#[test]
fn without_a_place_for_notices_the_lines_go_on() {
    let mut out = Vec::new();
    let mut stream = Stream::new(Filter::default(), &mut out, Broken(ErrorKind::BrokenPipe));
    stream.take(connected()).unwrap();
    stream.take(Event::Bytes(b"a\n".to_vec())).unwrap();
    stream.summary();
    assert_eq!(out, b"a\n");
}

/// A port that gives some chunks and then stops everything, or breaks.
struct Script {
    chunks: usize,
    stop: Option<Stop>,
}

impl Bus for Script {
    type Link = Self;

    fn ports(&mut self) -> Vec<PortInfo> {
        Vec::new()
    }

    fn open(&mut self, _: &str, _: u32) -> io::Result<Self> {
        Ok(Self {
            chunks: self.chunks,
            stop: self.stop.take(),
        })
    }
}

impl Link for Script {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.chunks == 0 {
            match &self.stop {
                Some(stop) => stop.set(),
                None => panic!("a bug in the reader"),
            }
            return Ok(0);
        }
        self.chunks -= 1;
        buffer[..2].copy_from_slice(b"a\n");
        Ok(2)
    }

    fn write(&mut self, _: &[u8]) -> io::Result<()> {
        Ok(())
    }

    fn set_dtr(&mut self, _: bool) -> io::Result<()> {
        Ok(())
    }

    fn set_rts(&mut self, _: bool) -> io::Result<()> {
        Ok(())
    }
}

fn start(chunks: usize, stop: &Stop, breaks: bool) -> Transport {
    let bus = Script {
        chunks,
        stop: (!breaks).then(|| stop.clone()),
    };
    let options = Options {
        port: "COM6".to_owned(),
        baud: 115_200,
        reset: false,
    };
    Transport::start(bus, options, stop.clone()).unwrap()
}

#[test]
fn what_was_received_before_a_stop_is_shown() {
    let stop = Stop::default();
    let transport = start(100, &stop, false);
    for _ in 0..1000 {
        if stop.is_set() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(stop.is_set());
    let mut out = Vec::new();
    let mut stream = Stream::new(Filter::default(), &mut out, io::sink());
    follow(&transport, &mut stream, &stop).unwrap();
    assert_eq!(out, b"a\n".repeat(100));
}

#[test]
fn a_closed_pipe_ends_the_following() {
    let stop = Stop::default();
    let transport = start(5, &stop, false);
    let mut stream = Stream::new(Filter::default(), Broken(ErrorKind::BrokenPipe), io::sink());
    follow(&transport, &mut stream, &stop).unwrap();
}

#[test]
fn a_reader_that_ends_by_itself_is_an_error() {
    let stop = Stop::default();
    let transport = start(1, &stop, true);
    let mut out = Vec::new();
    let mut stream = Stream::new(Filter::default(), &mut out, io::sink());
    assert!(follow(&transport, &mut stream, &stop).is_err());
    assert_eq!(out, b"a\n");
}

#[test]
fn the_text_of_a_port_is_escaped() {
    let port = PortInfo {
        device: "COM6".to_owned(),
        usb: Some((0x303A, 0x1001)),
        serial_number: Some("80:53:E0:0A:5D:AC".to_owned()),
        location: None,
        description: "USB\x1b[31m".to_owned(),
    };
    assert_eq!(
        render::port(&port),
        "COM6  303A:1001  SER=80:53:E0:0A:5D:AC  native USB-Serial-JTAG  USB\\x1b[31m"
    );
}

fn program(arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_esp-logcat"))
        .args(arguments)
        .output()
        .unwrap()
}

#[test]
fn usage_errors_exit_with_2() {
    for (arguments, text) in [
        (&["stream", "*:F"][..], "no F (fatal) level"),
        (&["stream", "a:b\x1b]0;x\x07:W"], "a:b\\x1b]0;x\\x07:W"),
        (&["stream", "--reset", "a:b:W"], "a tag cannot contain ':'"),
        (&["stream", "--baud", "0"], "--baud"),
        (&["stream", "--nope"], "--nope"),
        (&["nope"], "nope"),
        (&[], "Usage"),
    ] {
        let output = program(arguments);
        let err = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(2), "{arguments:?}: {err}");
        assert!(err.contains(text), "{arguments:?}: {err}");
    }
}

#[test]
fn the_version() {
    let output = program(&["--version"]);
    let expected = format!("esp-logcat {}\n", env!("CARGO_PKG_VERSION"));
    assert_eq!(String::from_utf8(output.stdout).unwrap(), expected);
}
