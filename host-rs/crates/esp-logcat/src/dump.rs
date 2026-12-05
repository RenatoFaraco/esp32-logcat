//! `esp-logcat dump`: the log files of the flash, saved on the PC (PRD rust-host RH-6).
//!
//! The device sends one block per file (`log dump`, wire-format section 3). Only a block closed
//! by an `#END` whose CRC matches goes to the disk; the others are reported and left out. The
//! files go into a new directory: nothing that exists is ever written over.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::console::Reply;

/// Names Windows keeps for devices, with or without an extension.
const RESERVED: [&str; 4] = ["CON", "PRN", "AUX", "NUL"];

/// Why a block name cannot be a file name here. `None`: it can.
#[must_use]
pub fn unsafe_name(name: &str) -> Option<&'static str> {
    let valid = !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if !valid || name.starts_with('.') {
        return Some("not a plain file name");
    }
    // Windows drops a final dot: `a.` would be written as `a`.
    if name.ends_with('.') {
        return Some("ends with a dot");
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    let numbered = ["COM", "LPT"].iter().any(|device| {
        stem.strip_prefix(device)
            .is_some_and(|rest| rest.len() == 1 && rest.bytes().all(|byte| byte.is_ascii_digit()))
    });
    if RESERVED.contains(&stem.as_str()) || numbered {
        return Some("a device name on Windows");
    }
    None
}

/// The directory a dump goes to when none is given: `dump-YYYYMMDD-HHMMSS`.
#[must_use]
pub fn default_dir(date: (u16, u8, u8), time: (u8, u8, u8)) -> PathBuf {
    let ((year, month, day), (hour, minute, second)) = (date, time);
    PathBuf::from(format!(
        "dump-{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}"
    ))
}

/// What happened to one block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Saved {
    /// Written, with its size.
    Written(PathBuf, u64),
    /// Not written, and why.
    Skipped(String, String),
}

/// Writes the good blocks of `reply` into `dir`, which is created when the first one is
/// written. A name seen twice (in any case: Windows does not tell them apart) is written once.
///
/// # Errors
/// When the directory or a file cannot be created or written. What was written before stays.
pub fn save(reply: &Reply, dir: &Path) -> io::Result<Vec<Saved>> {
    let mut saved = Vec::new();
    let mut names: Vec<String> = Vec::new();
    for block in &reply.blocks {
        let name = &block.block.name;
        if let Some(problem) = &block.problem {
            saved.push(Saved::Skipped(name.clone(), problem.clone()));
            continue;
        }
        if let Some(why) = unsafe_name(name) {
            saved.push(Saved::Skipped(name.clone(), format!("{why}: not saved")));
            continue;
        }
        let folded = name.to_ascii_lowercase();
        if names.contains(&folded) {
            saved.push(Saved::Skipped(
                name.clone(),
                "sent twice: saved once".to_owned(),
            ));
            continue;
        }
        names.push(folded);
        if saved.iter().all(|done| !matches!(done, Saved::Written(..))) {
            // The parents may exist; the directory itself is new, or this is not a new dump.
            if let Some(parent) = dir.parent().filter(|parent| !parent.as_os_str().is_empty()) {
                fs::create_dir_all(parent)?;
            }
            fs::create_dir(dir)?;
        }
        let path = dir.join(name);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        file.write_all(&block.block.content)?;
        file.sync_all()?;
        saved.push(Saved::Written(path, block.block.size));
    }
    Ok(saved)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::console::{Exchange, RequestIds};
    use crate::pipeline::Pipeline;
    use logcat_wire::crc::crc32;
    use std::time::Duration;

    #[test]
    fn names_that_are_not_files_here() {
        for name in [
            "log_000.txt",
            "ram",
            "a-b_c.d",
            "CONSOLE.txt",
            "COM10",
            "nul_x",
        ] {
            assert_eq!(unsafe_name(name), None, "{name}");
        }
        for name in [
            "CON", "con.txt", "NUL", "Aux.log", "PRN", "COM1", "com9.txt", "LPT3", "a.", "..",
            ".hidden", "a/b", "a\\b", "", "a b",
        ] {
            assert!(unsafe_name(name).is_some(), "{name}");
        }
    }

    #[test]
    fn the_default_directory_has_the_time() {
        let dir = default_dir((2026, 12, 5), (9, 7, 3));
        assert_eq!(dir, PathBuf::from("dump-20261205-090703"));
    }

    /// A reply of `log dump` with these blocks: (name, content, good CRC).
    fn dumped(blocks: &[(&str, &[u8], bool)]) -> Reply {
        let mut wire = Vec::new();
        for (name, content, good) in blocks {
            let crc = if *good { crc32(0, content) } else { 0 };
            wire.extend(format!("#BEGIN 7 {name} {}\n", content.len()).into_bytes());
            wire.extend_from_slice(content);
            wire.extend(format!("#END 7 {crc:08x}\n").into_bytes());
        }
        wire.extend(b"#. 7 ok\n");
        let mut exchange = Exchange::new(RequestIds::starting_at(7));
        let mut pipeline = Pipeline::console(None);
        exchange.start("log dump", Duration::ZERO).unwrap();
        let events = pipeline.feed_framed(&wire, |id| exchange.expects(id));
        let mut replies = Vec::new();
        for event in &events {
            replies.extend(exchange.observe(event, Duration::ZERO).0);
        }
        replies.pop().unwrap()
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("esp-logcat-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn only_good_blocks_are_written() {
        let reply = dumped(&[
            ("log_000.txt", b"a\n", true),
            ("log_001.txt", b"b\n", false),
            ("CON", b"c\n", true),
            ("log_002.txt", b"d\xff\x00", true),
            ("LOG_000.TXT", b"e\n", true),
        ]);
        let dir = scratch("good");
        let saved = save(&reply, &dir).unwrap();
        assert_eq!(
            saved,
            [
                Saved::Written(dir.join("log_000.txt"), 2),
                Saved::Skipped(
                    "log_001.txt".to_owned(),
                    "CRC mismatch: #END says 00000000, content is f6c7f2c4".to_owned()
                ),
                Saved::Skipped(
                    "CON".to_owned(),
                    "a device name on Windows: not saved".to_owned()
                ),
                Saved::Written(dir.join("log_002.txt"), 3),
                Saved::Skipped(
                    "LOG_000.TXT".to_owned(),
                    "sent twice: saved once".to_owned()
                ),
            ]
        );
        assert_eq!(fs::read(dir.join("log_000.txt")).unwrap(), b"a\n");
        assert_eq!(fs::read(dir.join("log_002.txt")).unwrap(), b"d\xff\x00");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn nothing_good_makes_no_directory() {
        let reply = dumped(&[("log_000.txt", b"a\n", false)]);
        let dir = scratch("none");
        let saved = save(&reply, &dir).unwrap();
        assert_eq!(saved.len(), 1);
        assert!(!dir.exists());
    }

    #[test]
    fn an_existing_directory_is_not_written_into() {
        let reply = dumped(&[("log_000.txt", b"new\n", true)]);
        let dir = scratch("exists");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("log_000.txt"), b"old\n").unwrap();
        let error = save(&reply, &dir).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(dir.join("log_000.txt")).unwrap(), b"old\n");
        fs::remove_dir_all(&dir).unwrap();
    }
}
