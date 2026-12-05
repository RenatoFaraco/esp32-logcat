//! The transport on a fake bus: no port, no clock.

use std::collections::{HashMap, VecDeque};
use std::time::Instant;

use super::*;

#[derive(Default)]
struct State {
    ports: Vec<PortInfo>,
    busy: Vec<String>,
    /// Opening fails with this error, which is not about being absent or busy.
    open_error: Option<&'static str>,
    /// The ports once one is opened.
    ports_after_open: Option<Vec<PortInfo>>,
    /// What each read of a port gives; when it ends, the transport is stopped.
    reads: HashMap<String, VecDeque<io::Result<Vec<u8>>>>,
    opened: Vec<String>,
    open_links: usize,
    /// DTR and RTS writes, in order.
    lines: Vec<(&'static str, bool)>,
    /// `set_rts(true)` fails.
    rts_fails: bool,
    /// What was written to the ports.
    written: Vec<Vec<u8>>,
    /// The next write fails.
    write_fails: bool,
    pauses: Vec<Duration>,
    /// What happens on the n-th pause.
    on_pause: HashMap<usize, fn(&mut State)>,
    stop_at_pause: Option<usize>,
}

#[derive(Clone, Default)]
struct Fake {
    state: Arc<Mutex<State>>,
    stop: Stop,
}

struct FakeLink {
    fake: Fake,
    name: String,
}

impl Fake {
    fn new(ports: &[PortInfo]) -> Self {
        let fake = Self::default();
        fake.with(|state| state.ports = ports.to_vec());
        fake
    }

    fn with<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        change(&mut self.state.lock().unwrap())
    }

    fn reads(&self, port: &str, items: Vec<io::Result<Vec<u8>>>) {
        self.with(|state| state.reads.insert(port.to_owned(), items.into()));
    }

    /// Runs until the script ends and gives every event.
    fn run(&self, port: &str, reset: bool) -> Vec<Event> {
        self.run_writing(port, reset, &[]).0
    }

    /// Runs with `writes` waiting from the start, for the first connection: the events, and the
    /// result of each write.
    fn run_writing(
        &self,
        port: &str,
        reset: bool,
        writes: &[&str],
    ) -> (Vec<Event>, Vec<io::Result<()>>) {
        let writes: Vec<_> = writes.iter().map(|data| (*data, 1, QUEUED)).collect();
        self.run_writes(port, reset, &writes)
    }

    /// Runs with `writes` (data, connection, state) waiting from the start.
    fn run_writes(
        &self,
        port: &str,
        reset: bool,
        writes: &[(&str, u64, u8)],
    ) -> (Vec<Event>, Vec<io::Result<()>>) {
        let (out, events) = sync_channel(QUEUE);
        let (queue, pending) = sync_channel(WRITES);
        let results: Vec<_> = writes
            .iter()
            .map(|(data, generation, state)| {
                let (done, result) = sync_channel(1);
                let pending = Pending {
                    data: data.as_bytes().to_vec(),
                    done,
                    generation: *generation,
                    state: Arc::new(AtomicU8::new(*state)),
                };
                queue.try_send(pending).unwrap();
                result
            })
            .collect();
        let generation = Arc::new(AtomicU64::new(0));
        let reader = Reader {
            bus: self.clone(),
            options: Options {
                port: port.to_owned(),
                baud: 115_200,
                reset,
            },
            current: port.to_owned(),
            identity: None,
            stop: self.stop.clone(),
            out,
            writes: pending,
            generation: Arc::clone(&generation),
            connections: 0,
        };
        reader.run();
        assert_eq!(self.with(|state| state.open_links), 0, "a port left open");
        assert_eq!(
            generation.load(Ordering::SeqCst),
            0,
            "a port left marked open"
        );
        let results = results
            .into_iter()
            .map(|result| result.try_recv().unwrap_or_else(|_| Err(not_connected())))
            .collect();
        (events.into_iter().collect(), results)
    }
}

impl Bus for Fake {
    type Link = FakeLink;

    fn ports(&mut self) -> Vec<PortInfo> {
        self.with(|state| state.ports.clone())
    }

    fn open(&mut self, name: &str, baud: u32) -> io::Result<FakeLink> {
        assert_eq!(baud, 115_200);
        self.with(|state| {
            if let Some(text) = state.open_error {
                return Err(io::Error::other(text));
            }
            if let Some(ports) = state.ports_after_open.take() {
                state.ports = ports;
            }
            let there = state.ports.iter().any(|port| port.is_named(name));
            if !there || state.busy.iter().any(|busy| busy == name) {
                return Err(io::Error::new(io::ErrorKind::NotFound, "Acesso negado."));
            }
            state.opened.push(name.to_owned());
            state.open_links += 1;
            Ok(())
        })?;
        Ok(FakeLink {
            fake: self.clone(),
            name: name.to_owned(),
        })
    }

    fn pause(&mut self, stop: &Stop, time: Duration) {
        self.with(|state| {
            state.pauses.push(time);
            let count = state.pauses.len();
            assert!(count < 50, "trying forever");
            if let Some(change) = state.on_pause.remove(&count) {
                change(state);
            }
            if state.stop_at_pause == Some(count) {
                stop.set();
            }
        });
    }
}

impl Link for FakeLink {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let next = self
            .fake
            .with(|state| state.reads.get_mut(&self.name)?.pop_front());
        let Some(item) = next else {
            self.fake.stop.set();
            return Ok(0);
        };
        let data = item?;
        buffer[..data.len()].copy_from_slice(&data);
        Ok(data.len())
    }

    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        self.fake.with(|state| {
            if std::mem::take(&mut state.write_fails) {
                return Err(io::Error::other("gone"));
            }
            state.written.push(data.to_vec());
            Ok(())
        })
    }

    fn set_dtr(&mut self, on: bool) -> io::Result<()> {
        self.fake.with(|state| state.lines.push(("dtr", on)));
        Ok(())
    }

    fn set_rts(&mut self, on: bool) -> io::Result<()> {
        self.fake.with(|state| {
            state.lines.push(("rts", on));
            if on && state.rts_fails {
                return Err(io::Error::other("gone"));
            }
            Ok(())
        })
    }
}

impl Drop for FakeLink {
    fn drop(&mut self) {
        self.fake.with(|state| state.open_links -= 1);
    }
}

fn native(device: &str, mac: &str) -> PortInfo {
    PortInfo {
        device: device.to_owned(),
        usb: Some((0x303A, 0x1001)),
        serial_number: Some(mac.to_owned()),
        ..PortInfo::default()
    }
}

fn bridge(device: &str, place: &str) -> PortInfo {
    PortInfo {
        device: device.to_owned(),
        usb: Some((0x1A86, 0x7522)),
        location: Some(place.to_owned()),
        ..PortInfo::default()
    }
}

const MAC: &str = "80:53:E0:0A:5D:AC";

fn bytes(data: &str) -> io::Result<Vec<u8>> {
    Ok(data.as_bytes().to_vec())
}

fn gone() -> io::Result<Vec<u8>> {
    Err(io::Error::other("gone"))
}

/// The events in words: bytes as they are, the others as the screen shows them.
fn words(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .map(|event| match event {
            Event::Bytes(data) => String::from_utf8(data.clone()).unwrap(),
            other => other.to_string(),
        })
        .collect()
}

#[test]
fn connects_and_gives_the_bytes() {
    let fake = Fake::new(&[native("COM6", MAC)]);
    fake.reads("COM6", vec![bytes("a"), bytes(""), bytes("b")]);
    let events = fake.run("COM6", false);
    assert_eq!(words(&events), ["connected to COM6", "a", "b"]);
    assert_eq!(fake.with(|state| state.lines.clone()), []);
}

#[test]
fn the_reset_pulse_writes_dtr_after_each_rts() {
    let fake = Fake::new(&[native("COM6", MAC)]);
    fake.run("COM6", true);
    fake.with(|state| {
        assert_eq!(
            state.lines,
            [
                ("dtr", false),
                ("rts", true),
                ("dtr", false),
                ("rts", false),
                ("dtr", false)
            ]
        );
        assert_eq!(state.pauses, [RESET_PULSE]);
    });
}

#[test]
fn only_the_first_connection_is_reset() {
    let fake = Fake::new(&[native("COM6", MAC)]);
    fake.reads("COM6", vec![gone(), bytes("back")]);
    let events = fake.run("COM6", true);
    assert_eq!(
        words(&events),
        [
            "connected to COM6",
            "COM6: connection lost (gone)",
            "connected to COM6",
            "back"
        ]
    );
    let pulses = fake.with(|state| state.lines.iter().filter(|w| **w == ("rts", true)).count());
    assert_eq!(pulses, 1);
}

#[test]
fn rts_is_released_even_when_raising_it_fails() {
    let fake = Fake::new(&[native("COM6", MAC)]);
    fake.with(|state| state.rts_fails = true);
    let events = fake.run("COM6", true);
    assert_eq!(words(&events)[1], "COM6: connection lost (gone)");
    assert_eq!(
        fake.with(|state| state.lines.clone()),
        [
            ("dtr", false),
            ("rts", true),
            ("rts", false),
            ("dtr", false)
        ]
    );
}

#[test]
fn rts_is_released_when_stopped_in_the_pulse() {
    let fake = Fake::new(&[native("COM6", MAC)]);
    fake.reads("COM6", vec![bytes("never read")]);
    fake.with(|state| state.stop_at_pause = Some(1));
    let events = fake.run("COM6", true);
    assert_eq!(words(&events), ["connected to COM6"]);
    fake.with(|state| assert_eq!(state.lines[3..], [("rts", false), ("dtr", false)]));
}

#[test]
fn an_absent_port_is_waited_for_and_reported_once() {
    let fake = Fake::new(&[]);
    fake.reads("COM6", vec![bytes("late")]);
    fake.with(|state| {
        state
            .on_pause
            .insert(3, |state| state.ports = vec![native("COM6", MAC)]);
    });
    assert_eq!(
        words(&fake.run("COM6", false)),
        [
            "waiting for COM6: not available",
            "connected to COM6",
            "late"
        ]
    );
    assert_eq!(fake.with(|state| state.pauses.clone()), [RETRY_INTERVAL; 3]);
}

#[test]
fn a_port_in_the_list_that_does_not_open_is_busy() {
    let fake = Fake::new(&[native("COM6", MAC)]);
    fake.with(|state| {
        state.busy = vec!["COM6".to_owned()];
        state.on_pause.insert(2, |state| state.busy.clear());
    });
    assert_eq!(
        words(&fake.run("COM6", false)),
        [
            "waiting for COM6: port busy (is a serial monitor open?)",
            "connected to COM6"
        ]
    );
}

#[test]
fn another_error_is_shown_as_it_is() {
    let fake = Fake::new(&[native("COM6", MAC)]);
    fake.with(|state| {
        state.open_error = Some("bad baud rate");
        state.on_pause.insert(2, |state| state.open_error = None);
    });
    assert_eq!(
        words(&fake.run("COM6", false)),
        ["waiting for COM6: bad baud rate", "connected to COM6"]
    );
}

#[test]
fn a_port_that_shows_up_while_opening_is_followed() {
    let fake = Fake::new(&[]);
    fake.reads("COM6", vec![gone()]);
    fake.with(|state| {
        state.ports_after_open = Some(vec![native("COM6", MAC)]);
        state
            .on_pause
            .insert(1, |state| state.ports = vec![native("COM7", MAC)]);
    });
    let events = fake.run("COM6", false);
    assert_eq!(words(&events)[2..], ["connected to COM7 (was COM6)"]);
}

#[test]
fn of_two_ports_of_a_device_the_same_one_is_taken() {
    let fake = Fake::new(&[bridge("COM4", "1-3"), bridge("COM5", "1-3")]);
    fake.reads("COM5", vec![gone()]);
    fake.run("COM5", false);
    assert_eq!(fake.with(|state| state.opened.clone()), ["COM5", "COM5"]);
}

#[cfg(windows)]
#[test]
fn a_name_in_another_case_is_not_a_change() {
    let fake = Fake::new(&[native("COM6", MAC)]);
    fake.reads("com6", vec![gone()]);
    let events = fake.run("com6", false);
    assert_eq!(words(&events)[2..], ["connected to COM6"]);
}

#[test]
fn each_reason_to_wait_is_reported() {
    let fake = Fake::new(&[]);
    fake.with(|state| {
        state.on_pause.insert(2, |state| {
            state.ports = vec![native("COM6", MAC)];
            state.busy = vec!["COM6".to_owned()];
        });
        state.stop_at_pause = Some(4);
    });
    assert_eq!(
        words(&fake.run("COM6", false)),
        [
            "waiting for COM6: not available",
            "waiting for COM6: port busy (is a serial monitor open?)"
        ]
    );
}

#[test]
fn the_native_port_is_found_under_its_new_name() {
    let fake = Fake::new(&[native("COM6", MAC)]);
    fake.reads("COM6", vec![bytes("one"), gone()]);
    fake.reads("COM7", vec![bytes("two")]);
    fake.with(|state| {
        state
            .on_pause
            .insert(1, |state| state.ports = vec![native("COM7", MAC)]);
    });
    assert_eq!(
        words(&fake.run("COM6", false)),
        [
            "connected to COM6",
            "one",
            "COM6: connection lost (gone)",
            "connected to COM7 (was COM6)",
            "two"
        ]
    );
    // One pause after the drop: never a tight loop.
    assert_eq!(fake.with(|state| state.pauses.clone()), [RETRY_INTERVAL]);
}

#[test]
fn the_bridge_is_found_by_its_place() {
    let fake = Fake::new(&[bridge("COM5", "1-3.1")]);
    fake.reads("COM5", vec![gone()]);
    fake.reads("COM8", vec![bytes("uart")]);
    fake.with(|state| {
        state.on_pause.insert(1, |state| {
            state.ports = vec![bridge("COM9", "1-3.4"), bridge("COM8", "1-3.1")];
        });
    });
    let events = fake.run("COM5", false);
    assert_eq!(
        words(&events)[2..],
        ["connected to COM8 (was COM5)", "uart"]
    );
}

#[test]
fn another_device_under_a_new_name_is_not_taken() {
    let fake = Fake::new(&[native("COM6", MAC)]);
    fake.reads("COM6", vec![gone()]);
    fake.with(|state| {
        state.on_pause.insert(1, |state| {
            state.ports = vec![native("COM9", "11:22:33:44:55:66")];
        });
        state.stop_at_pause = Some(4);
    });
    let events = fake.run("COM6", false);
    assert_eq!(words(&events)[2..], ["waiting for COM6: not available"]);
    assert_eq!(fake.with(|state| state.opened.clone()), ["COM6"]);
}

#[test]
fn a_name_given_to_another_device_is_not_opened() {
    let fake = Fake::new(&[native("COM6", MAC)]);
    fake.reads("COM6", vec![gone()]);
    fake.with(|state| {
        state.on_pause.insert(1, |state| {
            state.ports = vec![native("COM6", "11:22:33:44:55:66")];
        });
        state.stop_at_pause = Some(4);
    });
    let events = fake.run("COM6", false);
    assert_eq!(
        words(&events)[2..],
        ["waiting for the device: COM6 now belongs to another device"]
    );
    assert_eq!(fake.with(|state| state.opened.clone()), ["COM6"]);
}

#[test]
fn a_device_without_identity_is_opened_by_name() {
    let plain = PortInfo {
        device: "COM1".to_owned(),
        ..PortInfo::default()
    };
    let fake = Fake::new(&[plain]);
    fake.reads("COM1", vec![gone(), bytes("again")]);
    let events = fake.run("COM1", false);
    assert_eq!(words(&events)[2..], ["connected to COM1", "again"]);
}

#[test]
fn dropping_the_transport_ends_a_reader_with_a_full_queue() {
    let fake = Fake::new(&[native("COM6", MAC)]);
    let many = (0..QUEUE * 2).map(|_| bytes("x")).collect();
    fake.reads("COM6", many);
    let options = Options {
        port: "COM6".to_owned(),
        baud: 115_200,
        reset: false,
    };
    let transport = Transport::start(fake.clone(), options, fake.stop.clone()).unwrap();
    assert_eq!(
        transport.next(Duration::from_secs(10)).unwrap(),
        Some(Event::Connected {
            port: "COM6".to_owned(),
            was: None
        })
    );
    // The queue has QUEUE chunks and the reader waits with one more.
    let full = || fake.with(|state| state.reads["COM6"].len() == QUEUE - 1);
    for _ in 0..1000 {
        if full() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(full(), "the queue did not fill");
    drop(transport); // would hang here
    assert_eq!(fake.with(|state| state.open_links), 0);
}

#[test]
fn the_end_of_the_reader_is_seen() {
    let fake = Fake::new(&[native("COM6", MAC)]);
    let options = Options {
        port: "COM6".to_owned(),
        baud: 115_200,
        reset: false,
    };
    let transport = Transport::start(fake.clone(), options, fake.stop.clone()).unwrap();
    while let Ok(event) = transport.next(Duration::from_secs(10)) {
        assert!(event.is_some(), "the reader did not end");
    }
}

#[test]
fn a_stop_ends_a_wait() {
    let stop = Stop::default();
    let other = stop.clone();
    let (started, waiting) = sync_channel(1);
    let waiter = thread::spawn(move || {
        let start = Instant::now();
        started.send(()).unwrap();
        other.wait(Duration::from_secs(20));
        start.elapsed()
    });
    waiting.recv().unwrap();
    thread::sleep(Duration::from_millis(100)); // most likely waiting by now
    stop.set();
    assert!(waiter.join().unwrap() < Duration::from_secs(10));
    assert!(stop.is_set());
}

#[test]
fn writes_go_to_the_port_between_reads() {
    let fake = Fake::new(&[native("COM6", MAC)]);
    fake.reads("COM6", vec![bytes("a")]);
    let (events, results) = fake.run_writing(
        "COM6",
        false,
        &[
            "1 info
",
            "2 log tail
",
        ],
    );
    assert_eq!(words(&events), ["connected to COM6", "a"]);
    assert!(results.iter().all(Result::is_ok));
    let written = fake.with(|state| state.written.clone());
    assert_eq!(
        written,
        [
            b"1 info
"
            .to_vec(),
            b"2 log tail
"
            .to_vec()
        ]
    );
}

#[test]
fn a_failed_write_is_told_and_drops_the_port() {
    let fake = Fake::new(&[native("COM6", MAC)]);
    fake.with(|state| state.write_fails = true);
    fake.reads("COM6", vec![bytes("back")]);
    let (events, results) = fake.run_writing(
        "COM6",
        false,
        &[
            "1 info
", "2 info
",
        ],
    );
    assert_eq!(
        words(&events),
        [
            "connected to COM6",
            "COM6: connection lost (gone)",
            "connected to COM6",
            "back"
        ]
    );
    assert_eq!(results[0].as_ref().unwrap_err().to_string(), "gone");
    // The write behind it was for the lost port: refused, not sent to the next one.
    let refused = results[1].as_ref().unwrap_err();
    assert_eq!(refused.kind(), io::ErrorKind::NotConnected);
    assert!(fake.with(|state| state.written.is_empty()));
}

#[test]
fn a_writer_without_a_port_is_refused_at_once() {
    let (queue, _pending) = sync_channel(WRITES);
    let writer = Writer {
        queue,
        generation: Arc::new(AtomicU64::new(0)),
    };
    let start = Instant::now();
    let error = writer
        .send(
            b"1 info
",
        )
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotConnected);
    assert!(start.elapsed() < Duration::from_millis(100));
}

#[test]
fn a_writer_of_a_dropped_transport_is_refused() {
    let fake = Fake::new(&[native("COM6", MAC)]);
    let transport = Transport::start(
        fake.clone(),
        Options {
            port: "COM6".to_owned(),
            baud: 115_200,
            reset: false,
        },
        Stop::default(),
    )
    .unwrap();
    let writer = transport.writer();
    drop(transport);
    writer.generation.store(1, Ordering::SeqCst); // as if it were read before the end
    let error = writer
        .send(
            b"1 info
",
        )
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotConnected);
}

#[test]
fn a_write_for_a_lost_connection_is_not_written_to_the_next() {
    let fake = Fake::new(&[native("COM6", MAC)]);
    fake.reads("COM6", vec![bytes("a")]);
    // Queued while the first connection was open; this run's first connection is number 1.
    let (_, results) =
        fake.run_writes("COM6", false, &[("old\n", 0, QUEUED), ("new\n", 1, QUEUED)]);
    assert_eq!(
        results[0].as_ref().unwrap_err().kind(),
        io::ErrorKind::NotConnected
    );
    assert!(results[1].is_ok());
    assert_eq!(
        fake.with(|state| state.written.clone()),
        [b"new\n".to_vec()]
    );
}

#[test]
fn an_abandoned_write_never_reaches_the_device() {
    let fake = Fake::new(&[native("COM6", MAC)]);
    fake.reads("COM6", vec![bytes("a")]);
    fake.run_writes(
        "COM6",
        false,
        &[("late\n", 1, ABANDONED), ("next\n", 1, QUEUED)],
    );
    assert_eq!(
        fake.with(|state| state.written.clone()),
        [b"next\n".to_vec()]
    );
}
