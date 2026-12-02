"""Device bytes to lines and dump blocks: a block is read by byte count, never split at newlines.

A dump block (wire-format §3) carries file content as it is: DEL sentinels, erased flash
(0xFF), NULs, runs without a newline. The line splitter would cut and rewrite that, so once a
``#BEGIN <id> <name> <bytes>`` line arrives for a request we are waiting on, the Framer reads
exactly ``<bytes>`` bytes, then expects ``#END <id> <crc32>``. Pure: no I/O, no clock.

A ``#BEGIN`` for no pending request (out of context, ADR-012 §6) stays an ordinary line.
"""

import zlib
from collections.abc import Callable

from esp_logcat.events import Block
from esp_logcat.parser import DumpBegin, DumpEnd, parse_line
from esp_logcat.transport import MAX_PENDING, LineSplitter

# How much of the line after the content is kept while waiting for "#END": a real one is
# 19 bytes or less, and anything longer is not it.
_END_LINE_LIMIT = 64
# A #BEGIN announcing more is not a block we read: the board's flash is 4 MiB, and a corrupted
# size must not make us swallow the stream for good.
MAX_BLOCK_BYTES = 16 * 1024 * 1024


class Framer:
    """Same interface as LineSplitter (feed, flush, overflows), but it also yields Blocks.

    ``expects_block(id)`` says whether a request with that id is waiting for a reply: only then
    does a #BEGIN start byte counting. cancel_block() gives up on a block in progress (the
    request timed out): its bytes so far are dropped and line splitting resumes.
    """

    def __init__(
        self, expects_block: Callable[[str], bool], max_pending: int = MAX_PENDING
    ) -> None:
        self._expects_block = expects_block
        self._splitter = LineSplitter(max_pending)
        self._begin: DumpBegin | None = None  # the block in progress
        self._content = bytearray()
        self._end_line = bytearray()  # after the content: the line that should be #END
        self._cancelled = False
        self._skipping = False  # cancelled inside a block: drop its rest, make no Block
        self._received = 0  # content bytes so far (kept in _content unless skipping)
        self._begin_id_skipped = ""
        self._blocks_begun = 0

    @property
    def blocks_begun(self) -> int:
        """How many blocks have begun: tells two blocks of the same reply apart."""
        return self._blocks_begun

    @property
    def overflows(self) -> int:
        return self._splitter.overflows

    @property
    def block_id(self) -> str | None:
        """The id of the block being read, if any."""
        return self._begin.id if self._begin is not None else None

    @property
    def block_size(self) -> int:
        """The announced size of the block being read (0 when none)."""
        return self._begin.size if self._begin is not None else 0

    def cancel_block(self) -> None:
        """Gives up on the block being read: what is left of it, and its #END, are dropped
        without becoming lines, so old flash lines never reach the statistics."""
        self._cancelled = True

    def feed(self, chunk: bytes) -> list[bytes | Block]:
        out: list[bytes | Block] = []
        self._apply_cancel()
        position = 0
        while position < len(chunk):
            if self._begin is None:
                position = self._feed_lines(chunk, position, out)
            elif self._received < self._begin.size:
                take = min(self._begin.size - self._received, len(chunk) - position)
                if not self._skipping:
                    self._content += chunk[position : position + take]
                self._received += take
                position += take
            else:
                position = self._feed_end_line(chunk, position, out)
        return out

    def flush(self) -> list[bytes | Block]:
        """At a disconnect: a block in progress is reported incomplete, then the torn tail."""
        out: list[bytes | Block] = []
        self._apply_cancel()
        if self._begin is not None:
            end_line = bytes(self._end_line)
            if self._skipping:
                self._reset()
            else:
                out.append(self._finish(None, "connection lost inside the block"))
            out.extend(self._splitter.feed(end_line))
        out.extend(self._splitter.flush())
        return out

    def _apply_cancel(self) -> None:
        if self._cancelled:
            self._cancelled = False
            if self._begin is not None:
                self._skipping = True
                self._content.clear()

    def _reset(self) -> None:
        self._begin = None
        self._content.clear()
        self._end_line.clear()
        self._skipping = False
        self._received = 0

    def _feed_lines(self, chunk: bytes, position: int, out: list[bytes | Block]) -> int:
        # Feed the splitter up to the next newline only: if that line opens a block, the bytes
        # after it are content and must not reach the splitter.
        newline = chunk.find(b"\n", position)
        end = len(chunk) if newline < 0 else newline + 1
        for line in self._splitter.feed(chunk[position:end]):
            begin = parse_line(line) if line.startswith(b"#BEGIN ") else None
            if (
                isinstance(begin, DumpBegin)
                and begin.size <= MAX_BLOCK_BYTES
                and self._expects_block(begin.id)
            ):
                self._reset()
                self._begin = begin
                self._blocks_begun += 1
            else:
                out.append(line)
        return end

    def _feed_end_line(self, chunk: bytes, position: int, out: list[bytes | Block]) -> int:
        newline = chunk.find(b"\n", position)
        end = len(chunk) if newline < 0 else newline + 1
        self._end_line += chunk[position:end]
        if newline < 0 and len(self._end_line) <= _END_LINE_LIMIT:
            return end  # the line is not complete yet
        line = bytes(self._end_line)
        if line.endswith(b"\r\n"):
            line = line[:-2] + b"\n"
        marker = parse_line(line) if line.endswith(b"\n") else None
        assert self._begin is not None
        if self._skipping:
            self._begin_id_skipped = self._begin.id
            self._reset()  # an abandoned block: its #END goes too, anything else is data
            if not (isinstance(marker, DumpEnd) and marker.id == self._begin_id_skipped):
                self._feed_lines(line, 0, out)
            return end
        if isinstance(marker, DumpEnd) and marker.id == self._begin.id:
            out.append(self._finish(marker.crc32, ""))
            return end
        # Not the #END (a "#!" inside the block, live log after a cut): the block is lost and
        # the line is ordinary data again. It may even open the next block.
        out.append(self._finish(None, "no #END after the content"))
        self._feed_lines(line, 0, out)
        return end

    def _finish(self, crc32: int | None, problem: str) -> Block:
        assert self._begin is not None
        content = bytes(self._content)
        if not problem and crc32 != zlib.crc32(content):
            problem = f"CRC mismatch: #END says {crc32:08x}, content is {zlib.crc32(content):08x}"
        block = Block(
            self._begin.id, self._begin.filename, self._begin.size, content, crc32, problem
        )
        self._reset()
        return block
