"""Writes conformance/replay_cases.tsv: a saved file to what `replay` shows (wire-format 4).

Usage (repository root): python conformance/make_replay_cases.py

A file goes the way of `stream`, read by `replay`: its encoding, plain log or session, the
records of a session, `--lenient`. The expectations are written by hand from the spec; no host
is the oracle. The result must not depend on how the file is read (whole, 1 by 1, 7 by 7).
The file is called `f`.

TSV columns: name, options, file_hex, output, summary.
- options: `lenient` or `-`
- output, separated by spaces, in order: line:<hex of the text on the screen>, or
  line@<PC time>:<hex> for a line with a known PC time; note:<kind>:<hex of its text>
- summary: the text of the summary
Lines starting with '#' are comments.
"""

import importlib
import sys
from pathlib import Path

HERE = Path(__file__).parent
OUT = HERE / "replay_cases.tsv"

sys.path.insert(0, str(HERE))
pipeline = importlib.import_module("make_pipeline_cases")
line, log, note, summary, wire = (
    pipeline.line,
    pipeline.log,
    pipeline.note,
    pipeline.summary,
    pipeline.wire,
)

HEADER = b"# esp-logcat session v1\n"
T = "2026-11-08T10:15:02.120"
T2 = "2026-11-08T10:15:03.410"
SOURCE = note("source", "replaying f")
LOG1 = log(1, 10)
LOG2 = log(2, 20)
CONNECTED = "connected to COM6"
OVERFLOW = "over 1024 bytes without a newline: line cut, rest discarded"


def at(stamp: str, text: str) -> str:
    return f"line@{stamp}:{text.encode('utf-8').hex()}"


def timed(text: str, stamp: str = T) -> bytes:
    return f"{stamp} {text}\n".encode()


def record(kind: str, rest: str, stamp: str = T) -> bytes:
    return f"# {stamp} {kind} {rest}\n".encode()


def raw(data: bytes, stamp: str = T) -> bytes:
    return record("raw", data.hex(), stamp)


def lf(*lines: str) -> bytes:
    return "".join(text + "\n" for text in lines).encode()


EMPTY_MESSAGE = "0000:000001 0000000010 I APP:"

# (name, options, file bytes, output, summary)
CASES = [
    # ---------------------------------------------------------------- a plain log
    ("empty_file", "-", b"", [SOURCE], summary()),
    ("plain_log", "-", wire(LOG1, LOG2), [SOURCE, line(LOG1), line(LOG2)], summary(logs=2)),
    (
        "plain_log_hash_lines_are_device_lines",
        "-",
        wire("#. 7 ok", "# a comment"),
        [SOURCE, line("#. 7 ok"), line("# a comment")],
        summary(raw=1, replies=1),
    ),
    (
        "plain_log_saved_with_the_time_column",
        "-",
        b"10:15:02.120 " + wire(LOG1),
        [SOURCE, line(LOG1)],
        summary(logs=1),
    ),
    (
        "plain_log_long_line_is_cut",
        "-",
        b"x" * 1030 + b"\n",
        [SOURCE, note("overflow", OVERFLOW), line("x" * 1024)],
        summary(raw=1, overflows=1),
    ),
    (
        "plain_log_last_line_without_newline",
        "-",
        wire(LOG1) + LOG2.encode(),
        [SOURCE, line(LOG1), line("!! torn: " + LOG2)],
        summary(logs=1, invalid=1, reasons="torn 1"),
    ),
    (
        "lenient_last_line_without_newline",
        "lenient",
        wire(LOG1) + LOG2.encode(),
        [SOURCE, line(LOG1), line(LOG2)],
        summary(logs=2),
    ),
    (
        "empty_message_without_its_space",
        "-",
        lf(EMPTY_MESSAGE),
        [SOURCE, line("!! bad_header: " + EMPTY_MESSAGE)],
        summary(invalid=1, reasons="bad_header 1"),
    ),
    (
        "lenient_empty_message_without_its_space",
        "lenient",
        lf(EMPTY_MESSAGE),
        [SOURCE, line(EMPTY_MESSAGE + " ")],
        summary(logs=1),
    ),
    # ---------------------------------------------------------------- encodings
    (
        "utf8_bom",
        "-",
        b"\xef\xbb\xbf" + wire(LOG1),
        [SOURCE, line(LOG1)],
        summary(logs=1),
    ),
    (
        "utf16_le_with_bom",
        "-",
        b"\xff\xfe" + (LOG1 + "\r\n").encode("utf-16-le"),
        [SOURCE, line(LOG1)],
        summary(logs=1),
    ),
    (
        "utf16_be_with_bom",
        "-",
        b"\xfe\xff" + (LOG1 + "\r\n").encode("utf-16-be"),
        [SOURCE, line(LOG1)],
        summary(logs=1),
    ),
    (
        "utf16_le_without_bom",
        "-",
        (LOG1 + "\r\n" + LOG2 + "\r\n").encode("utf-16-le"),
        [SOURCE, line(LOG1), line(LOG2)],
        summary(logs=2),
    ),
    (
        "utf16_be_without_bom",
        "-",
        (LOG1 + "\r\n").encode("utf-16-be"),
        [SOURCE, line(LOG1)],
        summary(logs=1),
    ),
    (
        "utf16_text_not_ascii",
        "-",
        b"\xff\xfe" + "café \U0001f600\r\n".encode("utf-16-le"),
        [SOURCE, line("café \U0001f600")],
        summary(raw=1),
    ),
    (
        "utf16_lone_surrogate_is_replaced",
        "-",
        b"\xff\xfe" + "a".encode("utf-16-le") + b"\x00\xd8" + "b\n".encode("utf-16-le"),
        [SOURCE, line("a�b")],
        summary(raw=1),
    ),
    (
        "utf16_odd_last_byte_is_replaced",
        "-",
        b"\xff\xfe" + "a\n".encode("utf-16-le") + b"b",
        [SOURCE, line("a"), line("�")],
        summary(raw=2),
    ),
    (
        "only_the_first_64_bytes_decide_the_encoding",
        "-",
        (LOG1 + "\n").encode("utf-16-le") + b"y" * 200 + b"\n",
        [SOURCE, line(LOG1), line("\u7979" * 100 + "\ufffd")],
        summary(logs=1, raw=1),
    ),
    (
        "utf16_cut_at_the_end_is_one_character",
        "-",
        b"\xff\xfe" + "a\n".encode("utf-16-le") + b"\x00\xd8x",
        [SOURCE, line("a"), line("\ufffd")],
        summary(raw=2),
    ),
    (
        "a_nul_in_an_ascii_line_is_not_utf16",
        "-",
        b"ab\x00cdefgh\n",
        [SOURCE, line("ab\\x00cdefgh")],
        summary(raw=1),
    ),
    (
        "utf16_session",
        "-",
        b"\xff\xfe" + (HEADER + timed(LOG1)).decode().encode("utf-16-le"),
        [SOURCE, at(T, LOG1)],
        summary(logs=1),
    ),
    # ---------------------------------------------------------------- sessions
    (
        "session_lines_keep_their_time",
        "-",
        HEADER + timed(LOG1) + timed(LOG2, T2),
        [SOURCE, at(T, LOG1), at(T2, LOG2)],
        summary(logs=2),
    ),
    (
        "session_line_without_time",
        "-",
        HEADER + lf(LOG1),
        [SOURCE, line(LOG1)],
        summary(logs=1),
    ),
    (
        "session_ignores_what_it_does_not_know",
        "-",
        HEADER + b"# a comment\n" + record("notice", "gap 3 lines lost") + timed(LOG1),
        [SOURCE, at(T, LOG1)],
        summary(logs=1),
    ),
    (
        "session_raw_record",
        "-",
        HEADER + raw(b"0000:00") + raw(b"a\rb\n", "-"),
        [SOURCE, at(T, "!! torn: 0000:00"), line("a\\x0db")],
        summary(raw=1, invalid=1, reasons="torn 1"),
    ),
    (
        "session_notices_have_their_effect",
        "-",
        HEADER
        + record("notice", "connected " + CONNECTED)
        + timed(pipeline.STALE + pipeline.LIVE)
        + record("notice", "disconnected COM6: connection lost")
        + record("notice", "waiting waiting for COM6: not available")
        + record("notice", "connected " + CONNECTED)
        + timed(log(52, 47160)),
        [
            SOURCE,
            note("connected", CONNECTED),
            at(T, "!! torn: " + pipeline.STALE),
            at(T, pipeline.LIVE),
            note("disconnected", "COM6: connection lost"),
            note("waiting", "waiting for COM6: not available"),
            note("connected", CONNECTED),
            at(T, log(52, 47160)),
        ],
        summary(logs=2, invalid=1, reasons="torn 1", reconnects=1),
    ),
    (
        "session_overflow_notice",
        "-",
        HEADER + record("notice", "overflow " + OVERFLOW) + raw(b"x" * 1024),
        [SOURCE, note("overflow", OVERFLOW), at(T, "x" * 1024)],
        summary(raw=1, overflows=1),
    ),
    (
        "session_long_line_is_not_cut",
        "-",
        HEADER + timed("y" * 1500),
        [SOURCE, at(T, "y" * 1500)],
        summary(raw=1),
    ),
    (
        "session_time_column_is_device_data",
        "-",
        HEADER + timed("10:15:02.120 x"),
        [SOURCE, at(T, "10:15:02.120 x")],
        summary(raw=1),
    ),
    (
        "session_cut_record_is_ignored",
        "-",
        HEADER + timed(LOG1) + raw(b"00").removesuffix(b"\n"),
        [SOURCE, at(T, LOG1)],
        summary(logs=1),
    ),
    (
        "lenient_session_cut_record",
        "lenient",
        HEADER + timed(LOG1) + raw(b"00").removesuffix(b"\n"),
        [SOURCE, at(T, LOG1)],
        summary(logs=1),
    ),
    (
        "session_with_utf8_bom",
        "-",
        b"\xef\xbb\xbf" + HEADER + timed(LOG1),
        [SOURCE, at(T, LOG1)],
        summary(logs=1),
    ),
    (
        "session_record_over_64_kib_is_ignored",
        "-",
        HEADER + b"# " + b"y" * 70000 + b"\n" + timed(LOG1),
        [SOURCE, at(T, LOG1)],
        summary(logs=1),
    ),
    (
        "plain_log_line_over_64_kib_is_cut_once",
        "-",
        b"x" * 70000 + b"\n" + wire(LOG1),
        [SOURCE, note("overflow", OVERFLOW), line("x" * 1024), line(LOG1)],
        summary(logs=1, raw=1, overflows=1),
    ),
    (
        "session_header_with_crlf_is_a_plain_log",
        "-",
        b"# esp-logcat session v1\r\n" + timed(LOG1),
        [SOURCE, line("# esp-logcat session v1"), line(T + " " + LOG1)],
        summary(raw=2),
    ),
]


def render() -> str:
    names = [case[0] for case in CASES]
    assert len(names) == len(set(names)), "case names must be unique"
    rows = [
        "# Generated by conformance/make_replay_cases.py: edit that file, not this one.",
        "# version: 1 (a saved file through replay)",
        f"# cases: {len(CASES)}",
        "# name\toptions\tfile_hex\toutput\tsummary",
    ]
    for name, options, data, output, text in CASES:
        rows.append("\t".join([name, options, data.hex(), " ".join(output), text]))
    return "\n".join(rows) + "\n"


def main() -> None:
    OUT.write_text(render(), encoding="ascii", newline="\n")
    print(f"{OUT}: {len(CASES)} cases")


if __name__ == "__main__":
    main()
