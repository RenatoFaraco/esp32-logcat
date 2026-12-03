"""Writes conformance/session_cases.tsv: the records of a session file (wire-format 4).

Usage (repository root): python conformance/make_session_cases.py

A session saved by one host is replayed by another, so both directions are shared. The
expectations are written by hand from the spec; no host is the oracle.

TSV columns: name, kind, record_hex, expected...
- line:    a device line and its record, both ways. stamp (or "-"), bytes_hex
- notice:  a transport notice and its record, both ways. stamp, notice kind, text_hex (UTF-8)
- notice_written: writing only (the text changes on the way). stamp, notice kind, text_hex
- read_line: reading only. stamp (or "-"), bytes_hex
- ignored: reading only: the record gives nothing
- session / plain: the first record of a file, and whether it makes the file a session
All but the last kind are records of a session, after its header.
Lines starting with '#' are comments.
"""

from pathlib import Path

OUT = Path(__file__).with_name("session_cases.tsv")
T = "2026-11-08T10:15:02.120"
LOG = b"0000:000001 0000000001 I APP: x\n"


def hexed(data: bytes) -> str:
    return data.hex()


def timed(data: bytes, stamp: str = T) -> bytes:
    return stamp.encode() + b" " + data


def raw(data: bytes, stamp: str = T) -> bytes:
    return f"# {stamp} raw {data.hex()}\n".encode()


def notice(kind: str, text: str, stamp: str = T) -> bytes:
    return f"# {stamp} notice {kind} {text}\n".encode()


E_ACUTE = chr(0xE9)

# (name, kind, record bytes, expected columns)
CASES = [
    # ---------------------------------------------------------------- device lines
    ("line_valid", "line", timed(LOG), (T, hexed(LOG))),
    ("line_raw_text", "line", timed(b"ESP-ROM:x\n"), (T, hexed(b"ESP-ROM:x\n"))),
    ("line_not_ascii", "line", timed(b"\xff\x00\x7f\n"), (T, hexed(b"\xff\x00\x7f\n"))),
    ("line_empty", "line", timed(b"\n"), (T, hexed(b"\n"))),
    ("line_starting_with_hash", "line", timed(b"#. 7 ok\n"), (T, hexed(b"#. 7 ok\n"))),
    ("line_torn", "line", raw(b"0000:00"), (T, hexed(b"0000:00"))),
    ("line_with_cr", "line", raw(b"a\rb\n"), (T, hexed(b"a\rb\n"))),
    ("line_time_unknown", "line", raw(LOG, "-"), ("-", hexed(LOG))),
    (
        "line_leap_day",
        "line",
        timed(LOG, "2028-02-29T23:59:59.999"),
        ("2028-02-29T23:59:59.999", hexed(LOG)),
    ),
    # ---------------------------------------------------------------- transport notices
    (
        "notice_connected",
        "notice",
        notice("connected", "connected to COM6"),
        (T, "connected", hexed(b"connected to COM6")),
    ),
    (
        "notice_disconnected",
        "notice",
        notice("disconnected", "lost"),
        (T, "disconnected", hexed(b"lost")),
    ),
    (
        "notice_waiting",
        "notice",
        notice("waiting", "waiting for COM6"),
        (T, "waiting", hexed(b"waiting for COM6")),
    ),
    (
        "notice_overflow",
        "notice",
        notice("overflow", "line cut"),
        (T, "overflow", hexed(b"line cut")),
    ),
    (
        "notice_text_in_utf8",
        "notice",
        notice("waiting", "n" + E_ACUTE),
        (T, "waiting", hexed(("n" + E_ACUTE).encode("utf-8"))),
    ),
    (
        "notice_line_breaks_become_spaces",
        "notice_written",
        notice("waiting", "a  b c"),
        (T, "waiting", hexed(b"a\r\nb\nc")),
    ),
    # ---------------------------------------------------------------- damaged or unknown
    ("comment", "ignored", b"# a comment\n", ()),
    ("header_again", "ignored", b"# esp-logcat session v1\n", ()),
    ("future_record", "ignored", f"# {T} future_record x\n".encode(), ()),
    ("notice_kind_unknown", "ignored", notice("no_such_kind", "x"), ()),
    ("notice_kind_computed", "ignored", notice("gap", "3 lines lost"), ()),
    ("raw_not_hex", "ignored", f"# {T} raw zz\n".encode(), ()),
    ("raw_odd_hex", "ignored", f"# {T} raw 303\n".encode(), ()),
    ("raw_uppercase_hex", "ignored", f"# {T} raw 4A\n".encode(), ()),
    ("raw_hex_with_spaces", "ignored", f"# {T} raw 30 30\n".encode(), ()),
    ("raw_time_short_fields", "ignored", raw(LOG, "2026-1-8T1:2:3.1"), ()),
    ("raw_time_six_digits", "ignored", raw(LOG, T + "000"), ()),
    ("raw_time_garbage", "ignored", raw(LOG, "garbage"), ()),
    ("notice_time_unknown", "ignored", notice("connected", "x", "-"), ()),
    ("notice_time_garbage", "ignored", notice("connected", "x", "garbage"), ()),
    # The program stopped in the middle of writing it.
    ("raw_without_newline", "ignored", raw(b"0000").removesuffix(b"\n"), ()),
    # Cut after an even number of digits: it would pass for a shorter line.
    ("raw_cut_in_its_hex", "ignored", raw(b"0000:000001")[:-3], ()),
    ("notice_without_newline", "ignored", notice("connected", "x").removesuffix(b"\n"), ()),
    # ---------------------------------------------------------------- lines without a valid time
    ("no_time", "read_line", LOG, ("-", hexed(LOG))),
    (
        "time_of_day_only",
        "read_line",
        b"10:15:02.120 ESP-ROM:x\n",
        ("-", hexed(b"10:15:02.120 ESP-ROM:x\n")),
    ),
    ("time_without_space", "read_line", T.encode() + b"x\n", ("-", hexed(T.encode() + b"x\n"))),
    ("date_invalid", "read_line", timed(LOG, "2026-02-30T10:15:02.120"), ("-", hexed(LOG))),
    ("not_a_leap_day", "read_line", timed(LOG, "2027-02-29T10:15:02.120"), ("-", hexed(LOG))),
    ("hour_invalid", "read_line", timed(LOG, "2026-11-08T24:15:02.120"), ("-", hexed(LOG))),
    ("year_zero", "read_line", timed(LOG, "0000-11-08T10:15:02.120"), ("-", hexed(LOG))),
    # ---------------------------------------------------------------- is the file a session?
    ("header", "session", b"# esp-logcat session v1\n", ()),
    ("header_crlf", "plain", b"# esp-logcat session v1\r\n", ()),
    ("header_other_version", "plain", b"# esp-logcat session v2\n", ()),
    ("header_trailing_space", "plain", b"# esp-logcat session v1 \n", ()),
    ("header_without_newline", "plain", b"# esp-logcat session v1", ()),
    ("device_line_first", "plain", LOG, ()),
    ("empty_file", "plain", b"", ()),
]


def render() -> str:
    names = [case[0] for case in CASES]
    assert len(names) == len(set(names)), "case names must be unique"
    rows = [
        "# Generated by conformance/make_session_cases.py: edit that file, not this one.",
        "# version: 1 (session file, wire-format section 4)",
        f"# cases: {len(CASES)}",
        "# name\tkind\trecord_hex\t<expected per kind, see make_session_cases.py>",
    ]
    for name, kind, record, expected in CASES:
        rows.append("\t".join([name, kind, record.hex(), *expected]))
    return "\n".join(rows) + "\n"


def main() -> None:
    OUT.write_text(render(), encoding="ascii", newline="\n")
    print(f"{OUT}: {len(CASES)} cases")


if __name__ == "__main__":
    main()
