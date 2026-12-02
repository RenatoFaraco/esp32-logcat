"""Writes conformance/frame_cases.tsv: device bytes to lines and dump blocks (wire-format 3).

Usage (repository root): python conformance/make_frame_cases.py

A block is read by byte count and never searched for markers; everything else is split at
newlines. The expectations are written by hand from the spec; no host is the oracle. A runner
must get the same result however each `feed` is cut (whole, byte by byte, 7 by 7).

TSV columns: name, pending, operations, output.
- pending: ids of the requests waiting for a reply, separated by commas (may be empty)
- operations, separated by spaces: feed:<hex>, cancel (give up on the block in progress),
  flush (the connection dropped)
- output, separated by spaces, in order:
    line:<hex>
    block:<id>:<name>:<size>:<content hex>:<crc32 of the #END, 8 hex digits, or ->:<state>
  state: ok, crc (the CRC does not match), no_end (no #END after the content), lost (the
  connection dropped inside the block)
Lines starting with '#' are comments.
"""

import zlib
from pathlib import Path

OUT = Path(__file__).with_name("frame_cases.tsv")

LOG = b"0000:000001 0000000010 I T: live\n"
OK = b"#. 4 ok\n"
# Flash content: a good line, a torn one closed with DEL, erased flash, a NUL, no newline.
CONTENT = (
    b"0042:000001 0000000010 I APP: ok\n"
    b"0042:000002 0000000011 W APP: cut\x7f\n" + b"\xff" * 4 + b"\x00" + b"x" * 40
)


def crc(content: bytes) -> str:
    return f"{zlib.crc32(content):08x}"


def wire(content: bytes, ident: str = "4", name: str = "ram", end: str | None = None) -> bytes:
    closing = crc(content) if end is None else end
    return (
        f"#BEGIN {ident} {name} {len(content)}\n".encode()
        + content
        + f"#END {ident} {closing}\n".encode()
    )


def feed(data: bytes) -> str:
    return f"feed:{data.hex()}"


def line(data: bytes) -> str:
    return f"line:{data.hex()}"


def block(
    content: bytes, state: str = "ok", size: int | None = None, name: str = "ram", end: str = ""
) -> str:
    closing = end or crc(content)
    total = len(content) if size is None else size
    return f"block:4:{name}:{total}:{content.hex()}:{closing}:{state}"


SHORT = b"0042:000001 0000000010 I APP: ok\n"
TIMEOUT = b"#! 4 timeout host not reading\n"

# (name, pending, operations, output)
CASES = [
    # ---------------------------------------------------------------- lines
    ("lines", "", [feed(b"a\nb\n"), "flush"], [line(b"a\n"), line(b"b\n")]),
    ("tail_without_newline", "", [feed(b"a\nb"), "flush"], [line(b"a\n"), line(b"b")]),
    ("crlf_becomes_lf", "", [feed(b"a\r\nb\r\n"), "flush"], [line(b"a\n"), line(b"b\n")]),
    ("lone_cr_is_kept", "", [feed(b"a\rb\n\r\r\n"), "flush"], [line(b"a\rb\n"), line(b"\r\n")]),
    ("line_of_1024_bytes", "", [feed(b"x" * 1024 + b"\n"), "flush"], [line(b"x" * 1024 + b"\n")]),
    (
        "line_over_1024_bytes_is_cut",
        "",
        [feed(b"x" * 1030 + b"\na\n"), "flush"],
        [line(b"x" * 1024), line(b"a\n")],
    ),
    (
        "cr_of_a_crlf_does_not_count",
        "",
        [feed(b"x" * 1024 + b"\r\n"), "flush"],
        [line(b"x" * 1024 + b"\n")],
    ),
    (
        "line_of_1025_bytes_is_cut",
        "",
        [feed(b"x" * 1025 + b"\na\n"), "flush"],
        [line(b"x" * 1024), line(b"a\n")],
    ),
    # ---------------------------------------------------------------- blocks
    (
        "block_between_lines",
        "4",
        [feed(LOG + wire(CONTENT) + OK + LOG), "flush"],
        [line(LOG), block(CONTENT), line(OK), line(LOG)],
    ),
    ("content_is_never_rewritten", "4", [feed(wire(b"a\r\nb\n\n\rc"))], [block(b"a\r\nb\n\n\rc")]),
    ("empty_block", "4", [feed(wire(b"") + OK)], [block(b""), line(OK)]),
    (
        "content_with_an_end_marker_inside",
        "4",
        [feed(wire(b"#END 4 00000000\nmore\n"))],
        [block(b"#END 4 00000000\nmore\n")],
    ),
    (
        "content_with_a_terminator_inside",
        "4",
        [feed(wire(b"#! 4 failed x\n#. 4 ok\n"))],
        [block(b"#! 4 failed x\n#. 4 ok\n")],
    ),
    (
        "two_blocks_one_terminator",
        "4",
        [feed(wire(b"one\n", name="log_000.txt") + wire(b"two\n", name="log_001.txt") + OK)],
        [block(b"one\n", name="log_000.txt"), block(b"two\n", name="log_001.txt"), line(OK)],
    ),
    (
        "uppercase_crc",
        "4",
        [feed(wire(CONTENT, end=crc(CONTENT).upper()))],
        [block(CONTENT)],
    ),
    ("end_with_crlf", "4", [feed(wire(b"x")[:-1] + b"\r\n")], [block(b"x")]),
    (
        "wrong_crc",
        "4",
        [feed(wire(b"x", end="12345678") + OK)],
        [block(b"x", "crc", end="12345678"), line(OK)],
    ),
    # ---------------------------------------------------------------- not a block
    (
        "begin_for_nobody",
        "4",
        [feed(wire(b"a\nb\n", ident="9"))],
        [
            line(b"#BEGIN 9 ram 4\n"),
            line(b"a\n"),
            line(b"b\n"),
            line(f"#END 9 {crc(b'a' + bytes([10]) + b'b' + bytes([10]))}\n".encode()),
        ],
    ),
    ("torn_begin", "4", [feed(b"#BEGIN 4 ram 4"), "flush"], [line(b"#BEGIN 4 ram 4")]),
    (
        "size_one_over_16_mib",
        "4",
        [feed(b"#BEGIN 4 ram 16777217\n" + LOG)],
        [line(b"#BEGIN 4 ram 16777217\n"), line(LOG)],
    ),
    (
        "size_of_16_mib",
        "4",
        [feed(b"#BEGIN 4 ram 16777216\nabc"), "flush"],
        [block(b"abc", "lost", size=16777216, end="-")],
    ),
    (
        "size_over_16_mib",
        "4",
        [feed(b"#BEGIN 4 ram 4294967295\n" + LOG)],
        [line(b"#BEGIN 4 ram 4294967295\n"), line(LOG)],
    ),
    # ---------------------------------------------------------------- damaged blocks
    (
        "device_gave_up_inside",
        "4",
        [feed(f"#BEGIN 4 ram {len(SHORT) + 10}\n".encode() + SHORT + TIMEOUT + LOG)],
        [
            block(SHORT + TIMEOUT[:10], "no_end", end="-"),
            line(TIMEOUT[10:]),
            line(LOG),
        ],
    ),
    (
        "end_of_another_id",
        "4",
        [feed(b"#BEGIN 4 ram 1\nx#END 5 8cdc1683\n" + LOG)],
        [block(b"x", "no_end", end="-"), line(b"#END 5 8cdc1683\n"), line(LOG)],
    ),
    (
        "end_line_never_ends",
        "4",
        [feed(b"#BEGIN 4 ram 1\nx" + b"y" * 100), "flush"],
        [block(b"x", "no_end", end="-"), line(b"y" * 100)],
    ),
    (
        "connection_lost_inside",
        "4",
        [feed(b"#BEGIN 4 ram 100\nabc"), "flush", feed(LOG)],
        [block(b"abc", "lost", size=100, end="-"), line(LOG)],
    ),
    # The line after a lost block is ordinary: it may open the next one, however long it is.
    (
        "next_block_after_a_lost_one",
        "4",
        [feed(b"#BEGIN 4 ram 1\nx" + wire(b"two\n", name="log_001.txt") + OK)],
        [block(b"x", "no_end", end="-"), block(b"two\n", name="log_001.txt"), line(OK)],
    ),
    (
        "next_block_with_a_long_name_after_a_lost_one",
        "4",
        [feed(b"#BEGIN 4 ram 1\nx" + wire(b"two\n", name="n" * 64) + OK)],
        [block(b"x", "no_end", end="-"), block(b"two\n", name="n" * 64), line(OK)],
    ),
    (
        "connection_lost_in_the_end_line",
        "4",
        [feed(b"#BEGIN 4 ram 1\nx" + b"y" * 50), "flush", feed(LOG)],
        [block(b"x", "lost", end="-"), line(b"y" * 50), line(LOG)],
    ),
    # ---------------------------------------------------------------- giving up on a block
    (
        "cancel_drops_the_rest_and_its_end",
        "4",
        [feed(b"#BEGIN 4 ram 10\n0000:"), "cancel", feed(b"00000#END 4 00000000\n" + LOG)],
        [line(LOG)],
    ),
    (
        "cancel_keeps_a_line_that_is_not_the_end",
        "4",
        [feed(b"#BEGIN 4 ram 3\nab"), "cancel", feed(b"c" + LOG)],
        [line(LOG)],
    ),
    (
        "next_block_with_a_long_name_after_a_cancel",
        "4",
        [feed(b"#BEGIN 4 ram 3\nab"), "cancel", feed(b"c" + wire(b"two\n", name="n" * 64))],
        [block(b"two\n", name="n" * 64)],
    ),
    (
        "cancel_in_the_end_line",
        "4",
        [feed(b"#BEGIN 4 ram 1\nx#END 4 00"), "cancel", feed(b"000000\n" + LOG)],
        [line(LOG)],
    ),
    ("cancel_without_a_block", "4", ["cancel", feed(LOG)], [line(LOG)]),
    (
        "connection_lost_after_a_cancel",
        "4",
        [feed(b"#BEGIN 4 ram 100\nabc"), "cancel", feed(b"def"), "flush", feed(LOG)],
        [line(LOG)],
    ),
]


def render() -> str:
    names = [case[0] for case in CASES]
    assert len(names) == len(set(names)), "case names must be unique"
    rows = [
        "# Generated by conformance/make_frame_cases.py: edit that file, not this one.",
        "# version: 1 (lines and dump blocks, wire-format section 3)",
        f"# cases: {len(CASES)}",
        "# name\tpending\toperations\toutput",
    ]
    for name, pending, operations, output in CASES:
        rows.append("\t".join([name, pending, " ".join(operations), " ".join(output)]))
    return "\n".join(rows) + "\n"


def main() -> None:
    OUT.write_text(render(), encoding="ascii", newline="\n")
    print(f"{OUT}: {len(CASES)} cases")


if __name__ == "__main__":
    main()
