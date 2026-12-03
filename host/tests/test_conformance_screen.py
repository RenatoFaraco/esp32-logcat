"""The shared cases of what `stream` and `replay` show (#97, #99): filters, a line on the
screen, the whole way from bytes to the screen, and a saved file. The Rust host (ADR-014) reads
the same files."""

import io

import pytest

from esp_logcat.events import Notice, NoticeKind, Received
from esp_logcat.filters import FilterSpecError, LogFilter
from esp_logcat.parser import IdfLine, LogLine, parse_line
from esp_logcat.pipeline import events
from esp_logcat.render import render
from esp_logcat.session import SessionWriter, format_time, parse_time
from esp_logcat.stats import StreamStats
from esp_logcat.transport import FileTransport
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


# ---------------------------------------------------------------- a saved file


class Reader(io.BytesIO):
    """A file that gives at most `size` bytes a read."""

    def __init__(self, data: bytes, size: int) -> None:
        super().__init__(data)
        self.size = size

    def read1(self, size: int = -1) -> bytes:
        return super().read1(min(self.size, size if size > 0 else self.size))


def replayed(event) -> str:
    if isinstance(event, Received):
        text = render(event.line).plain.encode("utf-8").hex()
        if event.pc_time is None:
            return f"line:{text}"
        return f"line@{format_time(event.pc_time)}:{text}"
    return f"note:{event.kind.value}:{event.text.encode('utf-8').hex()}"


@pytest.mark.parametrize("cut", [0, 1, 7], ids=["whole", "by_1", "by_7"])
@parametrized("replay")
def test_replay(row, cut):
    _, options, file_hex, output, summary = row
    data = bytes.fromhex(file_hex)
    transport = FileTransport(Reader(data, cut or len(data) or 1), "f")
    stats = StreamStats()
    lenient = options == "lenient"
    got = [replayed(e) for e in events(transport.chunks(), stats, saved_file=True, lenient=lenient)]
    assert got == output.split()
    assert stats.summary() == summary


# ---------------------------------------------------------------- what --save writes

SAVE_TIME = parse_time("2026-11-08T10:15:02.120")
SAVE_NOTICES = {
    "connect": Notice(NoticeKind.CONNECTED, "connected to COM6"),
    "drop": Notice(NoticeKind.DISCONNECTED, "COM6: connection lost"),
    "wait": Notice(NoticeKind.WAITING, "waiting for COM6: not available"),
}


def save_steps(steps: str, cut: int):
    for step in steps.split():
        if step in SAVE_NOTICES:
            yield SAVE_NOTICES[step]
            continue
        data = bytes.fromhex(step.removeprefix("feed:"))
        size = cut or len(data)
        for start in range(0, len(data), size):
            yield data[start : start + size]


@pytest.mark.parametrize("cut", [0, 1, 7], ids=["whole", "by_1", "by_7"])
@parametrized("save")
def test_save(row, cut):
    _, steps, file_hex = row
    buffer = io.BytesIO()
    writer = SessionWriter(buffer, clock=lambda: SAVE_TIME)
    live_stats = StreamStats()
    clock = lambda: SAVE_TIME  # noqa: E731
    live = events(save_steps(steps, cut), live_stats, recorder=writer, clock=clock)
    shown = [replayed(event) for event in live]
    saved = buffer.getvalue()
    assert saved == bytes.fromhex(file_hex)
    # What was saved replays as it was shown.
    replay_stats = StreamStats()
    again = [replayed(e) for e in events(iter([saved]), replay_stats, saved_file=True)]
    assert again == shown
    assert replay_stats.summary() == live_stats.summary()
