"""The shared cases above the single line (#96): live classification, continuity, framing and
the session file. The Rust host (ADR-014) reads the same files."""

import importlib.util
import io
import re
from datetime import datetime
from pathlib import Path

import pytest
from rich.console import Console

from esp_logcat.console import Exchange, RequestIds
from esp_logcat.events import Block, Notice, NoticeKind
from esp_logcat.framing import Framer
from esp_logcat.parser import (
    CommandEnd,
    CommandReply,
    DumpBegin,
    DumpEnd,
    IdfLine,
    InvalidLine,
    InvalidReason,
    LogLine,
    RawLine,
    parse_line,
)
from esp_logcat.pipeline import events
from esp_logcat.session import HEADER, SessionWriter, parse_time
from esp_logcat.shell import print_reply, show_event
from esp_logcat.stats import StreamStats

CONFORMANCE = Path(__file__).resolve().parents[2] / "conformance"
SUITES = (
    "classify",
    "stream",
    "frame",
    "session",
    "filter",
    "screen",
    "pipeline",
    "restart",
    "replay",
    "save",
    "exchange",
)


def load(suite: str) -> list[list[str]]:
    text = (CONFORMANCE / f"{suite}_cases.tsv").read_text(encoding="ascii")
    return [row.split("\t") for row in text.split("\n") if row and not row.startswith("#")]


def parametrized(suite: str):
    rows = load(suite)
    return pytest.mark.parametrize("row", rows, ids=[row[0] for row in rows])


@pytest.mark.parametrize("suite", SUITES)
def test_committed_file_matches_the_generator(suite):
    path = CONFORMANCE / f"make_{suite}_cases.py"
    spec = importlib.util.spec_from_file_location(path.stem, path)
    generator = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(generator)
    committed = (CONFORMANCE / f"{suite}_cases.tsv").read_bytes()
    assert committed == generator.render().encode("ascii")


@pytest.mark.parametrize("suite", SUITES)
def test_case_count_matches_the_header(suite):
    text = (CONFORMANCE / f"{suite}_cases.tsv").read_text(encoding="ascii")
    declared = re.search(r"^# cases: (\d+)$", text, re.M)
    assert declared is not None and len(load(suite)) == int(declared[1])


# ---------------------------------------------------------------- classification


def text_of(hexed: str) -> str:
    return bytes.fromhex(hexed).decode("utf-8")


REPLY_TYPES = {
    "data": CommandReply,
    "end": CommandEnd,
    "dump_begin": DumpBegin,
    "dump_end": DumpEnd,
}


@parametrized("classify")
def test_classification(row):
    name, kind, line_hex, *fields = row
    data = bytes.fromhex(line_hex)
    parsed = parse_line(data)
    if kind == "log":
        boot, seq, uptime, level, tag, msg, truncated = fields
        assert parsed == LogLine(
            int(boot), int(seq), int(uptime), level, tag, text_of(msg), truncated == "1"
        )
    elif kind == "invalid":
        assert parsed == InvalidLine(InvalidReason(fields[0]), data)
    elif kind == "idf":
        level, stamp, tag, msg = fields
        assert parsed == IdfLine(level, int(stamp), text_of(tag), text_of(msg))
    elif kind == "raw":
        assert parsed == RawLine(text_of(fields[0]))
    else:
        assert isinstance(parsed, REPLY_TYPES[kind])


# ---------------------------------------------------------------- continuity

COUNTERS = (
    "lost",
    "missed",
    "reordered",
    "restarts",
    "uptime_back",
    "seq_back",
    "reconnects",
    "overflows",
)


@parametrized("stream")
def test_continuity(row):
    _, steps, notices, counters = row
    stats = StreamStats()
    seen: list[str] = []
    for step in steps.split(" "):
        kind, *numbers = step.split(":")
        match kind:
            case "C":
                stats.connected()
            case "O":
                stats.overflow()
            case "B":
                seen += [n.kind.value for n in stats.observe(RawLine("ESP-ROM:esp32c3"))]
            case "R":
                seen += [n.kind.value for n in stats.observe(RawLine("rom"))]
            case "I":
                line = InvalidLine(InvalidReason.TORN, b"00")
                seen += [n.kind.value for n in stats.observe(line)]
            case "L" | "S":
                boot, seq, uptime = map(int, numbers)
                line = LogLine(boot, seq, uptime, "I", "T", "m", False)
                seen += [n.kind.value for n in stats.observe(line, maybe_stale=kind == "S")]
            case _:
                raise AssertionError(step)
    assert seen == notices.split()
    expected = {item.split("=")[0]: int(item.split("=")[1]) for item in counters.split()}
    assert {key: getattr(stats, key) for key in COUNTERS} == {
        key: expected.get(key, 0) for key in COUNTERS
    }


# ---------------------------------------------------------------- framing


def state_of(block: Block) -> str:
    if block.ok:
        return "ok"
    if block.problem.startswith("CRC mismatch"):
        return "crc"
    return "lost" if "connection lost" in block.problem else "no_end"


def described(item: bytes | Block) -> str:
    if isinstance(item, bytes):
        return f"line:{item.hex()}"
    crc = "-" if item.crc32 is None else f"{item.crc32:08x}"
    return f"block:{item.id}:{item.name}:{item.size}:{item.content.hex()}:{crc}:{state_of(item)}"


@pytest.mark.parametrize("cut", [0, 1, 7], ids=["whole", "by_1", "by_7"])
@parametrized("frame")
def test_framing(row, cut):
    _, pending, operations, output = row
    framer = Framer(lambda ident: ident in pending.split(","))
    out: list[bytes | Block] = []
    for operation in operations.split(" "):
        name, _, hexed = operation.partition(":")
        if name == "feed":
            data = bytes.fromhex(hexed)
            size = cut or len(data)
            for start in range(0, len(data), size):
                out += framer.feed(data[start : start + size])
        elif name == "cancel":
            framer.cancel_block()
        else:
            out += framer.flush()
    assert [described(item) for item in out] == output.split()


# ---------------------------------------------------------------- session file


class Recorder:
    """Stands in for the writer: what the replay got out of each record."""

    error = None

    def __init__(self) -> None:
        self.got: list[tuple] = []

    def line(self, raw: bytes, pc_time: datetime | None) -> None:
        self.got.append(("line", pc_time, raw))

    def notice(self, notice: Notice, pc_time: datetime | None = None) -> None:
        self.got.append(("notice", pc_time, notice.kind.value, notice.text))


def replayed(data: bytes, cut: int) -> list[tuple]:
    recorder = Recorder()
    size = cut or len(data)
    chunks = [data[start : start + size] for start in range(0, len(data), size)]
    list(events(iter(chunks), StreamStats(), saved_file=True, recorder=recorder))
    return recorder.got


def written(write) -> bytes:
    buffer = io.BytesIO()
    writer = SessionWriter(buffer)
    assert buffer.getvalue() == HEADER
    write(writer)
    return buffer.getvalue()[len(HEADER) :]


def moment(stamp: str) -> datetime | None:
    return None if stamp == "-" else parse_time(stamp)


@pytest.mark.parametrize("cut", [0, 1, 7])
@parametrized("session")
def test_session(row, cut):
    _, kind, record_hex, *expected = row
    record = bytes.fromhex(record_hex)
    if kind in ("session", "plain"):
        # In a session, a metadata record is not a device line; in a plain log, it is.
        got = replayed(record + b"# a comment\n", cut)
        if kind == "session":
            assert got == []
        else:
            assert got[-1][2].endswith(b"# a comment\n")
        return
    got = replayed(HEADER + record, cut)
    if kind == "ignored":
        assert got == []
    elif kind in ("line", "read_line"):
        stamp, data = moment(expected[0]), bytes.fromhex(expected[1])
        assert got == [("line", stamp, data)]
        if kind == "line":
            assert written(lambda writer: writer.line(data, stamp)) == record
    else:
        stamp, name, text = moment(expected[0]), expected[1], text_of(expected[2])
        notice = Notice(NoticeKind(name), text)
        assert written(lambda writer: writer.notice(notice, stamp)) == record
        if kind == "notice":
            assert got == [("notice", stamp, name, text)]


# ---------------------------------------------------------------- console exchange


def plain_console(buffer: io.StringIO) -> Console:
    return Console(file=buffer, color_system=None, width=10_000, soft_wrap=True, highlight=False)


def printed(reply) -> list[str]:
    out, err, as_json = io.StringIO(), io.StringIO(), io.StringIO()
    code = print_reply(reply, plain_console(out), plain_console(err))
    print_reply(reply, plain_console(as_json), plain_console(io.StringIO()), as_json=True)
    return [
        *(f"out:{line.encode().hex()}" for line in out.getvalue().splitlines()),
        *(f"err:{line.encode().hex()}" for line in err.getvalue().splitlines()),
        *(f"json:{line.encode().hex()}" for line in as_json.getvalue().splitlines()),
        f"code:{code}",
    ]


def exchanged(steps: list[str]) -> list[str]:
    exchange = Exchange(RequestIds(7))
    framer = Framer(exchange.expects_block)
    output: list[str] = []
    now = 0.0

    def chunks():
        nonlocal now
        for step in steps:
            kind, _, value = step.partition(":")
            if kind == "at":
                now = int(value) / 1000
            elif kind == "send":
                exchange.start(bytes.fromhex(value).decode("ascii"), now)
            elif kind == "expire":
                for reply in exchange.expire(now):
                    if framer.block_id == reply.id:
                        framer.cancel_block()  # as Shell._wait does
                    output.extend(printed(reply))
            elif kind == "connect":
                yield Notice(NoticeKind.CONNECTED, "connect")
            elif kind == "drop":
                yield Notice(NoticeKind.DISCONNECTED, "drop")
            else:
                yield bytes.fromhex(value)
        # The shell cuts its input when it closes: what the pipeline holds is not flushed.
        raise _CaseEnded

    try:
        for event in events(chunks(), StreamStats(), framer=framer):
            replies, stray = exchange.observe(event, now)
            if stray:
                shown = io.StringIO()
                show_event(event, True, plain_console(shown), plain_console(io.StringIO()))
                output.extend(
                    f"raw:{line.encode().hex()}" for line in shown.getvalue().splitlines()
                )
            for reply in replies:
                output.extend(printed(reply))
    except _CaseEnded:
        pass
    return output


class _CaseEnded(Exception):
    """The steps of a case are over."""


@parametrized("exchange")
def test_exchange(row):
    _, hosts, steps, expected = row
    assert hosts in ("both", "rust")
    if hosts != "both":
        pytest.skip("only the Rust host does this (ADR-014: the Python host is frozen)")
    assert exchanged(steps.split()) == expected.split()
