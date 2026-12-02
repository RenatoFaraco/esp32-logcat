"""Writes conformance/stream_cases.tsv: continuity of the stream (lost lines, restarts...).

Usage (repository root): python conformance/make_stream_cases.py

The firmware numbers every line it keeps (seq, modulo 1e6), so a host can tell lost lines from
reordered ones, and a restart from a gap. The expectations are written by hand; no host is the
oracle. Only the kind of each notice is shared: its wording belongs to each host.

TSV columns: name, steps, notices, counters.
- steps, separated by spaces:
    C                  connected
    L:boot:seq:uptime  a log line
    S:boot:seq:uptime  a log line that may have been sitting in the native port's FIFO
    B                  the ROM banner (a raw line starting with "ESP-ROM:")
    I                  an invalid line
    R                  another raw line
    O                  a line cut by the splitter (overflow)
- notices: kinds in order, separated by spaces
- counters: name=value separated by spaces; a counter that is not listed is 0. Names: lost
  missed reordered restarts uptime_back seq_back reconnects overflows
Lines starting with '#' are comments.
"""

from pathlib import Path

OUT = Path(__file__).with_name("stream_cases.tsv")
COUNTERS = {
    "lost",
    "missed",
    "reordered",
    "restarts",
    "uptime_back",
    "seq_back",
    "reconnects",
    "overflows",
}
KINDS = {"gap", "missed", "reorder", "restart", "uptime_back", "seq_back"}


def log(seq: int, uptime: int = 1000, boot: int = 0) -> str:
    return f"L:{boot}:{seq}:{uptime}"


def stale(seq: int, uptime: int = 1000, boot: int = 0) -> str:
    return f"S:{boot}:{seq}:{uptime}"


# (name, steps, notices, counters)
CASES = [
    ("contiguous", [log(s, 1000 + s) for s in range(6)], "", ""),
    ("gap", [log(5), log(6), log(10), log(11)], "gap", "lost=3"),
    ("gap_of_one", [log(1), log(3)], "gap", "lost=1"),
    ("wrap_is_contiguous", [log(999_998), log(999_999), log(0), log(1)], "", ""),
    ("gap_across_the_wrap", [log(999_999), log(2)], "gap", "lost=2"),
    (
        "late_line_undoes_the_loss",
        [log(10), log(12), log(11), log(13)],
        "gap reorder",
        "reordered=1",
    ),
    ("late_line_never_reported_lost", [log(10), log(11), log(10)], "reorder", "reordered=1"),
    ("duplicate_is_a_reorder", [log(7), log(7)], "reorder", "reordered=1"),
    (
        "only_the_last_32_losses_can_be_undone",
        [log(0), log(101), log(100), log(70), log(69), log(68)],
        "gap reorder reorder reorder seq_back",
        "lost=97 reordered=3 seq_back=1",
    ),
    ("reorder_window_edge", [log(100), log(68)], "reorder", "reordered=1"),
    ("past_the_reorder_window", [log(100), log(67)], "seq_back", "seq_back=1"),
    # 137 read as 37 (no checksum, ADR-007): reported, never counted as a million lost lines.
    (
        "corrupted_seq",
        [log(136, 5000), log(37, 5010), log(138, 5020)],
        "seq_back gap",
        "seq_back=1 lost=1",
    ),
    # ---------------------------------------------------------------- restarts
    ("restart", [log(500, 60_000), log(0, 250), log(1, 260)], "restart", "restarts=1"),
    ("restart_early_is_not_a_reorder", [log(5, 3000), log(0, 250)], "restart", "restarts=1"),
    (
        "restart_past_the_window_with_uptime_a_little_back",
        [log(49, 400), log(0, 300)],
        "restart",
        "restarts=1",
    ),
    (
        "restart_by_boot_change",
        [log(40, 5000, 1), log(41, 5001, 2)],
        "restart",
        "restarts=1",
    ),
    (
        "restart_by_rom_banner",
        [log(8, 380), log(9, 390), "B", log(0, 300), log(1, 310)],
        "restart",
        "restarts=1",
    ),
    ("banner_before_any_line_is_not_a_restart", ["B", log(0, 30), log(1, 31)], "", ""),
    (
        "restart_forgets_the_losses",
        [log(1), log(3), "B", log(2), log(3)],
        "gap restart",
        "lost=1 restarts=1",
    ),
    # ---------------------------------------------------------------- uptime
    ("uptime_back_in_sequence", [log(1, 90_000), log(2, 10_000)], "uptime_back", "uptime_back=1"),
    ("uptime_back_exactly_the_tolerance", [log(1, 5000), log(2, 4000)], "", ""),
    (
        "uptime_back_over_the_tolerance",
        [log(1, 5000), log(2, 3999)],
        "uptime_back",
        "uptime_back=1",
    ),
    ("uptime_wrap", [log(1, 0xFFFF_FFF0), log(2, 5)], "", ""),
    # ---------------------------------------------------------------- connections
    ("first_connection_is_not_a_reconnect", ["C", log(1)], "", ""),
    ("reconnect_is_not_a_loss", ["C", log(1), "C", log(50)], "", "reconnects=1"),
    (
        "cable_out_and_back",
        ["C", log(110, 4030), "C", log(140, 34_030), log(141, 35_030)],
        "",
        "reconnects=1",
    ),
    (
        "reset_while_disconnected",
        ["C", log(109, 3030), log(110, 4030), "C", log(107, 1030), log(108, 1034)],
        "restart",
        "reconnects=1 restarts=1",
    ),
    (
        "reset_while_disconnected_ran_longer",
        ["C", log(110, 4030), "C", log(5, 900_000)],
        "restart",
        "reconnects=1 restarts=1",
    ),
    (
        "reset_while_disconnected_logged_more",
        ["C", log(110, 4030), "C", log(150, 2000)],
        "restart",
        "reconnects=1 restarts=1",
    ),
    (
        "reset_while_disconnected_new_boot",
        ["C", log(110, 4030), "C", log(111, 9000, 1)],
        "restart",
        "reconnects=1 restarts=1",
    ),
    (
        "reset_while_disconnected_same_seq",
        ["C", log(110, 4030), "C", log(110, 9000)],
        "restart",
        "reconnects=1 restarts=1",
    ),
    (
        "banner_before_the_reconnect",
        ["C", log(110, 4030), "B", "C", log(111, 9000)],
        "restart",
        "reconnects=1 restarts=1",
    ),
    (
        "reconnect_forgets_the_losses",
        ["C", log(1), log(3), "C", log(4), log(2)],
        "gap reorder",
        "lost=1 reordered=1 reconnects=1",
    ),
    (
        "dropped_twice_before_any_line",
        ["C", log(110, 4030), "C", "C", log(3, 27), log(4, 27)],
        "restart",
        "reconnects=2 restarts=1",
    ),
    # ---------------------------------------------------------------- the native port's FIFO
    (
        "missed_before_the_connection",
        ["C", stale(34), log(51), log(60)],
        "missed gap",
        "missed=16 lost=8",
    ),
    ("no_stale_line_means_a_loss", ["C", log(1), log(2), log(9)], "gap", "lost=6"),
    ("file_has_no_connection", [log(1), log(5)], "gap", "lost=3"),
    # ---------------------------------------------------------------- the rest of the stream
    ("other_lines_do_not_break_it", [log(1), "I", "R", "I", log(2)], "", ""),
    ("overflow_is_counted", [log(1), "O", log(2)], "", "overflows=1"),
]


def render() -> str:
    names = [case[0] for case in CASES]
    assert len(names) == len(set(names)), "case names must be unique"
    rows = [
        "# Generated by conformance/make_stream_cases.py: edit that file, not this one.",
        "# version: 1 (continuity of the stream)",
        f"# cases: {len(CASES)}",
        "# name\tsteps\tnotices\tcounters",
    ]
    for name, steps, notices, counters in CASES:
        assert set(notices.split()) <= KINDS, name
        assert {item.split("=")[0] for item in counters.split()} <= COUNTERS, name
        rows.append("\t".join([name, " ".join(steps), notices, counters]))
    return "\n".join(rows) + "\n"


def main() -> None:
    OUT.write_text(render(), encoding="ascii", newline="\n")
    print(f"{OUT}: {len(CASES)} cases")


if __name__ == "__main__":
    main()
