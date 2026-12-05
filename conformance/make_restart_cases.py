"""Writes conformance/restart_cases.tsv: how a restart of the device is seen (PRD rust-host RH-7).

Usage (repository root): python conformance/make_restart_cases.py

The Rust host runs these (#98); the Python host, up to v0.4.0, saw a restart only in lines of
ours and never ran them. The columns and the steps are those of make_pipeline_cases.py. The
expectations are written by hand.

A restart is told once, by whatever shows it first:
- the ROM's `rst:0x.. (REASON),boot:0x..` line, with the reason;
- the timestamp of the ESP-IDF lines going back: more than a second in a connection, at all
  after a reconnection (an EN reset drops the native USB port, and the ROM's lines are gone);
- a line of ours: boot, seq, uptime or the ROM banner (stream_cases.tsv).
The clock of the ESP-IDF lines starts before the `uptime` of ours (the bootloader counts): they
are never compared. A log that begins with a boot did not see a restart.

Known limits, kept by cases named limit_*.
"""

import importlib
import sys
from pathlib import Path

HERE = Path(__file__).parent
OUT = HERE / "restart_cases.tsv"

sys.path.insert(0, str(HERE))
pipeline = importlib.import_module("make_pipeline_cases")
capture, feed, line, log, lost, note, summary, wire = (
    pipeline.capture,
    pipeline.feed,
    pipeline.line,
    pipeline.log,
    pipeline.lost,
    pipeline.note,
    pipeline.summary,
    pipeline.wire,
)

RST = "rst:0x1 (POWERON),boot:0xc (SPI_FAST_FLASH_BOOT)"


def idf(stamp: int, msg: str = "x") -> str:
    return f"I ({stamp}) app: {msg}"


def restart(number: int, why: str) -> str:
    return note("restart", f"restart #{number} · {why}")


def back(number: int, before: int, after: int) -> str:
    return restart(number, f"timestamp went back ({before} -> {after} ms)")


def shown(*lines: str) -> list[str]:
    return [line(text) for text in lines]


UART = capture("en_reset_esp32c3_uart.log", {10: restart(1, "POWERON"), 88: lost(82, 108)})
USB_BEFORE = capture("en_reset_esp32c3_usb_before.log", {})
USB_AFTER = capture(
    "en_reset_esp32c3_usb_after.log",
    {1: restart(1, "boot 0143 seq 000990 -> boot 0144 seq 000000"), 34: lost(74, 107)},
)
TWO_BOOTS = capture(
    "two_boots_esp32c3.log",
    {
        89: lost(42, 74),
        91: lost(30, 106),
        98: restart(1, "USB_UART_CHIP_RESET"),
        184: lost(42, 74),
        186: lost(30, 106),
    },
)

# (name, steps, output, summary)
CASES = [
    # ---------------------------------------------------------------- captures of the board
    ("capture_two_boots", *TWO_BOOTS, summary(logs=77, idf=92, raw=20, lost=144, restarts=1)),
    (
        "capture_en_reset_uart",
        ["connect", *UART[0]],
        ["connect", *UART[1]],
        summary(logs=41, idf=45, raw=9, lost=82, restarts=1),
    ),
    (
        "capture_en_reset_usb",
        ["connect", *USB_BEFORE[0], "drop", "connect", *USB_AFTER[0]],
        ["connect", *USB_BEFORE[1], "drop", "connect", *USB_AFTER[1]],
        summary(logs=49, lost=74, restarts=1, reconnects=1),
    ),
    # ---------------------------------------------------------------- the ROM's line
    (
        "rom_line",
        ["connect", feed(wire(idf(9000), "ESP-ROM:x", RST, idf(24)))],
        [
            "connect",
            *shown(idf(9000), "ESP-ROM:x"),
            restart(1, "POWERON"),
            *shown(RST, idf(24)),
        ],
        summary(idf=2, raw=2, restarts=1),
    ),
    (
        "rom_line_of_the_esp32",
        [
            feed(
                wire(
                    idf(9000),
                    "ets Jul 29 2019 12:21:46",
                    "rst:0x1 (POWERON_RESET),boot:0x13 (SPI_FAST_FLASH_BOOT)",
                )
            )
        ],
        [
            *shown(idf(9000), "ets Jul 29 2019 12:21:46"),
            restart(1, "POWERON_RESET"),
            *shown("rst:0x1 (POWERON_RESET),boot:0x13 (SPI_FAST_FLASH_BOOT)"),
        ],
        summary(idf=1, raw=2, restarts=1),
    ),
    (
        "rom_line_of_the_esp32c6",
        [feed(wire(idf(9000), "rst:0x15 (USB_UART_HPSYS),boot:0x7f (SPI_FAST_FLASH_BOOT)"))],
        [
            *shown(idf(9000)),
            restart(1, "USB_UART_HPSYS"),
            *shown("rst:0x15 (USB_UART_HPSYS),boot:0x7f (SPI_FAST_FLASH_BOOT)"),
        ],
        summary(idf=1, raw=1, restarts=1),
    ),
    (
        "rom_line_and_our_lines_count_once",
        [feed(wire(log(9, 9000), "ESP-ROM:x", RST, idf(24), log(0, 5), log(1, 6)))],
        [
            *shown(log(9, 9000), "ESP-ROM:x"),
            restart(1, "POWERON"),
            *shown(RST, idf(24), log(0, 5), log(1, 6)),
        ],
        summary(logs=3, idf=1, raw=2, restarts=1),
    ),
    (
        "the_first_line_after_a_restart_shows_no_loss",
        [feed(wire(log(9, 9000), RST, log(40, 5)))],
        [line(log(9, 9000)), restart(1, "POWERON"), *shown(RST, log(40, 5))],
        summary(logs=2, raw=1, restarts=1),
    ),
    (
        "boot_loop",
        [feed(wire(idf(300), RST, idf(24), RST, RST, idf(24)))],
        [
            line(idf(300)),
            restart(1, "POWERON"),
            *shown(RST, idf(24)),
            restart(2, "POWERON"),
            line(RST),
            restart(3, "POWERON"),
            *shown(RST, idf(24)),
        ],
        summary(idf=3, raw=3, restarts=3),
    ),
    (
        "a_log_that_begins_with_a_boot",
        [feed(wire("ESP-ROM:x", RST, idf(24), log(0, 5)))],
        shown("ESP-ROM:x", RST, idf(24), log(0, 5)),
        summary(logs=1, idf=1, raw=2),
    ),
    (
        "a_damaged_line_comes_before_a_restart",
        [feed(wire(log(1, 10).replace("I", "?", 1), RST))],
        [
            line("!! bad_level: " + log(1, 10).replace("I", "?", 1)),
            restart(1, "POWERON"),
            line(RST),
        ],
        summary(raw=1, invalid=1, reasons="bad_level 1", restarts=1),
    ),
    (
        "a_reply_comes_before_a_restart",
        [feed(wire("#. 7 ok", RST))],
        [line("#. 7 ok"), restart(1, "POWERON"), line(RST)],
        summary(raw=1, replies=1, restarts=1),
    ),
    (
        "the_second_boot_of_a_log_of_rom_lines",
        [feed(wire(RST, "SPIWP:0xee", RST))],
        [*shown(RST, "SPIWP:0xee"), restart(1, "POWERON"), line(RST)],
        summary(raw=3, restarts=1),
    ),
    (
        "the_first_line_of_a_connection",
        ["connect", feed(wire("ESP-ROM:x", RST))],
        ["connect", line("ESP-ROM:x"), restart(1, "POWERON"), line(RST)],
        summary(raw=2, restarts=1),
    ),
    (
        "not_the_rom_line",
        [
            feed(
                wire(
                    idf(9000),
                    " " + RST,
                    "rst:0x1 (POWERON)",
                    "rst:0x (POWERON),boot:0xc",
                    "rst:0xg (POWERON),boot:0xc",
                    "rst:0x1 (),boot:0xc",
                    "rst:0x1 (POWERON),boot:0x",
                    "rst: 0x1",
                    idf(9001),
                )
            )
        ],
        shown(
            idf(9000),
            " " + RST,
            "rst:0x1 (POWERON)",
            "rst:0x (POWERON),boot:0xc",
            "rst:0xg (POWERON),boot:0xc",
            "rst:0x1 (),boot:0xc",
            "rst:0x1 (POWERON),boot:0x",
            "rst: 0x1",
            idf(9001),
        ),
        summary(idf=2, raw=7),
    ),
    (
        "banner_without_the_rom_line",
        [feed(wire(log(9, 400), "ESP-ROM:x", idf(24), log(0, 5)))],
        [
            *shown(log(9, 400), "ESP-ROM:x", idf(24)),
            restart(1, "boot 0000 seq 000009 -> boot 0000 seq 000000"),
            line(log(0, 5)),
        ],
        summary(logs=2, idf=1, raw=1, restarts=1),
    ),
    (
        "banner_and_a_clock_a_little_back",
        [feed(wire(idf(900), "ESP-ROM:x", "rst:damaged", idf(24)))],
        [*shown(idf(900), "ESP-ROM:x", "rst:damaged"), back(1, 900, 24), line(idf(24))],
        summary(idf=2, raw=2, restarts=1),
    ),
    (
        "only_the_first_line_after_the_banner_is_strict",
        [feed(wire(idf(20), "ESP-ROM:x", idf(24), idf(23)))],
        shown(idf(20), "ESP-ROM:x", idf(24), idf(23)),
        summary(idf=3, raw=1),
    ),
    (
        "banner_clock_and_our_lines_count_once",
        [feed(wire(idf(9000), log(9, 9000), "ESP-ROM:x", idf(24), log(0, 5)))],
        [
            *shown(idf(9000), log(9, 9000), "ESP-ROM:x"),
            back(1, 9000, 24),
            *shown(idf(24), log(0, 5)),
        ],
        summary(logs=2, idf=2, raw=1, restarts=1),
    ),
    (
        "limit_a_log_of_plain_text_begins_with_the_first_boot",
        [feed(wire("hello", RST, "hello", RST))],
        [*shown("hello", RST, "hello"), restart(1, "POWERON"), line(RST)],
        summary(raw=4, restarts=1),
    ),
    # ---------------------------------------------------------------- the clock of ESP-IDF
    (
        "idf_clock_back",
        [feed(wire(idf(5000), idf(24), idf(30)))],
        [line(idf(5000)), back(1, 5000, 24), *shown(idf(24), idf(30))],
        summary(idf=3, restarts=1),
    ),
    (
        "idf_clock_back_exactly_the_tolerance",
        [feed(wire(idf(5000), idf(4000)))],
        shown(idf(5000), idf(4000)),
        summary(idf=2),
    ),
    (
        "idf_clock_back_over_the_tolerance",
        [feed(wire(idf(5000), idf(3999)))],
        [line(idf(5000)), back(1, 5000, 3999), line(idf(3999))],
        summary(idf=2, restarts=1),
    ),
    (
        "idf_clock_wrap",
        [feed(wire(idf(0xFFFF_FFF0), idf(5)))],
        shown(idf(0xFFFF_FFF0), idf(5)),
        summary(idf=2),
    ),
    (
        "the_two_clocks_are_not_compared",
        [feed(wire(idf(2480), log(0, 27), idf(2600), log(1, 130)))],
        shown(idf(2480), log(0, 27), idf(2600), log(1, 130)),
        summary(logs=2, idf=2),
    ),
    (
        "idf_clock_and_our_lines_count_once",
        [feed(wire(log(9, 9000), idf(9100), idf(24), log(0, 5)))],
        [
            *shown(log(9, 9000), idf(9100)),
            back(1, 9100, 24),
            *shown(idf(24), log(0, 5)),
        ],
        summary(logs=2, idf=2, restarts=1),
    ),
    (
        "our_lines_and_the_idf_clock_count_once",
        [feed(wire(idf(9100), log(9, 9000), log(0, 5), idf(24)))],
        [
            *shown(idf(9100), log(9, 9000)),
            restart(1, "boot 0000 seq 000009 -> boot 0000 seq 000000"),
            *shown(log(0, 5), idf(24)),
        ],
        summary(logs=2, idf=2, restarts=1),
    ),
    (
        "limit_small_steps_back",
        [feed(wire(idf(5000), idf(4200), idf(3400)))],
        shown(idf(5000), idf(4200), idf(3400)),
        summary(idf=3),
    ),
    (
        "limit_a_restart_next_to_the_wrap",
        [feed(wire(idf(0xFFFF_FFFF - 59_999), idf(59_999)))],
        shown(idf(0xFFFF_FFFF - 59_999), idf(59_999)),
        summary(idf=2),
    ),
    (
        "limit_a_wrap_seen_late",
        [feed(wire(idf(0xFFFF_FFFF - 60_000), idf(5)))],
        [
            line(idf(0xFFFF_FFFF - 60_000)),
            back(1, 0xFFFF_FFFF - 60_000, 5),
            line(idf(5)),
        ],
        summary(idf=2, restarts=1),
    ),
    # ---------------------------------------------------------------- the port dropped
    (
        "idf_clock_back_after_a_reconnection",
        ["connect", feed(wire(idf(900))), "drop", "connect", feed(wire(idf(850)))],
        ["connect", line(idf(900)), "drop", "connect", back(1, 900, 850), line(idf(850))],
        summary(idf=2, restarts=1, reconnects=1),
    ),
    (
        "idf_clock_survives_two_drops",
        ["connect", feed(wire(idf(900))), "drop", "connect", "drop", "connect"]
        + [feed(wire(idf(850)))],
        ["connect", line(idf(900)), "drop", "connect", "drop", "connect"]
        + [back(1, 900, 850), line(idf(850))],
        summary(idf=2, restarts=1, reconnects=2),
    ),
    (
        "cable_out_and_back",
        ["connect", feed(wire(idf(900))), "drop", "connect", feed(wire(idf(9000), idf(8999)))],
        ["connect", line(idf(900)), "drop", "connect", *shown(idf(9000), idf(8999))],
        summary(idf=3, reconnects=1),
    ),
    (
        "idf_clock_wrap_after_a_reconnection",
        ["connect", feed(wire(idf(0xFFFF_FFF0))), "drop", "connect", feed(wire(idf(5)))],
        ["connect", line(idf(0xFFFF_FFF0)), "drop", "connect", line(idf(5))],
        summary(idf=2, reconnects=1),
    ),
    (
        "a_drop_alone",
        ["connect", feed(wire(idf(900))), "drop", "connect", feed(wire("text"))],
        ["connect", line(idf(900)), "drop", "connect", line("text")],
        summary(idf=1, raw=1, reconnects=1),
    ),
    (
        "boot_loop_across_a_drop",
        ["connect", feed(wire(RST)), "drop", "connect", feed(wire(RST))],
        [
            "connect",
            restart(1, "POWERON"),
            line(RST),
            "drop",
            "connect",
            restart(2, "POWERON"),
            line(RST),
        ],
        summary(raw=2, restarts=2, reconnects=1),
    ),
    (
        "rom_line_without_its_newline",
        ["connect", feed(wire(idf(9000)) + b"rst:0x1 (POWERON),boot:0xc"), "drop"],
        [
            "connect",
            line(idf(9000)),
            restart(1, "POWERON"),
            line("rst:0x1 (POWERON),boot:0xc"),
            "drop",
        ],
        summary(idf=1, raw=1, restarts=1),
    ),
    (
        "stale_head_glued_to_the_banner_of_a_restart",
        ["connect", feed(wire(log(9, 9000))), "drop", "connect"]
        + [feed(wire(pipeline.STALE + "ESP-ROM:x", RST, log(0, 5)))],
        ["connect", line(log(9, 9000)), "drop", "connect"]
        + [line("!! torn: " + pipeline.STALE), line("ESP-ROM:x"), restart(1, "POWERON")]
        + shown(RST, log(0, 5)),
        summary(logs=2, raw=2, invalid=1, reasons="torn 1", restarts=1, reconnects=1),
    ),
    (
        "rom_line_cut_by_the_fifo",
        ["connect", feed(wire(log(9, 9000))), "drop", "connect"]
        + [feed(b"rst:0x15 (USB_" + wire(log(0, 5)))],
        ["connect", line(log(9, 9000)), "drop", "connect"]
        + [line("rst:0x15 (USB_")]
        + [restart(1, "boot 0000 seq 000009 -> boot 0000 seq 000000"), line(log(0, 5))],
        summary(logs=2, raw=1, restarts=1, reconnects=1),
    ),
    (
        "our_lines_then_the_idf_clock_after_a_reconnection",
        ["connect", feed(wire(idf(9100), log(9, 9000))), "drop", "connect"]
        + [feed(wire(log(0, 5), idf(24)))],
        ["connect", *shown(idf(9100), log(9, 9000)), "drop", "connect"]
        + [restart(1, "boot 0000 seq 000009 -> boot 0000 seq 000000")]
        + shown(log(0, 5), idf(24)),
        summary(logs=2, idf=2, restarts=1, reconnects=1),
    ),
    (
        "limit_two_restarts_before_a_line_of_ours",
        ["connect", feed(wire(log(9, 9000), RST, idf(24))), "drop", "connect"]
        + [feed(wire(log(0, 30)))],
        ["connect", line(log(9, 9000)), restart(1, "POWERON"), *shown(RST, idf(24))]
        + ["drop", "connect", line(log(0, 30))],
        summary(logs=2, idf=1, raw=1, restarts=1, reconnects=1),
    ),
    # ---------------------------------------------------------------- lines of ours
    (
        "restart_by_boot",
        [feed(wire(log(9, 90, boot=7), log(0, 5, boot=8)))],
        [
            line(log(9, 90, boot=7)),
            restart(1, "boot 0007 seq 000009 -> boot 0008 seq 000000"),
            line(log(0, 5, boot=8)),
        ],
        summary(logs=2, restarts=1),
    ),
    (
        "restart_while_disconnected",
        ["connect", feed(wire(log(9, 9000))), "drop", "connect", feed(wire(log(0, 30)))],
        [
            "connect",
            line(log(9, 9000)),
            "drop",
            "connect",
            restart(1, "boot 0000 seq 000009 -> boot 0000 seq 000000"),
            line(log(0, 30)),
        ],
        summary(logs=2, restarts=1, reconnects=1),
    ),
    (
        "rom_line_after_a_reconnection",
        ["connect", feed(wire(log(9, 9000))), "drop", "connect", feed(wire(RST, log(0, 30)))],
        [
            "connect",
            line(log(9, 9000)),
            "drop",
            "connect",
            restart(1, "POWERON"),
            *shown(RST, log(0, 30)),
        ],
        summary(logs=2, raw=1, restarts=1, reconnects=1),
    ),
]


def render() -> str:
    names = [case[0] for case in CASES]
    assert len(names) == len(set(names)), "case names must be unique"
    rows = [
        "# Generated by conformance/make_restart_cases.py: edit that file, not this one.",
        "# version: 1 (restarts, run by the Rust host only)",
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
