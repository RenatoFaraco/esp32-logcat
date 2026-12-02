//! Lines and notices as plain text. Device text is data: what acts on the terminal or on the
//! layout is shown as an ASCII escape. The shared cases are in `conformance/screen_cases.tsv`.

use std::fmt::Write as _;

use logcat_serial::PortInfo;
use logcat_wire::line::{IdfLine, Line, LogLine};
use logcat_wire::reply::Reply;
use unicode_general_category::{GeneralCategory, get_general_category};

/// A line as the device wrote it, without its newline.
#[must_use]
pub fn line(line: &Line) -> String {
    match line {
        Line::Log(line) => log(line),
        Line::Idf(IdfLine {
            level,
            timestamp_ms,
            tag,
            msg,
        }) => {
            let (level, tag, msg) = (level.letter(), escaped(tag), escaped(msg));
            format!("{level} ({timestamp_ms}) {tag}: {msg}")
        }
        Line::Raw(text) => escaped(text),
        Line::Invalid { reason, raw } => {
            let raw = raw.strip_suffix(b"\n").unwrap_or(raw);
            let mut text = format!("!! {}: ", reason.name());
            for &byte in raw {
                let char = char::from(byte);
                if char == ' ' || char.is_ascii_graphic() {
                    text.push(char);
                } else {
                    escape(&mut text, char);
                }
            }
            text
        }
        Line::Reply(line) => escaped(&reply(line)),
    }
}

/// A notice about the stream, as `-- text --`. It may quote the system's error.
#[must_use]
pub fn notice(text: &str) -> String {
    format!("-- {} --", escaped(text))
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
    let mut out = String::with_capacity(text.len());
    for char in text.chars() {
        if needs_escape(char) {
            escape(&mut out, char);
        } else {
            out.push(char);
        }
    }
    out
}

fn log(line: &LogLine) -> String {
    let LogLine {
        boot,
        seq,
        uptime_ms,
        ..
    } = line;
    let (level, tag, msg) = (line.level.letter(), escaped(&line.tag), escaped(&line.msg));
    format!("{boot:04}:{seq:06} {uptime_ms:010} {level} {tag}: {msg}")
}

fn reply(line: &Reply) -> String {
    match line {
        Reply::Data { id, fields } => {
            let mut text = format!("#> {id}");
            for (key, value) in fields {
                // Writing to a String cannot fail.
                let _ = write!(text, " {key}={value}");
            }
            text
        }
        Reply::End { id, code, .. } if code == "ok" => format!("#. {id} ok"),
        Reply::End { id, code, text } if text.is_empty() => format!("#! {id} {code}"),
        Reply::End { id, code, text } => format!("#! {id} {code} {text}"),
        Reply::DumpBegin { id, name, size } => format!("#BEGIN {id} {name} {size}"),
        Reply::DumpEnd { id, crc32 } => format!("#END {id} {crc32:08x}"),
    }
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

fn escape(out: &mut String, char: char) {
    let code = u32::from(char);
    // Writing to a String cannot fail.
    let _ = match code {
        0..=0xFF => write!(out, "\\x{code:02x}"),
        0x100..=0xFFFF => write!(out, "\\u{code:04X}"),
        _ => write!(out, "\\U{code:08X}"),
    };
}
