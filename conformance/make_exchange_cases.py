"""Writes conformance/exchange_cases.tsv: console requests and their replies (wire-format 2-3,
ADR-012 sections 1 and 6), as `esp-logcat shell` prints them.

Usage (repository root): python conformance/make_exchange_cases.py

The device bytes go through the pipeline with the framer (dump blocks read by byte count), and
the exchange matches the replies to the requests. What is checked is what the shell prints for
each reply that ends, in order: its lines on stdout and stderr (without colors), the JSON of
`--json` (byte for byte: the spacing of Python's json.dumps, non-ASCII as \\uXXXX), and the exit
code. The expectations are written by hand; no host is the oracle. The glue of the shell
around the exchange (a block's bytes extending its time) is tested by each host on its own.

The request ids start at 7 and go up. The clock starts at 0 and only moves with `at`. The reply
timeout is 2 s, the restart timeout 10 s. A case ends with whole lines: what the input leaves
at its end is not part of the exchange.

TSV columns: name, hosts, steps, output.
- hosts: both, or rust (what only the Rust host does; "both" cases were also run against
  the Python host until v0.4.0, ADR-014)
- steps, separated by spaces:
    at:<ms>              the clock
    connect, drop        the port opened, the port was lost
    send:<hex>           a request (the command without its id)
    feed:<hex>           device bytes
    expire               the requests whose time is up end
- output, separated by spaces, in order:
    raw:<hex>            a reply line out of context, as the prompt and a pipe show it (one
                         command, or --json, shows no log)
    out:<hex>, err:<hex> a printed line of a reply that ended
    json:<hex>           its JSON
    code:<n>             its exit code; closes the reply
Lines starting with '#' are comments.
"""

import json
import zlib
from pathlib import Path

OUT = Path(__file__).with_name("exchange_cases.tsv")

B = chr(92)  # a backslash


def at(ms: int) -> str:
    return f"at:{ms}"


def send(command: str) -> str:
    return f"send:{command.encode('ascii').hex()}"


def feed(data: bytes) -> str:
    return f"feed:{data.hex()}"


def raw(text: str) -> str:
    return f"raw:{text.encode('utf-8').hex()}"


def out(text: str) -> str:
    return f"out:{text.encode('utf-8').hex()}"


def err(text: str) -> str:
    return f"err:{text.encode('utf-8').hex()}"


def reply(fields: dict, code: int, *lines: str) -> list[str]:
    """The printed lines of a reply, then its JSON and its exit code."""
    return [*lines, f"json:{json.dumps(fields).encode('ascii').hex()}", f"code:{code}"]


def log(seq: int, uptime: int, msg: str = "x", boot: int = 0, tag: str = "T") -> str:
    return f"{boot:04d}:{seq:06d} {uptime:010d} I {tag}: {msg}"


def wire(*lines: str) -> bytes:
    return "".join(text + "\n" for text in lines).encode("ascii")


def crc(content: bytes) -> str:
    return f"{zlib.crc32(content):08x}"


def block(ident: int, name: str, content: bytes, end: str | None = None) -> bytes:
    closing = crc(content) if end is None else end
    return (
        f"#BEGIN {ident} {name} {len(content)}\n".encode()
        + content
        + f"#END {ident} {closing}\n".encode()
    )


FILE_0 = wire(log(1, 10, "boot", boot=42, tag="APP"), log(2, 11, "ready", boot=42, tag="APP"))
FILE_1 = wire(log(3, 12, "cut", boot=42, tag="APP"))[:-1] + b"\x7f\n" + b"\xff\xff"
TAIL = wire(log(5, 50), log(6, 60, "last"))
ROM = "ESP-ROM:esp32c3-api1-20210207"
RST = "rst:0x15 (USB_UART_CHIP_RESET),boot:0xc (SPI_FAST_FLASH_BOOT)"

# (name, hosts, steps, output)
CASES = [
    # ---------------------------------------------------------------- data, ok, errors
    (
        "info_fields_aligned",
        "both",
        [
            "connect",
            at(10),
            send("info"),
            at(60),
            feed(wire("#> 7 fw=1.2.0 chip=esp32c3", "#> 7 uptime_ms=120", "#. 7 ok")),
        ],
        reply(
            {
                "id": 7,
                "command": "info",
                "ok": True,
                "fields": {"fw": "1.2.0", "chip": "esp32c3", "uptime_ms": 120},
                "elapsed_ms": 50,
            },
            0,
            out("fw         1.2.0"),
            out("chip       esp32c3"),
            out("uptime_ms  120"),
        ),
    ),
    (
        "a_key_twice_is_a_list",
        "both",
        [
            "connect",
            at(10),
            send("stats"),
            at(30),
            feed(wire("#> 7 sink=usb drops=0", "#> 7 sink=flash drops=3", "#. 7 ok")),
        ],
        reply(
            {
                "id": 7,
                "command": "stats",
                "ok": True,
                "fields": {"sink": ["usb", "flash"], "drops": [0, 3]},
                "elapsed_ms": 20,
            },
            0,
            out("sink   usb"),
            out("drops  0"),
            out("sink   flash"),
            out("drops  3"),
        ),
    ),
    (
        "ok_alone",
        "both",
        ["connect", at(10), send("log sync"), at(30), feed(wire("#. 7 ok"))],
        reply(
            {"id": 7, "command": "log sync", "ok": True, "elapsed_ms": 20},
            0,
            out("ok"),
        ),
    ),
    (
        "error_with_text",
        "both",
        [
            "connect",
            at(10),
            send("log level APP Q"),
            at(25),
            feed(wire("#! 7 bad_level unknown level Q")),
        ],
        reply(
            {
                "id": 7,
                "command": "log level APP Q",
                "ok": False,
                "code": "bad_level",
                "text": "unknown level Q",
                "elapsed_ms": 15,
            },
            1,
            err("error: bad_level: unknown level Q"),
        ),
    ),
    (
        # wire-format 2.2: the text may have inner and final spaces; they are kept.
        "error_text_with_final_spaces",
        "both",
        ["connect", at(10), send("log sync"), feed(wire("#! 7 busy try  later  "))],
        reply(
            {
                "id": 7,
                "command": "log sync",
                "ok": False,
                "code": "busy",
                "text": "try  later  ",
                "elapsed_ms": 0,
            },
            1,
            err("error: busy: try  later  "),
        ),
    ),
    (
        "error_without_text",
        "both",
        ["connect", at(10), send("log dump"), at(12), feed(wire("#! 7 busy"))],
        reply(
            {
                "id": 7,
                "command": "log dump",
                "ok": False,
                "blocks": [],
                "code": "busy",
                "elapsed_ms": 2,
            },
            1,
            err("error: busy"),
        ),
    ),
    (
        "two_requests_one_after_the_other",
        "both",
        [
            "connect",
            at(10),
            send("log sync"),
            feed(wire("#. 7 ok")),
            at(20),
            send("info"),
            at(40),
            feed(wire("#> 8 fw=1", "#. 8 ok")),
        ],
        [
            *reply({"id": 7, "command": "log sync", "ok": True, "elapsed_ms": 0}, 0, out("ok")),
            *reply(
                {
                    "id": 8,
                    "command": "info",
                    "ok": True,
                    "fields": {"fw": 1},
                    "elapsed_ms": 20,
                },
                0,
                out("fw  1"),
            ),
        ],
    ),
    # ---------------------------------------------------------------- out of context
    (
        "a_reply_nobody_asked_for_is_raw",
        "both",
        [
            "connect",
            at(10),
            send("info"),
            feed(wire("#. 42 ok", "#> 8 a=1", "#. 7 ok")),
        ],
        [
            raw("#. 42 ok"),
            raw("#> 8 a=1"),
            *reply({"id": 7, "command": "info", "ok": True, "elapsed_ms": 0}, 0, out("ok")),
        ],
    ),
    (
        "the_first_line_is_old_when_the_request_is_older_than_the_connection",
        "both",
        [at(10), send("info"), at(20), "connect", feed(wire("#. 7 ok")), at(2010), "expire"],
        [
            raw("#. 7 ok"),
            *reply(
                {
                    "id": 7,
                    "command": "info",
                    "ok": False,
                    "error": "no reply in 2 s",
                    "elapsed_ms": 2000,
                },
                1,
                err("error: no reply in 2 s"),
            ),
        ],
    ),
    (
        "a_marker_outside_a_block_is_raw",
        "both",
        [
            "connect",
            at(10),
            send("info"),
            feed(wire("#END 7 00000000", "#. 7 ok")),
        ],
        [
            raw("#END 7 00000000"),
            *reply({"id": 7, "command": "info", "ok": True, "elapsed_ms": 0}, 0, out("ok")),
        ],
    ),
    # ---------------------------------------------------------------- time
    (
        "no_reply_in_time",
        "both",
        ["connect", at(10), send("info"), at(2009), "expire", at(2010), "expire"],
        reply(
            {
                "id": 7,
                "command": "info",
                "ok": False,
                "error": "no reply in 2 s",
                "elapsed_ms": 2000,
            },
            1,
            err("error: no reply in 2 s"),
        ),
    ),
    (
        "data_without_its_end_is_not_a_reply",
        "both",
        ["connect", at(10), send("info"), feed(wire("#> 7 fw=1")), at(2010), "expire"],
        reply(
            {
                "id": 7,
                "command": "info",
                "ok": False,
                "fields": {"fw": 1},
                "error": "no reply in 2 s",
                "elapsed_ms": 2000,
            },
            1,
            out("fw  1"),
            err("error: no reply in 2 s"),
        ),
    ),
    # ---------------------------------------------------------------- restarts
    (
        "reboot_is_done_when_the_port_drops",
        "both",
        ["connect", at(10), send("reboot"), at(20), feed(wire("#. 7 ok")), at(150), "drop"],
        reply(
            {"id": 7, "command": "reboot", "ok": True, "restarted": True, "elapsed_ms": 140},
            0,
            out("ok: the device restarted"),
        ),
    ),
    (
        "reboot_without_its_ok_still_counts",
        "both",
        ["connect", at(10), send("reboot"), at(150), "drop"],
        reply(
            {"id": 7, "command": "reboot", "ok": True, "restarted": True, "elapsed_ms": 140},
            0,
            out("ok: the device restarted"),
        ),
    ),
    (
        "reboot_seen_by_the_rom_banner_counts_once",
        "both",
        [
            "connect",
            feed(wire(log(5, 500))),
            at(10),
            send("reboot"),
            at(20),
            feed(wire("#. 7 ok")),
            at(120),
            feed(wire(ROM, RST)),
            at(900),
            send("info"),
            feed(wire(log(1, 300, boot=1))),
            at(950),
            feed(wire("#. 8 ok")),
        ],
        [
            *reply(
                {"id": 7, "command": "reboot", "ok": True, "restarted": True, "elapsed_ms": 110},
                0,
                out("ok: the device restarted"),
            ),
            *reply({"id": 8, "command": "info", "ok": True, "elapsed_ms": 50}, 0, out("ok")),
        ],
    ),
    (
        "reboot_acknowledged_and_no_restart",
        "both",
        ["connect", at(10), send("reboot"), at(20), feed(wire("#. 7 ok")), at(10019), "expire"]
        + [at(10020), "expire"],
        reply(
            {
                "id": 7,
                "command": "reboot",
                "ok": False,
                "restarted": False,
                "error": "no restart seen in 10 s",
                "elapsed_ms": 10010,
            },
            1,
            err("error: no restart seen in 10 s"),
        ),
    ),
    (
        "a_restart_loses_the_reply_of_another_command",
        "both",
        ["connect", at(10), send("info"), at(50), feed(wire(ROM))],
        reply(
            {
                "id": 7,
                "command": "info",
                "ok": False,
                "error": "no reply: the device restarted",
                "elapsed_ms": 40,
            },
            1,
            err("error: no reply: the device restarted"),
        ),
    ),
    (
        "a_restart_seen_in_the_log",
        "both",
        [
            "connect",
            feed(wire(log(5, 500), log(6, 600))),
            at(10),
            send("stats"),
            at(70),
            feed(wire(log(1, 20, boot=1))),
        ],
        reply(
            {
                "id": 7,
                "command": "stats",
                "ok": False,
                "error": "no reply: the device restarted",
                "elapsed_ms": 60,
            },
            1,
            err("error: no reply: the device restarted"),
        ),
    ),
    (
        "the_port_drops_under_a_request",
        "both",
        ["connect", at(10), send("info"), at(30), "drop"],
        reply(
            {
                "id": 7,
                "command": "info",
                "ok": False,
                "error": "no reply: the port closed",
                "elapsed_ms": 20,
            },
            1,
            err("error: no reply: the port closed"),
        ),
    ),
    (
        "crash_waits_longer_for_its_restart",
        "both",
        ["connect", at(10), send("crash panic"), at(3000), "expire", at(3100), "drop"],
        reply(
            {
                "id": 7,
                "command": "crash panic",
                "ok": True,
                "restarted": True,
                "elapsed_ms": 3090,
            },
            0,
            out("ok: the device restarted"),
        ),
    ),
    (
        "crash_without_a_restart",
        "both",
        ["connect", at(10), send("crash wdt"), at(10010), "expire"],
        reply(
            {
                "id": 7,
                "command": "crash wdt",
                "ok": False,
                "restarted": False,
                "error": "no restart seen in 10 s",
                "elapsed_ms": 10000,
            },
            1,
            err("error: no restart seen in 10 s"),
        ),
    ),
    # ---------------------------------------------------------------- blocks
    (
        "log_tail",
        "both",
        [
            "connect",
            at(10),
            send("log tail"),
            at(40),
            feed(block(7, "ram", TAIL) + wire("#. 7 ok")),
        ],
        reply(
            {
                "id": 7,
                "command": "log tail",
                "ok": True,
                "blocks": [
                    {
                        "name": "ram",
                        "bytes": len(TAIL),
                        "ok": True,
                        "lines": [log(5, 50), log(6, 60, "last")],
                    }
                ],
                "elapsed_ms": 30,
            },
            0,
            out(log(5, 50)),
            out(log(6, 60, "last")),
            out(f"2 lines, {len(TAIL)} bytes, CRC ok"),
        ),
    ),
    (
        "log_tail_empty",
        "both",
        ["connect", at(10), send("log tail"), feed(block(7, "ram", b"") + wire("#. 7 ok"))],
        reply(
            {
                "id": 7,
                "command": "log tail",
                "ok": True,
                "blocks": [{"name": "ram", "bytes": 0, "ok": True, "lines": []}],
                "elapsed_ms": 0,
            },
            0,
            out("0 lines, 0 bytes, CRC ok"),
        ),
    ),
    (
        "log_dump_of_two_files_with_damaged_lines",
        "both",
        [
            "connect",
            at(10),
            send("log dump"),
            at(90),
            feed(
                block(7, "log_000.txt", FILE_0) + block(7, "log_001.txt", FILE_1) + wire("#. 7 ok")
            ),
        ],
        reply(
            {
                "id": 7,
                "command": "log dump",
                "ok": True,
                "blocks": [
                    {
                        "name": "log_000.txt",
                        "bytes": len(FILE_0),
                        "ok": True,
                        "lines": [
                            log(1, 10, "boot", boot=42, tag="APP"),
                            log(2, 11, "ready", boot=42, tag="APP"),
                        ],
                    },
                    {
                        "name": "log_001.txt",
                        "bytes": len(FILE_1),
                        "ok": True,
                        "lines": [
                            log(3, 12, "cut", boot=42, tag="APP") + "\x7f",
                            B + "xff" + B + "xff",
                        ],
                    },
                ],
                "elapsed_ms": 80,
            },
            0,
            out(log(1, 10, "boot", boot=42, tag="APP")),
            out(log(2, 11, "ready", boot=42, tag="APP")),
            out(f"log_000.txt: 2 lines, {len(FILE_0)} bytes, CRC ok"),
            out("!! torn: " + log(3, 12, "cut", boot=42, tag="APP") + B + "x7f"),
            out("!! torn: " + B + "xff" + B + "xff"),
            out(f"log_001.txt: 2 lines, {len(FILE_1)} bytes, CRC ok"),
        ),
    ),
    (
        "log_dump_of_nothing",
        "both",
        ["connect", at(10), send("log dump"), feed(wire("#. 7 ok"))],
        reply(
            {"id": 7, "command": "log dump", "ok": True, "blocks": [], "elapsed_ms": 0},
            0,
            out("ok"),
        ),
    ),
    (
        "a_wrong_crc_fails_the_reply_at_its_end",
        "both",
        [
            "connect",
            at(10),
            send("log dump"),
            feed(
                block(7, "log_000.txt", FILE_0, end="0000abcd")
                + block(7, "log_001.txt", TAIL)
                + wire("#. 7 ok")
            ),
        ],
        reply(
            {
                "id": 7,
                "command": "log dump",
                "ok": False,
                "blocks": [
                    {
                        "name": "log_000.txt",
                        "bytes": len(FILE_0),
                        "ok": False,
                        "problem": f"CRC mismatch: #END says 0000abcd, content is {crc(FILE_0)}",
                    },
                    {
                        "name": "log_001.txt",
                        "bytes": len(TAIL),
                        "ok": True,
                        "lines": [log(5, 50), log(6, 60, "last")],
                    },
                ],
                "error": f"dump block damaged: CRC mismatch: #END says 0000abcd, content is "
                f"{crc(FILE_0)}",
                "elapsed_ms": 0,
            },
            1,
            out(
                f"log_000.txt: {len(FILE_0)} bytes, CRC mismatch: #END says 0000abcd, content is "
                f"{crc(FILE_0)}"
            ),
            out(log(5, 50)),
            out(log(6, 60, "last")),
            out(f"log_001.txt: 2 lines, {len(TAIL)} bytes, CRC ok"),
            err(
                f"error: dump block damaged: CRC mismatch: #END says 0000abcd, content is "
                f"{crc(FILE_0)}"
            ),
        ),
    ),
    (
        "no_end_after_the_content_fails_at_once",
        "both",
        [
            "connect",
            at(10),
            send("log tail"),
            at(30),
            feed(b"#BEGIN 7 ram 4\nabcd" + wire(log(1, 10), "#. 7 ok")),
        ],
        [
            *reply(
                {
                    "id": 7,
                    "command": "log tail",
                    "ok": False,
                    "blocks": [
                        {
                            "name": "ram",
                            "bytes": 4,
                            "ok": False,
                            "problem": "no #END after the content",
                        }
                    ],
                    "error": "dump block damaged: no #END after the content",
                    "elapsed_ms": 20,
                },
                1,
                out("4 bytes, no #END after the content"),
                err("error: dump block damaged: no #END after the content"),
            ),
            raw("#. 7 ok"),
        ],
    ),
    (
        "the_port_drops_inside_a_block",
        "both",
        [
            "connect",
            at(10),
            send("log tail"),
            feed(b"#BEGIN 7 ram 100\nabcd"),
            at(60),
            "drop",
        ],
        reply(
            {
                "id": 7,
                "command": "log tail",
                "ok": False,
                "blocks": [
                    {
                        "name": "ram",
                        "bytes": 100,
                        "ok": False,
                        "problem": "connection lost inside the block",
                    }
                ],
                "error": "dump block damaged: connection lost inside the block",
                "elapsed_ms": 50,
            },
            1,
            out("100 bytes, connection lost inside the block"),
            err("error: dump block damaged: connection lost inside the block"),
        ),
    ),
    (
        "a_block_for_another_request_is_not_read",
        "both",
        ["connect", at(10), send("info"), feed(block(3, "ram", b"") + wire("#. 7 ok"))],
        [
            raw("#BEGIN 3 ram 0"),
            raw("#END 3 00000000"),
            *reply({"id": 7, "command": "info", "ok": True, "elapsed_ms": 0}, 0, out("ok")),
        ],
    ),
    # ---------------------------------------------------------------- what only Rust does
    (
        # wire-format 3: the `#!` ends a dump inside a block, and goes into the byte count with
        # the live log after it. The blocks closed before it stay good, the reply says why it
        # failed, and the live lines after the `#!` are lines again.
        "a_dump_aborted_by_the_device_says_why",
        "rust",
        [
            "connect",
            at(10),
            send("log dump"),
            at(80),
            feed(
                block(7, "log_000.txt", FILE_0)
                # 87 bytes announced: the count ends inside the live "#. 8 ok", which comes
                # back whole only if the cut line is joined to its end.
                + b"#BEGIN 7 log_001.txt 87\n0000:000003 00000"
                + wire("#! 7 failed log rotated during dump", log(8, 80), "#. 8 ok")
            ),
        ],
        [
            *reply(
                {
                    "id": 7,
                    "command": "log dump",
                    "ok": False,
                    "blocks": [
                        {
                            "name": "log_000.txt",
                            "bytes": len(FILE_0),
                            "ok": True,
                            "lines": [
                                log(1, 10, "boot", boot=42, tag="APP"),
                                log(2, 11, "ready", boot=42, tag="APP"),
                            ],
                        },
                        {
                            "name": "log_001.txt",
                            "bytes": 87,
                            "ok": False,
                            "problem": "aborted by the device",
                        },
                    ],
                    "code": "failed",
                    "text": "log rotated during dump",
                    "elapsed_ms": 70,
                },
                1,
                out(log(1, 10, "boot", boot=42, tag="APP")),
                out(log(2, 11, "ready", boot=42, tag="APP")),
                out(f"log_000.txt: 2 lines, {len(FILE_0)} bytes, CRC ok"),
                out("log_001.txt: 87 bytes, aborted by the device"),
                err("error: failed: log rotated during dump"),
            ),
            raw("#. 8 ok"),
        ],
    ),
    (
        # Values on the wire are ASCII; a block line can hold anything (wire-format 3).
        "json_escapes_quotes_backslashes_and_controls",
        "both",
        [
            "connect",
            at(10),
            send("log tail"),
            feed(block(7, "ram", b'a"b' + B.encode() + b"c\x00\t\x1b\n") + wire("#. 7 ok")),
        ],
        reply(
            {
                "id": 7,
                "command": "log tail",
                "ok": True,
                "blocks": [
                    {
                        "name": "ram",
                        "bytes": 9,
                        "ok": True,
                        "lines": ['a"b' + B + "c\x00\t\x1b"],
                    }
                ],
                "elapsed_ms": 0,
            },
            0,
            out("!! garbage: a" + '"' + "b" + B + "c" + B + "x00" + B + "x09" + B + "x1b"),
            out("1 lines, 9 bytes, CRC ok"),
        ),
    ),
]


def render() -> str:
    names = [case[0] for case in CASES]
    assert len(names) == len(set(names)), "case names must be unique"
    rows = [
        "# Generated by conformance/make_exchange_cases.py: edit that file, not this one.",
        "# version: 1 (console requests to what the shell prints)",
        f"# cases: {len(CASES)}",
        "# name\thosts\tsteps\toutput",
    ]
    for name, hosts, steps, output in CASES:
        rows.append("\t".join([name, hosts, " ".join(steps), " ".join(output)]))
    return "\n".join(rows) + "\n"


def main() -> None:
    OUT.write_text(render(), encoding="ascii", newline="\n")
    print(f"{OUT}: {len(CASES)} cases")


if __name__ == "__main__":
    main()
