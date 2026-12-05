//! The shell against a fake device that answers what is written to it: no board.

#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use std::collections::VecDeque;
use std::io::Cursor;
use std::sync::atomic::AtomicBool;

use logcat_serial::{Bus, Link, Options, PortInfo};
use logcat_wire::crc::crc32;

use super::*;
use crate::console::RequestIds;

/// What the device answers to `<id> <command>`.
type Answer = dyn Fn(u16, &str) -> Vec<u8> + Send + Sync;

#[derive(Default)]
struct Device {
    /// Bytes waiting to be read.
    output: VecDeque<u8>,
    /// The request lines written to it.
    written: Vec<String>,
}

#[derive(Clone)]
struct Fake {
    device: Arc<Mutex<Device>>,
    answer: Arc<Answer>,
}

impl Fake {
    fn new(before: &[u8], answer: impl Fn(u16, &str) -> Vec<u8> + Send + Sync + 'static) -> Self {
        let device = Device {
            output: before.iter().copied().collect(),
            ..Device::default()
        };
        Self {
            device: Arc::new(Mutex::new(device)),
            answer: Arc::new(answer),
        }
    }

    fn written(&self) -> Vec<String> {
        self.device.lock().unwrap().written.clone()
    }
}

impl Bus for Fake {
    type Link = Self;

    fn ports(&mut self) -> Vec<PortInfo> {
        Vec::new()
    }

    fn open(&mut self, _: &str, _: u32) -> io::Result<Self> {
        Ok(self.clone())
    }
}

impl Link for Fake {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut device = self.device.lock().unwrap();
        if device.output.is_empty() {
            drop(device);
            thread::sleep(Duration::from_millis(5));
            return Ok(0);
        }
        let count = buffer.len().min(device.output.len());
        for (slot, byte) in buffer.iter_mut().zip(device.output.drain(..count)) {
            *slot = byte;
        }
        Ok(count)
    }

    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        let line = String::from_utf8(data.to_vec()).unwrap();
        let (id, command) = line.trim_end().split_once(' ').unwrap();
        let answer = (self.answer)(id.parse().unwrap(), command);
        let mut device = self.device.lock().unwrap();
        device.written.push(line);
        device.output.extend(answer);
        Ok(())
    }

    fn set_dtr(&mut self, _: bool) -> io::Result<()> {
        Ok(())
    }

    fn set_rts(&mut self, _: bool) -> io::Result<()> {
        Ok(())
    }
}

/// What was printed, as `out:` and `err:` lines without colors.
#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<String>>>);

impl Printer for Recorder {
    fn out(&mut self, line: &Styled) {
        self.0.lock().unwrap().push(format!("out:{}", line.plain()));
    }

    fn err(&mut self, line: &Styled) {
        self.0.lock().unwrap().push(format!("err:{}", line.plain()));
    }
}

impl Recorder {
    fn lines(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }

    fn shared(&self) -> SharedPrinter {
        Arc::new(Mutex::new(self.clone()))
    }
}

fn ok(id: u16, _: &str) -> Vec<u8> {
    format!("#. {id} ok\n").into_bytes()
}

fn silent(_: u16, _: &str) -> Vec<u8> {
    Vec::new()
}

/// A shell on the fake device; with `logs`, the log lines are shown through `filter`.
fn shell(fake: &Fake, filter: &[&str], logs: Option<&Recorder>) -> Shell {
    let stop = Stop::default();
    let options = Options {
        port: "COM6".to_owned(),
        baud: 115_200,
        reset: false,
    };
    let transport = Transport::start(fake.clone(), options, stop.clone()).unwrap();
    let filter = Filter::parse(filter).unwrap();
    let exchange = Exchange::new(RequestIds::starting_at(7));
    Shell::start(
        transport,
        stop,
        exchange,
        filter,
        logs.map(Recorder::shared),
    )
    .unwrap()
}

fn words(text: &str) -> Vec<String> {
    text.split(' ').map(str::to_owned).collect()
}

#[test]
fn one_command_prints_its_reply() {
    let fake = Fake::new(b"", |id, _| {
        format!("#> {id} fw=1.2.0 chip=esp32c3\n#. {id} ok\n").into_bytes()
    });
    let shell = shell(&fake, &[], None);
    let printed = Recorder::default();
    let code = run_one(
        &shell,
        &words("info"),
        false,
        &printed.shared(),
        &Interrupt::default(),
    );
    assert_eq!(code, Ok(0));
    assert_eq!(printed.lines(), ["out:fw    1.2.0", "out:chip  esp32c3"]);
    assert_eq!(fake.written(), ["7 info\n"]);
}

#[test]
fn json_is_one_line() {
    let fake = Fake::new(b"", |id, _| format!("#! {id} busy\n").into_bytes());
    let shell = shell(&fake, &[], None);
    let printed = Recorder::default();
    let code = run_one(
        &shell,
        &words("log dump"),
        true,
        &printed.shared(),
        &Interrupt::default(),
    );
    assert_eq!(code, Ok(1));
    let lines = printed.lines();
    assert_eq!(lines.len(), 1);
    assert!(lines[0].starts_with(
        r#"out:{"id": 7, "command": "log dump", "ok": false, "blocks": [], "code": "busy", "elapsed_ms": "#
    ));
}

#[test]
fn a_command_is_one_line_of_ascii() {
    let fake = Fake::new(b"", ok);
    let shell = shell(&fake, &[], None);
    let reply = shell
        .request("log  level\nAPP\u{e9} D", &Interrupt::default())
        .unwrap();
    assert!(reply.ok());
    assert_eq!(fake.written(), ["7 log level APP? D\n"]);
}

#[test]
fn a_dump_block_is_read_and_checked() {
    let content = b"0000:000001 0000000010 I APP: a\n";
    let fake = Fake::new(b"", move |id, _| {
        let crc = crc32(0, content);
        let mut out = format!("#BEGIN {id} log_000.txt {}\n", content.len()).into_bytes();
        out.extend_from_slice(content);
        out.extend(format!("#END {id} {crc:08x}\n#. {id} ok\n").into_bytes());
        out
    });
    let shell = shell(&fake, &[], None);
    let printed = Recorder::default();
    let code = run_one(
        &shell,
        &words("log dump"),
        false,
        &printed.shared(),
        &Interrupt::default(),
    );
    assert_eq!(code, Ok(0));
    assert_eq!(
        printed.lines(),
        [
            "out:0000:000001 0000000010 I APP: a",
            "out:log_000.txt: 1 lines, 32 bytes, CRC ok"
        ]
    );
}

#[test]
fn reboot_is_done_by_the_restart() {
    let fake = Fake::new(b"", |id, _| {
        format!("#. {id} ok\nESP-ROM:esp32c3-api1-20210207\n").into_bytes()
    });
    let shell = shell(&fake, &[], None);
    let printed = Recorder::default();
    let code = run_one(
        &shell,
        &words("reboot"),
        false,
        &printed.shared(),
        &Interrupt::default(),
    );
    assert_eq!(code, Ok(0));
    assert_eq!(printed.lines(), ["out:ok: the device restarted"]);
}

#[test]
fn logs_go_through_the_filter_and_a_stray_reply_is_raw() {
    let before = b"0000:000001 0000000010 I APP: a\n0000:000002 0000000011 D NOISY: b\n#. 42 ok\n";
    let fake = Fake::new(before, ok);
    let logs = Recorder::default();
    let shell = shell(&fake, &["NOISY:S"], Some(&logs));
    let code = run_lines(
        &shell,
        Cursor::new("log sync\n"),
        &logs.shared(),
        &Interrupt::default(),
    );
    assert_eq!(code, Ok(0));
    let summary = shell.close();
    assert_eq!(
        logs.lines(),
        [
            "err:-- filter: NOISY:S --",
            "err:-- connected to COM6 --",
            "out:0000:000001 0000000010 I APP: a",
            "out:#. 42 ok",
            "out:ok",
        ]
    );
    assert!(summary.starts_with("4 lines, 2 log"), "{summary}");
    assert!(summary.ends_with(" | 1 hidden by filter"), "{summary}");
}

#[test]
fn lines_from_a_pipe() {
    let fake = Fake::new(b"", ok);
    let shell = shell(&fake, &[], None);
    let printed = Recorder::default();
    let input = "\u{feff}log  sync\r\n# a comment\n\n   \nnope\nhelp\nquit\nlog sync\n";
    let code = run_lines(
        &shell,
        Cursor::new(input),
        &printed.shared(),
        &Interrupt::default(),
    );
    assert_eq!(code, Ok(1), "the unknown command");
    assert_eq!(fake.written(), ["7 log sync\n"], "nothing after quit");
    let lines = printed.lines();
    assert_eq!(lines[0], "out:ok");
    assert_eq!(lines[1], "err:unknown command: nope (help lists them)");
    assert_eq!(lines[2], "out:commands (the shell adds the request id):");
    assert_eq!(lines.len(), 2 + HELP.lines().count());
}

/// Presses Ctrl+C as soon as a request waits.
fn press_ctrl_c(interrupt: &Arc<Interrupt>) -> thread::JoinHandle<()> {
    let interrupt = Arc::clone(interrupt);
    thread::spawn(move || {
        while !interrupt.hit() {
            thread::sleep(Duration::from_millis(10));
        }
    })
}

#[test]
fn ctrl_c_abandons_the_request_waiting() {
    // The first request gets no answer; the next ones are answered.
    let answered = Arc::new(AtomicBool::new(false));
    let fake = {
        let answered = Arc::clone(&answered);
        Fake::new(b"", move |id, command| {
            if answered.swap(true, Ordering::SeqCst) {
                ok(id, command)
            } else {
                Vec::new()
            }
        })
    };
    let shell = shell(&fake, &[], None);
    let interrupt = Arc::new(Interrupt::default());
    assert!(!interrupt.hit(), "nothing waits yet");
    // Ctrl+C once the request is written: the device got it, its answer does not come.
    let pressing = {
        let interrupt = Arc::clone(&interrupt);
        let fake = fake.clone();
        thread::spawn(move || {
            while fake.written().is_empty() {
                thread::sleep(Duration::from_millis(10));
            }
            while !interrupt.hit() {
                thread::sleep(Duration::from_millis(10));
            }
        })
    };
    let start = Instant::now();
    let interrupted = shell.request("info", &interrupt).unwrap_err();
    assert!(start.elapsed() < Duration::from_secs(1));
    pressing.join().unwrap();
    assert!(!interrupted.reply.ok());
    assert!(!interrupt.hit(), "nothing waits any more");
    let reply = shell.request("info", &interrupt).unwrap();
    assert!(reply.ok());
    assert_eq!(reply.id, 8);
    assert_eq!(fake.written(), ["7 info\n", "8 info\n"]);
}

/// A port that never opens.
struct Absent;

impl Bus for Absent {
    type Link = Fake;

    fn ports(&mut self) -> Vec<PortInfo> {
        Vec::new()
    }

    fn open(&mut self, _: &str, _: u32) -> io::Result<Fake> {
        Err(io::ErrorKind::NotFound.into())
    }
}

#[test]
fn ctrl_c_also_ends_the_wait_for_the_port() {
    let stop = Stop::default();
    let options = Options {
        port: "COM6".to_owned(),
        baud: 115_200,
        reset: false,
    };
    let transport = Transport::start(Absent, options, stop.clone()).unwrap();
    let exchange = Exchange::new(RequestIds::starting_at(7));
    let shell = Shell::start(transport, stop, exchange, Filter::default(), None).unwrap();
    let interrupt = Arc::new(Interrupt::default());
    let pressing = press_ctrl_c(&interrupt);
    let start = Instant::now();
    let interrupted = shell.request("info", &interrupt).unwrap_err();
    assert!(start.elapsed() < CONNECT_TIMEOUT / 2, "not the whole wait");
    pressing.join().unwrap();
    assert!(!interrupted.reply.ok());
}

#[test]
fn a_dump_cut_by_ctrl_c_keeps_its_good_blocks() {
    let content = b"0000:000001 0000000010 I APP: a\n";
    let fake = Fake::new(b"", move |id, _| {
        let crc = crc32(0, content);
        let mut out = format!("#BEGIN {id} log_000.txt {}\n", content.len()).into_bytes();
        out.extend_from_slice(content);
        out.extend(format!("#END {id} {crc:08x}\n#BEGIN {id} log_001.txt 999\n0000").into_bytes());
        out
    });
    let shell = shell(&fake, &[], None);
    let interrupt = Arc::new(Interrupt::default());
    // Ctrl+C once the first block has arrived.
    let pressing = {
        let interrupt = Arc::clone(&interrupt);
        let shared = Arc::clone(&shell.shared);
        thread::spawn(move || {
            // The second block has begun: the first is whole.
            while !matches!(shared.lock().pipeline.block(), Some((_, _, 2..))) {
                thread::sleep(Duration::from_millis(10));
            }
            while !interrupt.hit() {
                thread::sleep(Duration::from_millis(10));
            }
        })
    };
    let interrupted = shell.request("log dump", &interrupt).unwrap_err();
    pressing.join().unwrap();
    let blocks = &interrupted.reply.blocks;
    assert_eq!(blocks.len(), 1, "the block being read is lost");
    assert_eq!(blocks[0].block.name, "log_000.txt");
    assert_eq!(blocks[0].problem, None);
    assert_eq!(blocks[0].block.content, content);
}

#[test]
fn a_closed_shell_ends_its_reader_at_once() {
    let fake = Fake::new(b"0000:000001 0000000010 I APP: a\n0000:00", silent);
    let logs = Recorder::default();
    let shell = shell(&fake, &[], Some(&logs));
    assert!(shell.wait_connected(Duration::from_secs(1)));
    thread::sleep(Duration::from_millis(100));
    let start = Instant::now();
    let summary = shell.close();
    assert!(start.elapsed() < Duration::from_millis(500));
    // The torn half line was cut by the host: neither shown nor counted.
    assert!(summary.starts_with("1 lines"), "{summary}");
    assert!(!logs.lines().iter().any(|line| line.contains("torn")));
}
