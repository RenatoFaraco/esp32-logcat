//! `stream` with fake outputs, and the program itself where it needs no port.
#![allow(missing_docs, clippy::unwrap_used, clippy::panic)]

use std::io::{self, ErrorKind, Write};
use std::process::{Command, Output};

use esp_logcat::filter::Filter;
use esp_logcat::stream::{Flow, Stream};
use logcat_serial::{Event, Waiting};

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
