"""Writes conformance/filter_cases.tsv: the TAG:L filters, like adb logcat (PRD v1 H2).

Usage (repository root): python conformance/make_filter_cases.py

Filtering is display only: a hidden line still counts for gaps and for the summary. Only lines
with a tag and a level are filtered. The expectations are written by hand; no host is the
oracle.

TSV columns: name, specs, kind, expected...
- specs: the arguments, separated by commas, each "x" + its UTF-8 in hex (none: empty)
- kind levels: tag, the levels of "EWIDV" that pass, for a log line and for an ESP-IDF line
- kind line: line_hex, 1 if it passes or 0 if it is hidden
- kind describe: the filter written back as specs
- kind trivial: 1 if every line passes
- kind error: the reason: empty, missing_tag, colon (inside the tag), level, fatal
Lines starting with '#' are comments.
"""

from pathlib import Path

OUT = Path(__file__).with_name("filter_cases.tsv")

LOG = b"0000:000001 0000000001 I APP: x\n"
LONG_S = chr(0x17F)  # its uppercase is S, still not a level


def levels(name: str, specs: list[str], tag: str, shown: str) -> tuple:
    return (name, specs, "levels", (tag, shown))


def line(name: str, specs: list[str], data: bytes, shown: bool) -> tuple:
    return (name, specs, "line", (data.hex(), "1" if shown else "0"))


def describe(name: str, specs: list[str], text: str) -> tuple:
    return (name, specs, "describe", (text,))


def trivial(name: str, specs: list[str], answer: bool) -> tuple:
    return (name, specs, "trivial", ("1" if answer else "0",))


def error(name: str, specs: list[str], reason: str) -> tuple:
    return (name, specs, "error", (reason,))


CASES = [
    # ---------------------------------------------------------------- levels
    levels("none", [], "APP", "EWIDV"),
    levels("all_verbose", ["*:V"], "APP", "EWIDV"),
    levels("all_warn", ["*:W"], "APP", "EW"),
    levels("all_error", ["*:E"], "APP", "E"),
    levels("all_silent", ["*:S"], "APP", ""),
    levels("all_none", ["*:N"], "APP", ""),
    levels("tag_over_default", ["*:W", "PRESSURE:D"], "PRESSURE", "EWID"),
    levels("default_for_the_others", ["*:W", "PRESSURE:D"], "APP", "EW"),
    levels("only_one_tag", ["*:S", "PRESSURE:D"], "PRESSURE", "EWID"),
    levels("only_one_tag_others", ["*:S", "PRESSURE:D"], "APP", ""),
    levels("without_default_others_pass", ["PRESSURE:D"], "APP", "EWIDV"),
    levels("without_default", ["PRESSURE:D"], "PRESSURE", "EWID"),
    levels("silent_tag", ["PRESSURE:S"], "PRESSURE", ""),
    levels("none_tag", ["PRESSURE:N"], "PRESSURE", ""),
    levels("bare_tag_is_verbose", ["*:S", "PRESSURE"], "PRESSURE", "EWIDV"),
    levels("tag_wins_in_any_order", ["PRESSURE:D", "*:S"], "PRESSURE", "EWID"),
    levels("same_tag_twice_last_wins", ["PRESSURE:D", "PRESSURE:E"], "PRESSURE", "E"),
    levels("default_twice_last_wins", ["*:W", "*:I"], "APP", "EWI"),
    levels("tags_are_case_sensitive", ["pressure:D", "*:S"], "PRESSURE", ""),
    levels("levels_are_not", ["*:w", "PRESSURE:d"], "PRESSURE", "EWID"),
    levels("tag_with_dots", ["boot.esp32c3:W", "*:S"], "boot.esp32c3", "EW"),
    levels("one_argument_many_specs", ["*:S  APP:I"], "APP", "EWI"),
    levels("bare_wildcard_is_verbose", ["*"], "APP", "EWIDV"),
    # ---------------------------------------------------------------- lines without tag and level
    line("log_hidden", ["*:W"], LOG, False),
    line("log_shown", ["*:I"], LOG, True),
    line("idf_hidden", ["*:S"], b"I (253) APP: x\n", False),
    line("raw_passes", ["*:S"], b"ESP-ROM:esp32c3\n", True),
    line("invalid_passes", ["*:S"], b"0000:000001 000", True),
    line("reply_passes", ["*:S"], b"#. 7 ok\n", True),
    line("dump_marker_passes", ["*:S"], b"#BEGIN 7 ram 10\n", True),
    # ---------------------------------------------------------------- written back
    describe("describe_none", [], "*:V"),
    describe("describe_normalizes", ["*:w", "PRESSURE:d", "NOISY:N"], "*:W PRESSURE:D NOISY:S"),
    describe("describe_last_position", ["APP:D", "LOGCAT:W", "APP:E"], "LOGCAT:W APP:E"),
    describe("describe_default_silent", ["APP:I *:S"], "*:S APP:I"),
    trivial("trivial_none", [], True),
    trivial("trivial_verbose", ["*:V", "APP:V"], True),
    trivial("not_trivial_tag", ["APP:I"], False),
    trivial("not_trivial_default", ["*:S"], False),
    # ---------------------------------------------------------------- errors
    error("fatal_level", ["PRESSURE:F"], "fatal"),
    error("fatal_level_lowercase", ["PRESSURE:f"], "fatal"),
    error("unknown_level", ["PRESSURE:X"], "level"),
    error("missing_level", ["PRESSURE:"], "level"),
    error("two_letters", ["PRESSURE:WW"], "level"),
    error("level_not_ascii", ["APP:" + LONG_S], "level"),
    error("missing_tag", [":W"], "missing_tag"),
    error("only_a_colon", [":"], "missing_tag"),
    error("empty", [""], "empty"),
    error("blank", ["   "], "empty"),
    error("empty_after_a_good_one", ["*:W", ""], "empty"),
    error("two_colons", ["APP::W"], "colon"),
    error("colon_in_the_tag", ["a:b:W"], "colon"),
]


def render() -> str:
    names = [case[0] for case in CASES]
    assert len(names) == len(set(names)), "case names must be unique"
    rows = [
        "# Generated by conformance/make_filter_cases.py: edit that file, not this one.",
        "# version: 1 (TAG:L filters)",
        f"# cases: {len(CASES)}",
        "# name\tspecs\tkind\t<expected per kind, see make_filter_cases.py>",
    ]
    for name, specs, kind, expected in CASES:
        encoded = ",".join("x" + spec.encode("utf-8").hex() for spec in specs)
        rows.append("\t".join([name, encoded, kind, *expected]))
    return "\n".join(rows) + "\n"


def main() -> None:
    OUT.write_text(render(), encoding="ascii", newline="\n")
    print(f"{OUT}: {len(CASES)} cases")


if __name__ == "__main__":
    main()
