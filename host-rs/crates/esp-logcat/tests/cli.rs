//! The command line, run as a program: what it refuses before a terminal or a port is touched.
#![allow(missing_docs, clippy::unwrap_used)]

use std::process::{Command, Output, Stdio};

/// A file that exists: the tests run in the crate's directory.
const SOME_FILE: &str = "Cargo.toml";

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_esp-logcat"))
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn tui_cannot_replay_stdin() {
    let output = run(&["tui", "--replay", "-"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("tui cannot replay stdin; use: esp-logcat replay -"));
}

#[test]
fn tui_says_which_file_it_cannot_read() {
    let output = run(&["tui", "--replay", "no-such-file.log"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("cannot read no-such-file.log: "));
    assert!(stderr(&output).contains("esp-logcat tui"));
}

#[test]
fn tui_rejects_a_bad_filter_first() {
    let output = run(&["tui", "--replay", SOME_FILE, "APP:Z"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(!stderr(&output).contains("cannot read"));
    assert!(!stderr(&output).contains("not a terminal"));
}

#[test]
fn tui_needs_a_terminal() {
    // The output of this test is a pipe.
    let output = run(&["tui", "--replay", SOME_FILE]);
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("the output is not a terminal"));
    assert!(output.stdout.is_empty(), "nothing drawn into the pipe");
}
