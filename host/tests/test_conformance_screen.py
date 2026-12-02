"""The shared cases of what `stream` shows (#97): filters, a line on the screen, and the whole
way from bytes to the screen. The Rust host (ADR-014) reads the same files."""

import pytest

from esp_logcat.events import Notice, NoticeKind, Received
from esp_logcat.filters import FilterSpecError, LogFilter
from esp_logcat.parser import IdfLine, LogLine, parse_line
from esp_logcat.pipeline import events
from esp_logcat.render import render
from esp_logcat.stats import StreamStats
from test_conformance_stream import CONFORMANCE, load, parametrized, text_of

# ---------------------------------------------------------------- filters

REASONS = {
    "empty": "empty",
    "missing_tag": "missing tag",
    "colon": "cannot contain",
    "level": "level must be one of",
    "fatal": "no F (fatal) level",
}


@parametrized("filter")
def test_filter(row):
    _, encoded, kind, *expected = row
    specs = [text_of(spec[1:]) for spec in encoded.split(",") if spec]
    if kind == "error":
        with pytest.raises(FilterSpecError) as raised:
            LogFilter.parse(specs)
        assert REASONS[expected[0]] in str(raised.value)
        return
    line_filter = LogFilter.parse(specs)
    if kind == "levels":
        tag, shown = expected
        for line in (
            lambda level: LogLine(0, 1, 1, level, tag, "m", False),
            lambda level: IdfLine(level, 1, tag, "m"),
        ):
            assert "".join(x for x in "EWIDV" if line_filter.accepts(line(x))) == shown
    elif kind == "line":
        line = parse_line(bytes.fromhex(expected[0]))
        assert line_filter.accepts(line) == (expected[1] == "1")
    elif kind == "describe":
        assert line_filter.describe() == expected[0]
    else:
        assert kind == "trivial"
        assert line_filter.is_trivial == (expected[0] == "1")


# ---------------------------------------------------------------- a line on the screen


@parametrized("screen")
def test_screen(row):
    _, line_hex, text_hex = row
    assert render(parse_line(bytes.fromhex(line_hex))).plain == text_of(text_hex)


# ---------------------------------------------------------------- bytes to the screen

TRANSPORT = {
    "connect": Notice(NoticeKind.CONNECTED, "connected to COM6"),
    "drop": Notice(NoticeKind.DISCONNECTED, "COM6: connection lost"),
}


def described(event) -> str:
    if isinstance(event, Received):
        return "line:" + render(event.line).plain.encode("utf-8").hex()
    for step, notice in TRANSPORT.items():
        if event == notice:
            return step
    return f"note:{event.kind.value}:{event.text.encode('utf-8').hex()}"


def chunks(steps: str, cut: int):
    for step in steps.split():
        if step in TRANSPORT:
            yield TRANSPORT[step]
            continue
        data = bytes.fromhex(step.removeprefix("feed:"))
        size = cut or len(data)
        for start in range(0, len(data), size):
            yield data[start : start + size]


@pytest.mark.parametrize("cut", [0, 1, 7], ids=["whole", "by_1", "by_7"])
@parametrized("pipeline")
def test_pipeline(row, cut):
    _, steps, output, summary = row
    stats = StreamStats()
    got = [described(event) for event in events(chunks(steps, cut), stats)]
    assert got == output.split()
    assert stats.summary() == summary


def test_the_captures_are_the_fixtures():
    """The cases carry the captured bytes: a changed fixture must not go unnoticed."""
    fixtures = CONFORMANCE.parent / "host" / "tests" / "fixtures"
    steps = {row[0]: row[1] for suite in ("pipeline", "restart") for row in load(suite)}
    for name, *files in (
        ("boot", "boot_esp32c3_rev4"),
        ("two_boots", "two_boots_esp32c3"),
        ("en_reset_uart", "en_reset_esp32c3_uart"),
        ("en_reset_usb", "en_reset_esp32c3_usb_before", "en_reset_esp32c3_usb_after"),
    ):
        feeds = [step for step in steps[f"capture_{name}"].split() if step.startswith("feed:")]
        assert feeds == ["feed:" + (fixtures / f"{file}.log").read_bytes().hex() for file in files]
