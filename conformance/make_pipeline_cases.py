"""Writes conformance/pipeline_cases.tsv: device bytes to what `stream` shows (PRD v1 H1).

Usage (repository root): python conformance/make_pipeline_cases.py

Splitting, classification, the native port's FIFO, continuity and the summary, together. The
wording of the notices and of the summary is part of these cases: both hosts show the same
screen. The expectations are written by hand from the spec and docs/context/hardware.md
(item 7); no host is the oracle. The result must not depend on how each `feed` is cut (whole,
byte by byte, 7 by 7). After the last step the input ends, and the tail comes out.

The native port's FIFO: while nobody reads, it keeps the first 64 bytes written. They leave
with the next write, glued to it. So a line that starts in the first 64 bytes after connecting
is cut where another header, or the ROM banner, visibly starts, and a jump right after such a
line is "missed before the connection", not lost.

TSV columns: name, steps, output, summary.
- steps, separated by spaces: connect, drop, feed:<hex>
- output, separated by spaces, in order: connect and drop as they are; line:<hex of the text on
  the screen>; note:<kind>:<hex of its text>
- summary: the text of the summary
Lines starting with '#' are comments.
"""

from pathlib import Path

HERE = Path(__file__).parent
OUT = HERE / "pipeline_cases.tsv"
FIXTURES = HERE.parent / "host" / "tests" / "fixtures"

B = chr(92)  # a backslash


def feed(data: bytes) -> str:
    return f"feed:{data.hex()}"


def line(text: str) -> str:
    return f"line:{text.encode('utf-8').hex()}"


def note(kind: str, text: str) -> str:
    return f"note:{kind}:{text.encode('utf-8').hex()}"


def log(seq: int, uptime: int, msg: str = "x", boot: int = 0) -> str:
    return f"{boot:04d}:{seq:06d} {uptime:010d} I T: {msg}"


def wire(*lines: str) -> bytes:
    return "".join(text + "\r\n" for text in lines).encode("ascii")


def summary(
    logs: int = 0,
    idf: int = 0,
    raw: int = 0,
    invalid: int = 0,
    reasons: str = "",
    replies: int = 0,
    lost: int = 0,
    missed: int = 0,
    reordered: int = 0,
    restarts: int = 0,
    uptime_back: int = 0,
    seq_back: int = 0,
    reconnects: int = 0,
    overflows: int = 0,
) -> str:
    total = logs + idf + raw + invalid + replies
    detail = f" ({reasons})" if reasons else ""
    return (
        f"{total} lines, {logs} log, {idf} esp-idf, {raw} raw, {invalid} invalid{detail}, "
        f"{replies} replies | lost {lost}, missed before connecting {missed}, "
        f"reordered {reordered}, restarts {restarts}, uptime back {uptime_back}, "
        f"seq back {seq_back}, reconnects {reconnects}, overflows {overflows}"
    )


def capture(name: str, notices: dict[int, str]) -> tuple[list[str], list[str]]:
    """A capture of the board, which has no damage: every line is shown as it is. `notices`
    come before the line of that number (from 1)."""
    data = (FIXTURES / name).read_bytes()
    output = []
    for number, text in enumerate(data.decode("ascii").replace("\r\n", "\n").split("\n")[:-1], 1):
        if number in notices:
            output.append(notices[number])
        output.append(line(text))
    return [feed(data)], output


def lost(count: int, seq: int) -> str:
    lines = "line" if count == 1 else "lines"
    return note("gap", f"{count} {lines} lost before seq {seq:06d}")


def missed(count: int, seq: int) -> str:
    return note(
        "missed",
        f"{count} lines written before the connection not received (up to seq {seq:06d})",
    )


# 2026-11-07, COM6: the 64 bytes of the FIFO glued to the first live line.
STALE = "0000:000034 0000029110 I HEARTBEAT: tick 29, capture 12566 cycle"
LIVE = "0000:000051 0000046160 I HEARTBEAT: tick 46"

BOOT = capture("boot_esp32c3_rev4.log", {})
TWO_BOOTS = capture(
    "two_boots_esp32c3.log",
    {
        89: lost(42, 74),
        91: lost(30, 106),
        152: note("restart", "device restarted (boot 0000 seq 000110 -> boot 0000 seq 000000)"),
        184: lost(42, 74),
        186: lost(30, 106),
    },
)

# (name, steps, output, summary)
CASES = [
    # ---------------------------------------------------------------- captures of the board
    ("capture_boot", *BOOT, summary(logs=1, idf=52, raw=10)),
    ("capture_two_boots", *TWO_BOOTS, summary(logs=77, idf=92, raw=20, lost=144, restarts=1)),
    # ---------------------------------------------------------------- lines and notices
    ("nothing", [], [], summary()),
    (
        "connected",
        ["connect", feed(wire(log(1, 10), log(2, 20)))],
        ["connect", line(log(1, 10)), line(log(2, 20))],
        summary(logs=2),
    ),
    (
        "kinds_of_lines",
        [feed(wire("ESP-ROM:x", "I (1) a: b", log(1, 10), "#. 7 ok", "0000:0001x"))],
        [
            line("ESP-ROM:x"),
            line("I (1) a: b"),
            line(log(1, 10)),
            line("#. 7 ok"),
            line("0000:0001x"),
        ],
        summary(logs=1, idf=1, raw=2, replies=1),
    ),
    (
        "gap_comes_before_the_line",
        [feed(wire(log(1, 10), log(3, 20)))],
        [line(log(1, 10)), lost(1, 3), line(log(3, 20))],
        summary(logs=2, lost=1),
    ),
    (
        "late_line",
        [feed(wire(log(1, 10), log(3, 20), log(2, 20)))],
        [
            line(log(1, 10)),
            lost(1, 3),
            line(log(3, 20)),
            note("reorder", "seq 000002 arrived after 000003 (not lost after all)"),
            line(log(2, 20)),
        ],
        summary(logs=3, reordered=1),
    ),
    (
        "duplicate",
        [feed(wire(log(1, 10), log(1, 10)))],
        [
            line(log(1, 10)),
            note("reorder", "seq 000001 arrived after 000001"),
            line(log(1, 10)),
        ],
        summary(logs=2, reordered=1),
    ),
    (
        "uptime_back",
        [feed(wire(log(1, 9000), log(2, 1000)))],
        [
            line(log(1, 9000)),
            note("uptime_back", "uptime went back 8000 ms at seq 000002 (corrupted line?)"),
            line(log(2, 1000)),
        ],
        summary(logs=2, uptime_back=1),
    ),
    (
        "seq_back",
        [feed(wire(log(136, 10), log(37, 20)))],
        [
            line(log(136, 10)),
            note(
                "seq_back",
                "seq went back from 000136 to 000037 with uptime going forward (corrupted line?)",
            ),
            line(log(37, 20)),
        ],
        summary(logs=2, seq_back=1),
    ),
    (
        "restart_by_boot",
        [feed(wire(log(9, 90, boot=7), log(0, 5, boot=8)))],
        [
            line(log(9, 90, boot=7)),
            note("restart", "device restarted (boot 0007 seq 000009 -> boot 0008 seq 000000)"),
            line(log(0, 5, boot=8)),
        ],
        summary(logs=2, restarts=1),
    ),
    (
        "overflow_comes_before_the_cut_line",
        [feed(b"x" * 1030 + b"\n" + wire("a"))],
        [
            note("overflow", "over 1024 bytes without a newline: line cut, rest discarded"),
            line("x" * 1024),
            line("a"),
        ],
        summary(raw=2, overflows=1),
    ),
    (
        "invalid_reasons_in_alphabetical_order",
        [feed(wire(log(1, 10).replace("I", "?", 1)) + b"\x00" + wire(log(2, 20)) + b"0000:0")],
        [
            line("!! bad_level: " + log(1, 10).replace("I", "?", 1)),
            line("!! garbage: " + B + "x00" + log(2, 20)),
            line("!! torn: 0000:0"),
        ],
        summary(invalid=3, reasons="bad_level 1, garbage 1, torn 1"),
    ),
    # ---------------------------------------------------------------- connections
    (
        "drop_gives_the_tail_first",
        [
            "connect",
            feed(wire(log(1, 10)) + b"0000:0000"),
            "drop",
            "connect",
            feed(wire(log(9, 90))),
        ],
        [
            "connect",
            line(log(1, 10)),
            line("!! torn: 0000:0000"),
            "drop",
            "connect",
            line(log(9, 90)),
        ],
        summary(logs=2, invalid=1, reasons="torn 1", reconnects=1),
    ),
    (
        "restart_while_disconnected",
        ["connect", feed(wire(log(9, 9000))), "drop", "connect", feed(wire(log(0, 30)))],
        [
            "connect",
            line(log(9, 9000)),
            "drop",
            "connect",
            note("restart", "device restarted (boot 0000 seq 000009 -> boot 0000 seq 000000)"),
            line(log(0, 30)),
        ],
        summary(logs=2, restarts=1, reconnects=1),
    ),
    # ---------------------------------------------------------------- the native port's FIFO
    (
        "stale_head_glued_to_a_live_line",
        ["connect", feed((STALE + LIVE).encode() + b"\r\n" + wire(log(52, 47160)))],
        ["connect", line("!! torn: " + STALE), line(LIVE), line(log(52, 47160))],
        summary(logs=2, invalid=1, reasons="torn 1"),
    ),
    (
        "stale_head_glued_to_the_rom_banner",
        ["connect", feed((STALE + "ESP-ROM:esp32c3").encode() + b"\r\n" + wire("Build:Feb  7"))],
        ["connect", line("!! torn: " + STALE), line("ESP-ROM:esp32c3"), line("Build:Feb  7")],
        summary(raw=2, invalid=1, reasons="torn 1"),
    ),
    (
        "a_glued_header_with_a_bad_level_is_not_a_line",
        ["connect", feed((STALE + LIVE.replace(" I ", " ? ")).encode() + b"\r\n")],
        ["connect", line(STALE + LIVE.replace(" I ", " ? "))],
        summary(logs=1),
    ),
    (
        "gap_after_the_live_tail_is_a_loss",
        ["connect", feed(b"0000:000034 0000029" + wire(log(51, 46160), log(60, 47160)))],
        [
            "connect",
            line("!! torn: 0000:000034 0000029"),
            line(log(51, 46160)),
            lost(8, 60),
            line(log(60, 47160)),
        ],
        summary(logs=2, invalid=1, reasons="torn 1", lost=8),
    ),
    (
        "whole_stale_line_then_a_jump_is_missed",
        ["connect", feed(wire(log(34, 29110), log(51, 46160)))],
        ["connect", line(log(34, 29110)), missed(16, 51), line(log(51, 46160))],
        summary(logs=2, missed=16),
    ),
    (
        "short_line_and_a_head_in_the_fifo",
        [
            "connect",
            feed(
                wire(log(34, 29110)) + b"0000:000035 0000029" + wire(log(51, 46160), log(60, 47160))
            ),
        ],
        [
            "connect",
            line(log(34, 29110)),
            line("!! torn: 0000:000035 0000029"),
            missed(16, 51),
            line(log(51, 46160)),
            lost(8, 60),
            line(log(60, 47160)),
        ],
        summary(logs=3, invalid=1, reasons="torn 1", missed=16, lost=8),
    ),
    (
        "past_the_window_nothing_is_cut",
        ["connect", feed(b"r" * 63 + b"\n" + wire(log(1, 10, "see " + log(2, 11))))],
        ["connect", line("r" * 63), line(log(1, 10, "see " + log(2, 11)))],
        summary(logs=1, raw=1),
    ),
    (
        "last_byte_of_the_window",
        ["connect", feed(b"r" * 62 + b"\n" + wire(log(1, 10, "see " + log(2, 11))))],
        [
            "connect",
            line("r" * 62),
            line("!! torn: " + log(1, 10, "see ")),
            line(log(2, 11)),
        ],
        summary(logs=1, raw=1, invalid=1, reasons="torn 1"),
    ),
    (
        "without_a_connection_nothing_is_cut",
        [feed(wire(log(1, 10, "see " + log(2, 11)), log(9, 20)))],
        [line(log(1, 10, "see " + log(2, 11))), lost(7, 9), line(log(9, 20))],
        summary(logs=2, lost=7),
    ),
    (
        "cut_again_after_a_reconnect",
        [
            "connect",
            feed(wire(log(1, 10))),
            "drop",
            "connect",
            feed((STALE + LIVE).encode() + b"\r\n"),
        ],
        [
            "connect",
            line(log(1, 10)),
            "drop",
            "connect",
            line("!! torn: " + STALE),
            line(LIVE),
        ],
        summary(logs=2, invalid=1, reasons="torn 1", reconnects=1),
    ),
]


def render() -> str:
    names = [case[0] for case in CASES]
    assert len(names) == len(set(names)), "case names must be unique"
    rows = [
        "# Generated by conformance/make_pipeline_cases.py: edit that file, not this one.",
        "# version: 1 (device bytes to what stream shows)",
        f"# cases: {len(CASES)}",
        "# name\tsteps\toutput\tsummary",
    ]
    for name, steps, output, text in CASES:
        rows.append("\t".join([name, " ".join(steps), " ".join(output), text]))
    return "\n".join(rows) + "\n"


def main() -> None:
    OUT.write_text(render(), encoding="ascii", newline="\n")
    print(f"{OUT}: {len(CASES)} cases")


if __name__ == "__main__":
    main()
