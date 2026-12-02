"""Writes conformance/classify_cases.tsv: what a live host makes of each line it receives.

Usage (repository root): python conformance/make_classify_cases.py

line_cases.tsv is the strict device format, where every line is ours. A live stream also has
ROM and ESP-IDF output, console replies and damaged lines, and the host must tell them apart:
damage is counted (invalid), never hidden as raw text, and ordinary text is never called
damage. The expectations are written by hand; no parser is the oracle.

TSV columns: name, kind, line_hex, then per kind:
- log:     boot, seq, uptime, level, tag, msg_hex, truncated (0/1)
- invalid: reason (the status names of line_cases.tsv)
- idf:     level, timestamp_ms, tag_hex, msg_hex (text as UTF-8)
- raw:     text_hex: the text without its final newline and ANSI colors, as UTF-8, with
           U+FFFD for bytes that are not UTF-8
- data, end, dump_begin, dump_end: nothing (their fields are checked by reply_cases.tsv)
Lines starting with '#' are comments.
"""

from pathlib import Path

OUT = Path(__file__).with_name("classify_cases.tsv")

NOMINAL = b"0042:000137 0000123456 W PRESSURE: reading out of range (4.71 V)\n"
NOMINAL_FIELDS = ("42", "137", "123456", "W", "PRESSURE", "reading out of range (4.71 V)", "0")
ESC = bytes([0x1B])
DEL = bytes([0x7F])
REPLACEMENT = chr(0xFFFD)


def broken(index: int, byte: bytes) -> bytes:
    return NOMINAL[:index] + byte + NOMINAL[index + 1 :]


TWO_LOST = NOMINAL[:4] + b"0" + NOMINAL[5:11] + b"0" + NOMINAL[12:]

# (name, line bytes, kind, fields)
CASES = [
    # ---------------------------------------------------------------- ours
    ("log_nominal", NOMINAL, "log", NOMINAL_FIELDS),
    (
        "log_empty_message",
        b"0001:000001 0000000001 I APP: \n",
        "log",
        ("1", "1", "1", "I", "APP", "", "0"),
    ),
    # ---------------------------------------------------------------- ours, damaged: counted
    ("torn_whole_line", NOMINAL[:-1], "invalid", "torn"),
    ("torn_closed_with_del", NOMINAL[:40] + DEL + b"\n", "invalid", "torn"),
    ("torn_head_1", NOMINAL[:1], "invalid", "torn"),
    ("torn_head_4", NOMINAL[:4], "invalid", "torn"),
    ("torn_head_5", NOMINAL[:5], "invalid", "torn"),
    ("torn_head_11", NOMINAL[:11], "invalid", "torn"),
    ("torn_head_17", NOMINAL[:17], "invalid", "torn"),
    ("torn_head_24", NOMINAL[:24], "invalid", "torn"),
    ("torn_head_closed_with_del", NOMINAL[:9] + DEL + b"\n", "invalid", "torn"),
    ("bad_digit_in_boot", broken(0, b"x"), "invalid", "bad_header"),
    ("lost_first_separator", broken(4, b"0"), "invalid", "bad_header"),
    ("lost_third_separator", broken(22, b"0"), "invalid", "bad_header"),
    ("bad_level_letter", broken(23, b"?"), "invalid", "bad_level"),
    ("control_byte_in_message", broken(40, b"\x01"), "invalid", "garbage"),
    ("crlf_is_garbage", NOMINAL[:-1] + b"\r\n", "invalid", "garbage"),
    ("overlong", NOMINAL[:-1] + b"x" * 120 + b"\n", "invalid", "overlong"),
    ("junk_1_byte_before", b"x" + NOMINAL, "invalid", "bad_header"),
    ("junk_nul_before", b"\x00" + NOMINAL, "invalid", "garbage"),
    ("junk_8_bytes_before", b"garbage!" + NOMINAL, "invalid", "bad_header"),
    (
        "junk_9_bytes_before_is_raw",
        b"garbage!!" + NOMINAL,
        "raw",
        "garbage!!" + NOMINAL[:-1].decode(),
    ),
    ("two_lost_separators_is_raw", TWO_LOST, "raw", TWO_LOST[:-1].decode()),
    ("missing_space_after_tag", b"0001:000001 0000000001 I APP:\n", "invalid", "bad_header"),
    # ---------------------------------------------------------------- ESP-IDF's own format
    ("idf_info", b"I (253) APP: hello\n", "idf", ("I", "253", "APP", "hello")),
    (
        "idf_tag_with_dots_colon_in_message",
        b"I (41) boot.esp32c3: SPI Flash Size : 4MB\n",
        "idf",
        ("I", "41", "boot.esp32c3", "SPI Flash Size : 4MB"),
    ),
    ("idf_empty_message", b"W (1) wifi: \n", "idf", ("W", "1", "wifi", "")),
    ("idf_timestamp_zero", b"D (0) a: b\n", "idf", ("D", "0", "a", "b")),
    ("idf_timestamp_10_digits", b"V (9999999999) a: b\n", "idf", ("V", "9999999999", "a", "b")),
    (
        "idf_with_ansi_colors",
        ESC + b"[0;31mE (1234) wifi: connection lost" + ESC + b"[0m\n",
        "idf",
        ("E", "1234", "wifi", "connection lost"),
    ),
    (
        "idf_carrying_one_of_our_lines",
        b"I (253) APP: foo0042:000137 0000123456 W PRESSURE: x\n",
        "idf",
        ("I", "253", "APP", "foo0042:000137 0000123456 W PRESSURE: x"),
    ),
    (
        "idf_message_not_utf8",
        b"I (1) a: \xff!\n",
        "idf",
        ("I", "1", "a", REPLACEMENT + "!"),
    ),
    ("idf_torn_is_raw", b"I (101) esp_image: segment 1", "raw", "I (101) esp_image: segment 1"),
    ("idf_timestamp_11_digits_is_raw", b"I (12345678901) a: b\n", "raw", "I (12345678901) a: b"),
    ("idf_unknown_level_is_raw", b"X (1) a: b\n", "raw", "X (1) a: b"),
    ("idf_without_tag_is_raw", b"I (1) : b\n", "raw", "I (1) : b"),
    ("idf_wall_clock_is_raw", b"I (12:34:56.789) a: b\n", "raw", "I (12:34:56.789) a: b"),
    # ---------------------------------------------------------------- console replies
    ("reply_data", b"#> 7 fw=0.3.0\n", "data", None),
    ("reply_ok", b"#. 7 ok\n", "end", None),
    ("reply_error", b"#! 3 full tag table full\n", "end", None),
    ("reply_error_shaped_like_a_header", b"#! 3 failed erase page 7 of 64\n", "end", None),
    ("dump_begin", b"#BEGIN 4 log_003.txt 4096\n", "dump_begin", None),
    ("dump_end", b"#END 4 1a2b3c4d\n", "dump_end", None),
    ("torn_dump_begin_is_raw", b"#BEGIN 4 log_003.txt 40", "raw", "#BEGIN 4 log_003.txt 40"),
    ("torn_reply_is_raw", b"#. 7 ok", "raw", "#. 7 ok"),
    ("ansi_does_not_make_a_reply", ESC + b"[0m#. 7 ok\n", "raw", "#. 7 ok"),
    ("unknown_hash_line_is_raw", b"# printf from the app\n", "raw", "# printf from the app"),
    # ---------------------------------------------------------------- anything else
    ("raw_empty", b"", "raw", ""),
    ("raw_newline", b"\n", "raw", ""),
    ("raw_rom_banner", b"ESP-ROM:esp32c3-api1-20210207\n", "raw", "ESP-ROM:esp32c3-api1-20210207"),
    ("raw_time_like", b"12:34:56 sync\n", "raw", "12:34:56 sync"),
    ("raw_number", b"42\n", "raw", "42"),
    ("raw_year", b"2024: report\n", "raw", "2024: report"),
    ("raw_ansi_removed", ESC + b"[1mbold" + ESC + b"[0m\n", "raw", "bold"),
    ("raw_not_utf8", b"hello \xff world\n", "raw", "hello " + REPLACEMENT + " world"),
    ("raw_truncated_utf8", b"a\xe2\x82\n", "raw", "a" + REPLACEMENT),
    ("raw_utf8", "caf\xe9\n".encode(), "raw", "caf\xe9"),
    # Known limitations, documented rather than guessed at.
    (
        "limitation_byte_lost_at_the_colon_is_raw",
        NOMINAL[:4] + NOMINAL[5:],
        "raw",
        (NOMINAL[:4] + NOMINAL[5:-1]).decode("ascii"),
    ),
]


def render() -> str:
    names = [case[0] for case in CASES]
    assert len(names) == len(set(names)), "case names must be unique"
    rows = [
        "# Generated by conformance/make_classify_cases.py: edit that file, not this one.",
        "# version: 1 (live classification of device output)",
        f"# cases: {len(CASES)}",
        "# name\tkind\tline_hex\t<fields per kind, see make_classify_cases.py>",
    ]
    for name, data, kind, fields in CASES:
        row = [name, kind, data.hex()]
        if kind == "log":
            boot, seq, uptime, level, tag, msg, truncated = fields
            row += [boot, seq, uptime, level, tag, msg.encode("ascii").hex(), truncated]
        elif kind == "invalid":
            row.append(fields)
        elif kind == "idf":
            level, stamp, tag, msg = fields
            row += [level, stamp, tag.encode("utf-8").hex(), msg.encode("utf-8").hex()]
        elif kind == "raw":
            row.append(fields.encode("utf-8").hex())
        else:
            assert fields is None, name
        rows.append("\t".join(row))
    return "\n".join(rows) + "\n"


def main() -> None:
    OUT.write_text(render(), encoding="ascii", newline="\n")
    print(f"{OUT}: {len(CASES)} cases")


if __name__ == "__main__":
    main()
