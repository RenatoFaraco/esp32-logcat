//! Lines and notices as text, with the colors of `adb logcat`. Device text is data: what acts on
//! the terminal or on the layout is shown as an ASCII escape, in its own style. Without the
//! colors, a line is what the device wrote (`conformance/screen_cases.tsv`): colors change,
//! content does not.
//!
//! The palette is the Python host's (`host/src/esp_logcat/render.py`). Bright blue for D because
//! plain blue is below 3:1 contrast on the default dark Windows Terminal scheme; V keeps the
//! terminal's own color.

use std::fmt::Write as _;

use anstyle::{AnsiColor, Effects, Style};
use logcat_serial::PortInfo;
use logcat_wire::line::{IdfLine, Level, Line, LogLine};
use logcat_wire::reply::Reply;
use logcat_wire::session::Timestamp;
use unicode_general_category::{GeneralCategory, get_general_category};

use crate::pipeline::NoticeKind;

/// A piece of text in one style.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    /// How it looks.
    pub style: Style,
    /// What it says.
    pub text: String,
}

/// Text in styles.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Styled(pub Vec<Span>);

impl Styled {
    /// Adds text of this program in a style.
    pub fn push(&mut self, text: impl Into<String>, style: Style) {
        let text = text.into();
        if !text.is_empty() {
            self.0.push(Span { style, text });
        }
    }

    /// Text from outside this program, escaped where it must not reach the terminal.
    pub fn device(&mut self, text: &str, style: Style) {
        let mut run = String::new();
        let mut escaping = false;
        for char in text.chars() {
            let escape = needs_escape(char);
            if escape != escaping {
                self.push(std::mem::take(&mut run), run_style(escaping, style));
                escaping = escape;
            }
            if escape {
                push_escape(&mut run, char);
            } else {
                run.push(char);
            }
        }
        self.push(run, run_style(escaping, style));
    }

    /// The text without its styles.
    #[must_use]
    pub fn plain(&self) -> String {
        self.0.iter().map(|span| span.text.as_str()).collect()
    }

    /// The text with ANSI codes for its styles.
    #[must_use]
    pub fn ansi(&self) -> String {
        let mut out = String::new();
        for Span { style, text } in &self.0 {
            // Writing to a String cannot fail.
            let _ = write!(out, "{}{text}{}", style.render(), style.render_reset());
        }
        out
    }
}

const fn color(color: AnsiColor) -> Style {
    Style::new().fg_color(Some(anstyle::Color::Ansi(color)))
}

const DIM: Style = Style::new().effects(Effects::DIMMED);
const HEADER_STYLE: Style = DIM;
const MARKER_STYLE: Style = DIM;
const PC_TIME_STYLE: Style = DIM;
const RAW_STYLE: Style = DIM;
const REPLY_STYLE: Style = color(AnsiColor::Cyan);
const REPLY_ERROR_STYLE: Style = color(AnsiColor::Red).effects(Effects::BOLD);
const DUMP_STYLE: Style = color(AnsiColor::Magenta).effects(Effects::DIMMED);
const INVALID_STYLE: Style = color(AnsiColor::Red);
const INVALID_LABEL_STYLE: Style =
    color(AnsiColor::Red).effects(Effects::BOLD.insert(Effects::INVERT));
const ESCAPE_STYLE: Style = Style::new().effects(Effects::DIMMED.insert(Effects::INVERT));
const YELLOW: Style = color(AnsiColor::Yellow);
/// The summary at the end.
pub const SUMMARY_STYLE: Style = DIM;
/// What the device writes ends with this when the message was cut.
const TRUNCATION_MARK: &str = "...";

fn run_style(escaping: bool, style: Style) -> Style {
    if escaping { ESCAPE_STYLE } else { style }
}

/// The color of a level, as in `adb logcat`.
#[must_use]
pub fn level_style(level: Level) -> Style {
    match level {
        Level::Error => color(AnsiColor::Red),
        Level::Warn => color(AnsiColor::Yellow),
        Level::Info => color(AnsiColor::Green),
        Level::Debug => color(AnsiColor::BrightBlue),
        Level::Verbose => Style::new(),
    }
}

fn notice_style(kind: NoticeKind) -> Style {
    match kind {
        NoticeKind::Disconnected
        | NoticeKind::Gap
        | NoticeKind::Restart
        | NoticeKind::UptimeBack
        | NoticeKind::SeqBack
        | NoticeKind::Overflow
        | NoticeKind::SaveFailed => YELLOW,
        NoticeKind::Reorder => YELLOW.effects(Effects::DIMMED),
        NoticeKind::Connected
        | NoticeKind::Waiting
        | NoticeKind::Missed
        | NoticeKind::Filter
        | NoticeKind::Source => DIM,
    }
}

/// A line as the device wrote it, without its newline: the colors, and the PC time column of
/// `--time` when there is one.
#[must_use]
pub fn styled(line: &Line, time: Option<&Timestamp>) -> Styled {
    let mut out = Styled::default();
    if let Some(time) = time {
        out.push(format!("{} ", time.time_of_day()), PC_TIME_STYLE);
    }
    match line {
        Line::Log(line) => log(&mut out, line),
        Line::Idf(IdfLine {
            level,
            timestamp_ms,
            tag,
            msg,
        }) => {
            // The level's color without bold: lines logged before the hook.
            let style = level_style(*level);
            out.push(format!("{} ({timestamp_ms}) ", level.letter()), style);
            out.device(tag, style);
            out.push(": ", style);
            out.device(msg, style);
        }
        Line::Raw(text) => out.device(text, RAW_STYLE),
        Line::Invalid { reason, raw } => {
            out.push(format!("!! {}:", reason.name()), INVALID_LABEL_STYLE);
            out.push(" ", Style::new());
            let raw = raw.strip_suffix(b"\n").unwrap_or(raw);
            // Bytes, not text: anything but printable ASCII is escaped.
            let mut run = String::new();
            let mut escaping = false;
            for &byte in raw {
                let char = char::from(byte);
                let escape = !(char == ' ' || char.is_ascii_graphic());
                if escape != escaping {
                    out.push(std::mem::take(&mut run), run_style(escaping, INVALID_STYLE));
                    escaping = escape;
                }
                if escape {
                    push_escape(&mut run, char);
                } else {
                    run.push(char);
                }
            }
            out.push(run, run_style(escaping, INVALID_STYLE));
        }
        Line::Reply(reply) => self::reply(&mut out, reply),
    }
    out
}

/// A line as the device wrote it, without its newline and without colors.
#[must_use]
pub fn line(line: &Line) -> String {
    styled(line, None).plain()
}

fn log(out: &mut Styled, line: &LogLine) {
    let LogLine {
        boot,
        seq,
        uptime_ms,
        ..
    } = line;
    let style = level_style(line.level);
    let bold = style.effects(Effects::BOLD);
    out.push(format!("{boot:04}:{seq:06} {uptime_ms:010} "), HEADER_STYLE);
    out.push(line.level.letter().to_string(), bold);
    out.push(" ", Style::new());
    out.device(&line.tag, bold);
    out.push(": ", style);
    match line.msg.strip_suffix(TRUNCATION_MARK) {
        Some(msg) if line.truncated => {
            out.device(msg, style);
            out.push(TRUNCATION_MARK, MARKER_STYLE);
        }
        _ => out.device(&line.msg, style),
    }
}

fn reply(out: &mut Styled, line: &Reply) {
    match line {
        Reply::Data { id, fields } => {
            out.push("#> ", REPLY_STYLE);
            let mut text = id.to_string();
            for (key, value) in fields {
                // Writing to a String cannot fail.
                let _ = write!(text, " {key}={value}");
            }
            out.device(&text, REPLY_STYLE);
        }
        Reply::End { id, code, .. } if code == "ok" => {
            out.push("#. ", REPLY_STYLE);
            out.device(&format!("{id} ok"), REPLY_STYLE);
        }
        Reply::End { id, code, text } => {
            out.push("#! ", REPLY_ERROR_STYLE);
            let detail = if text.is_empty() {
                format!("{id} {code}")
            } else {
                format!("{id} {code} {text}")
            };
            out.device(&detail, REPLY_ERROR_STYLE);
        }
        Reply::DumpBegin { id, name, size } => {
            out.push("#BEGIN ", DUMP_STYLE);
            out.device(&format!("{id} {name}"), DUMP_STYLE);
            out.push(format!(" {size}"), DUMP_STYLE);
        }
        Reply::DumpEnd { id, crc32 } => {
            out.push("#END ", DUMP_STYLE);
            out.device(&id.to_string(), DUMP_STYLE);
            out.push(format!(" {crc32:08x}"), DUMP_STYLE);
        }
    }
}

/// A notice about the stream, as `-- text --`. It may quote the system's error.
#[must_use]
pub fn styled_notice(kind: NoticeKind, text: &str) -> Styled {
    let style = notice_style(kind);
    let mut out = Styled::default();
    out.push("-- ", style);
    out.device(text, style);
    out.push(" --", style);
    out
}

/// A notice about the stream, as `-- text --`, without colors.
#[must_use]
pub fn notice(text: &str) -> String {
    styled_notice(NoticeKind::Filter, text).plain()
}

/// A port, for a list of them.
#[must_use]
pub fn port(port: &PortInfo) -> String {
    let usb = port
        .usb
        .map_or("-".to_owned(), |(vid, pid)| format!("{vid:04X}:{pid:04X}"));
    let serial = port
        .serial_number
        .as_ref()
        .map(|number| format!("SER={number}"));
    let kind = port
        .is_native()
        .then(|| "native USB-Serial-JTAG".to_owned());
    let fields = [
        Some(port.device.clone()),
        Some(usb),
        serial,
        kind,
        Some(port.description.clone()),
    ];
    let fields: Vec<String> = fields
        .into_iter()
        .flatten()
        .filter(|field| !field.is_empty())
        .collect();
    // The description comes from the USB device.
    escaped(&fields.join("  "))
}

/// Any text that did not come from this program.
#[must_use]
pub fn escaped(text: &str) -> String {
    let mut out = Styled::default();
    out.device(text, Style::new());
    out.plain()
}

fn needs_escape(char: char) -> bool {
    if char.is_ascii() {
        return char.is_ascii_control();
    }
    matches!(
        get_general_category(char),
        GeneralCategory::Control
            | GeneralCategory::Format
            | GeneralCategory::LineSeparator
            | GeneralCategory::ParagraphSeparator
    )
}

fn push_escape(out: &mut String, char: char) {
    let code = u32::from(char);
    // Writing to a String cannot fail.
    let _ = match code {
        0..=0xFF => write!(out, "\\x{code:02x}"),
        0x100..=0xFFFF => write!(out, "\\u{code:04X}"),
        _ => write!(out, "\\U{code:08X}"),
    };
}

#[cfg(test)]
mod tests {
    use logcat_wire::line::classify;

    use super::*;

    fn spans(data: &[u8]) -> Vec<(Style, String)> {
        styled(&classify(data), None)
            .0
            .into_iter()
            .map(|span| (span.style, span.text))
            .collect()
    }

    #[test]
    fn a_log_line_in_the_color_of_its_level() {
        let green = level_style(Level::Info);
        assert_eq!(
            spans(b"0000:000001 0000000010 I APP: hi\n"),
            [
                (DIM, "0000:000001 0000000010 ".to_owned()),
                (green.effects(Effects::BOLD), "I".to_owned()),
                (Style::new(), " ".to_owned()),
                (green.effects(Effects::BOLD), "APP".to_owned()),
                (green, ": ".to_owned()),
                (green, "hi".to_owned()),
            ]
        );
    }

    #[test]
    fn each_level_has_the_color_of_adb_logcat() {
        let colors: Vec<Option<anstyle::Color>> = "EWIDV"
            .bytes()
            .filter_map(Level::from_letter)
            .map(|level| level_style(level).get_fg_color())
            .collect();
        let ansi = |color| Some(anstyle::Color::Ansi(color));
        assert_eq!(
            colors,
            [
                ansi(AnsiColor::Red),
                ansi(AnsiColor::Yellow),
                ansi(AnsiColor::Green),
                ansi(AnsiColor::BrightBlue),
                None
            ]
        );
    }

    #[test]
    fn escapes_have_their_own_style() {
        assert_eq!(
            spans(b"I (1) T: a\x07b\n"),
            [
                (level_style(Level::Info), "I (1) ".to_owned()),
                (level_style(Level::Info), "T".to_owned()),
                (level_style(Level::Info), ": ".to_owned()),
                (level_style(Level::Info), "a".to_owned()),
                (ESCAPE_STYLE, "\\x07".to_owned()),
                (level_style(Level::Info), "b".to_owned()),
            ]
        );
    }

    #[test]
    fn the_cut_mark_is_dim() {
        let msg = format!("{}...", "x".repeat(124));
        let line = format!("0000:000001 0000000010 W APP: {msg}\n");
        let got = spans(line.as_bytes());
        assert_eq!(got.last(), Some(&(MARKER_STYLE, "...".to_owned())));
    }

    #[test]
    fn invalid_lines_and_raw_text() {
        assert_eq!(
            spans(b"0000:000001 0000000010 I APP: a\x01"),
            [
                (INVALID_LABEL_STYLE, "!! torn:".to_owned()),
                (Style::new(), " ".to_owned()),
                (INVALID_STYLE, "0000:000001 0000000010 I APP: a".to_owned()),
                (ESCAPE_STYLE, "\\x01".to_owned()),
            ]
        );
        assert_eq!(spans(b"ESP-ROM:x\n"), [(RAW_STYLE, "ESP-ROM:x".to_owned())]);
    }

    #[test]
    fn the_pc_time_comes_first_and_dim() {
        let time = Timestamp::new((2026, 11, 8), (10, 15, 2), 120).unwrap();
        let got = styled(&classify(b"x\n"), Some(&time));
        assert_eq!(got.0.first().map(|span| span.style), Some(PC_TIME_STYLE));
        assert_eq!(got.plain(), "10:15:02.120 x");
    }

    #[test]
    fn notices_by_kind() {
        let lost = styled_notice(NoticeKind::Gap, "3 lines lost");
        assert_eq!(lost.plain(), "-- 3 lines lost --");
        assert!(lost.0.iter().all(|span| span.style == YELLOW));
        assert!(
            styled_notice(NoticeKind::Connected, "x")
                .0
                .iter()
                .all(|span| span.style == DIM)
        );
    }

    #[test]
    fn ansi_codes_around_each_span() {
        let text = styled_notice(NoticeKind::Gap, "x").ansi();
        assert_eq!(text, "\x1b[33m-- \x1b[0m\x1b[33mx\x1b[0m\x1b[33m --\x1b[0m");
        assert_eq!(
            Styled(vec![Span {
                style: Style::new(),
                text: "a".to_owned()
            }])
            .ansi(),
            "a"
        );
    }
}
