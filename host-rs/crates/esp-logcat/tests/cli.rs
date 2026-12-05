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

#[test]
fn shell_json_goes_with_one_command() {
    let output = run(&["shell", "--json"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(
        stderr(&output).contains("--json goes with one command: esp-logcat shell stats --json")
    );
}

#[test]
fn shell_wants_the_command_first() {
    let output = run(&["shell", "*:W", "info"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains(
        "the command comes first (info ...); filters are only for the interactive shell"
    ));
}

#[test]
fn shell_does_not_take_a_typo_for_a_filter() {
    let output = run(&["shell", "infoo"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains(
        "unknown command: infoo (a device command starts with one of: info stats log reboot \
         crash; a filter is TAG:L)"
    ));
}

#[test]
fn shell_says_what_a_bad_filter_could_have_been() {
    let output = run(&["shell", "APP:Z"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(
        stderr(&output)
            .contains("(a device command starts with one of: info stats log reboot crash)")
    );
}

#[test]
fn shell_help_lists_the_commands() {
    let output = run(&["shell", "help"]);
    assert_eq!(output.status.code(), Some(0));
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.starts_with("commands (the shell adds the request id):"));
    assert!(text.contains("crash panic | crash wdt"));
}

#[test]
fn dump_never_writes_into_an_existing_directory() {
    // The tests run in the crate's directory, which exists.
    let output = run(&["dump", "--out", "src"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("src exists: a dump goes into a new directory"));
}
