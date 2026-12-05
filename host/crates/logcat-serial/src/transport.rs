//! Bytes from a port, with reconnection, read by a thread.

use std::fmt;
use std::io;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::ports::{PortInfo, same_name};

const RETRY_INTERVAL: Duration = Duration::from_millis(500);
const RESET_PULSE: Duration = Duration::from_millis(200);
const READ_SIZE: usize = 4096;
/// Chunks waiting for the screen. Past that the reader waits too: a stopped screen must not
/// grow the memory.
const QUEUE: usize = 256;
/// Writes waiting for the reader: a console sends one request at a time.
const WRITES: usize = 8;
/// How long a write may wait for the reader, which looks for writes between reads.
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

/// What a transport gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// Bytes from the device.
    Bytes(Vec<u8>),
    /// The port was opened.
    Connected {
        /// Its name.
        port: String,
        /// The name the device had before, if it changed.
        was: Option<String>,
    },
    /// The port was lost.
    Disconnected {
        /// Its name.
        port: String,
        /// The system's error. Not ours: escape it before showing it.
        reason: String,
    },
    /// The port cannot be opened for now.
    Waiting(Waiting),
}

/// Why a port cannot be opened for now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Waiting {
    /// It is not there.
    Absent(String),
    /// It is there and does not open: another program has it, most likely.
    Busy(String),
    /// That name was given to another device.
    Reused(String),
    /// It does not open for another reason.
    Failed {
        /// Its name.
        port: String,
        /// The system's error. Not ours: escape it before showing it.
        reason: String,
    },
}

impl fmt::Display for Event {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bytes(data) => write!(out, "{} bytes", data.len()),
            Self::Connected { port, was: None } => write!(out, "connected to {port}"),
            Self::Connected {
                port,
                was: Some(was),
            } => write!(out, "connected to {port} (was {was})"),
            Self::Disconnected { port, reason } => {
                write!(out, "{port}: connection lost ({reason})")
            }
            Self::Waiting(Waiting::Absent(port)) => {
                write!(out, "waiting for {port}: not available")
            }
            Self::Waiting(Waiting::Busy(port)) => write!(
                out,
                "waiting for {port}: port busy (is a serial monitor open?)"
            ),
            Self::Waiting(Waiting::Reused(port)) => write!(
                out,
                "waiting for the device: {port} now belongs to another device"
            ),
            Self::Waiting(Waiting::Failed { port, reason }) => {
                write!(out, "waiting for {port}: {reason}")
            }
        }
    }
}

/// An open port.
pub trait Link {
    /// Reads what there is, waiting a little for the first byte: 0 when nothing came. An error
    /// means the port was lost.
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize>;
    /// Writes all of `data`. An error means the port was lost.
    fn write(&mut self, data: &[u8]) -> io::Result<()>;
    /// Sets DTR.
    fn set_dtr(&mut self, on: bool) -> io::Result<()>;
    /// Sets RTS. On Windows it may only reach the device with the next `set_dtr`.
    fn set_rts(&mut self, on: bool) -> io::Result<()>;
}

/// Where ports come from. The tests have their own.
pub trait Bus: Send + 'static {
    /// An open port of this bus.
    type Link: Link;
    /// The ports there are.
    fn ports(&mut self) -> Vec<PortInfo>;
    /// Opens a port with DTR and RTS released.
    fn open(&mut self, name: &str, baud: u32) -> io::Result<Self::Link>;
    /// Waits, at most until the stop.
    fn pause(&mut self, stop: &Stop, time: Duration) {
        stop.wait(time);
    }
}

/// Tells the reader to end. Clones are the same stop.
#[derive(Clone, Debug, Default)]
pub struct Stop(Arc<(Mutex<bool>, Condvar)>);

impl Stop {
    /// Ends the reader, and whatever it is waiting for.
    pub fn set(&self) {
        let (stopped, changed) = &*self.0;
        *stopped.lock().unwrap_or_else(PoisonError::into_inner) = true;
        changed.notify_all();
    }

    /// Whether it was set.
    #[must_use]
    pub fn is_set(&self) -> bool {
        *self.0.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait(&self, time: Duration) {
        let (stopped, changed) = &*self.0;
        let guard = stopped.lock().unwrap_or_else(PoisonError::into_inner);
        drop(changed.wait_timeout_while(guard, time, |stopped| !*stopped));
    }
}

/// How to open the port.
#[derive(Clone, Debug)]
pub struct Options {
    /// Its name.
    pub port: String,
    /// Baud rate.
    pub baud: u32,
    /// Reset the device after the first connection.
    pub reset: bool,
}

/// A port read by a thread. It never gives up: an absent or busy port is tried again, and a lost
/// one is opened again, under its new name if the device has one. Dropping it closes the port.
#[derive(Debug)]
pub struct Transport {
    events: Option<Receiver<Event>>,
    writer: Writer,
    stop: Stop,
    reader: Option<JoinHandle<()>>,
}

/// Sends bytes to the device through the reader of a transport, which writes them between two
/// reads. Clones write to the same port.
#[derive(Clone, Debug)]
pub struct Writer {
    queue: SyncSender<Pending>,
    /// The connection open now, counted from 1; 0 while none is.
    generation: Arc<AtomicU64>,
}

/// A write for the reader, and where its result goes.
#[derive(Debug)]
struct Pending {
    data: Vec<u8>,
    done: SyncSender<io::Result<()>>,
    /// The connection it was meant for: never written to another one.
    generation: u64,
    /// Queued, taken by the reader, or abandoned by the writer: whoever changes it first wins.
    state: Arc<AtomicU8>,
}

const QUEUED: u8 = 0;
const TAKEN: u8 = 1;
const ABANDONED: u8 = 2;

impl Writer {
    /// Writes `data` to the port, and waits until it was written.
    ///
    /// # Errors
    /// `NotConnected` while no port is open, or when it is lost before the write; `TimedOut`
    /// when the reader did not take the write in time (nobody reads its events); the system's
    /// error when the write failed, which also drops the port.
    pub fn send(&self, data: &[u8]) -> io::Result<()> {
        let generation = self.generation.load(Ordering::SeqCst);
        if generation == 0 {
            return Err(not_connected());
        }
        let (done, result) = sync_channel(1);
        let state = Arc::new(AtomicU8::new(QUEUED));
        let pending = Pending {
            data: data.to_vec(),
            done,
            generation,
            state: Arc::clone(&state),
        };
        match self.queue.try_send(pending) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => return Err(busy()),
            Err(TrySendError::Disconnected(_)) => return Err(not_connected()),
        }
        match result.recv_timeout(WRITE_TIMEOUT) {
            Ok(written) => written,
            Err(RecvTimeoutError::Timeout) => {
                // Given up: it must not reach the device later. If the reader took it first, it
                // is being written now, and its result comes.
                let abandoned = state
                    .compare_exchange(QUEUED, ABANDONED, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok();
                if abandoned {
                    return Err(busy());
                }
                result.recv().unwrap_or_else(|_| Err(not_connected()))
            }
            Err(RecvTimeoutError::Disconnected) => Err(not_connected()),
        }
    }
}

fn not_connected() -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, "not connected")
}

fn busy() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        "the serial reader did not take the write",
    )
}

impl Transport {
    /// Starts reading.
    pub fn start(bus: impl Bus, options: Options, stop: Stop) -> io::Result<Self> {
        let (out, events) = sync_channel(QUEUE);
        let (queue, writes) = sync_channel(WRITES);
        let generation = Arc::new(AtomicU64::new(0));
        let reader = Reader {
            bus,
            current: options.port.clone(),
            options,
            identity: None,
            stop: stop.clone(),
            out,
            writes,
            generation: Arc::clone(&generation),
            connections: 0,
        };
        let reader = thread::Builder::new()
            .name("serial reader".to_owned())
            .spawn(move || reader.run())?;
        Ok(Self {
            events: Some(events),
            writer: Writer { queue, generation },
            stop,
            reader: Some(reader),
        })
    }

    /// Writes to the port of this transport.
    #[must_use]
    pub fn writer(&self) -> Writer {
        self.writer.clone()
    }

    /// Waits for the next event. `Ok(None)` when none came in time; an error when the reader
    /// ended.
    pub fn next(&self, time: Duration) -> Result<Option<Event>, Ended> {
        let events = self.events.as_ref().ok_or(Ended)?;
        match events.recv_timeout(time) {
            Ok(event) => Ok(Some(event)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(Ended),
        }
    }
}

/// The reader ended: there will be no more events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ended;

impl Drop for Transport {
    fn drop(&mut self) {
        self.stop.set();
        self.events = None; // a reader waiting for room in the queue wakes up
        if let Some(reader) = self.reader.take() {
            // A reader that panicked already said so on stderr.
            let _ = reader.join();
        }
    }
}

struct Reader<B> {
    bus: B,
    options: Options,
    /// The name the port was last opened with.
    current: String,
    /// The device, from the first connection on.
    identity: Option<PortInfo>,
    stop: Stop,
    out: SyncSender<Event>,
    /// What to write, between two reads.
    writes: Receiver<Pending>,
    /// The connection open now, for the writers; 0 while none is.
    generation: Arc<AtomicU64>,
    /// Connections so far.
    connections: u64,
}

impl<B: Bus> Reader<B> {
    fn run(mut self) {
        while let Some((mut link, connected)) = self.connect() {
            self.connections += 1;
            self.generation.store(self.connections, Ordering::SeqCst);
            if !self.send(connected) {
                return;
            }
            let result = self.read(&mut link);
            self.generation.store(0, Ordering::SeqCst);
            // Writes that came after the last look are not for the next port.
            while let Ok(pending) = self.writes.try_recv() {
                let _ = pending.done.send(Err(not_connected()));
            }
            let Err(error) = result else {
                return;
            };
            drop(link);
            let lost = Event::Disconnected {
                port: self.current.clone(),
                reason: error.to_string(),
            };
            if !self.send(lost) {
                return;
            }
            // A device being removed may still open and then fail at once: do not spin.
            self.bus.pause(&self.stop, RETRY_INTERVAL);
        }
    }

    /// `Ok` when stopped, an error when the port was lost.
    fn read(&mut self, link: &mut B::Link) -> io::Result<()> {
        if std::mem::take(&mut self.options.reset) {
            self.pulse_reset(link)?;
        }
        let mut buffer = [0; READ_SIZE];
        while !self.stop.is_set() {
            self.write(link)?;
            let count = link.read(&mut buffer)?;
            let data = buffer.get(..count).unwrap_or_default();
            if !data.is_empty() && !self.send(Event::Bytes(data.to_vec())) {
                break;
            }
        }
        Ok(())
    }

    /// Writes what is waiting. An error when the port was lost.
    fn write(&mut self, link: &mut B::Link) -> io::Result<()> {
        while let Ok(pending) = self.writes.try_recv() {
            if pending.generation != self.connections {
                // Meant for a port that was lost: not for this one.
                let _ = pending.done.send(Err(not_connected()));
                continue;
            }
            let taken = pending
                .state
                .compare_exchange(QUEUED, TAKEN, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok();
            if !taken {
                continue; // its writer gave up on it
            }
            let written = link.write(&pending.data);
            let lost = written
                .as_ref()
                .err()
                .map(|error| io::Error::new(error.kind(), error.to_string()));
            let _ = pending.done.send(written);
            if let Some(error) = lost {
                return Err(error);
            }
        }
        Ok(())
    }

    /// Resets the chip: EN on the CH340K bridge, a chip reset on the native USB.
    fn pulse_reset(&mut self, link: &mut B::Link) -> io::Result<()> {
        link.set_dtr(false)?;
        let raised = set_rts(link, true);
        if raised.is_ok() {
            self.bus.pause(&self.stop, RESET_PULSE);
        }
        // Whatever happened: RTS left on would hold EN low.
        let released = set_rts(link, false);
        raised.and(released)
    }

    /// `None` when stopped.
    fn connect(&mut self) -> Option<(B::Link, Event)> {
        let mut last_reason = None;
        while !self.stop.is_set() {
            let reason = match self.try_connect() {
                Ok(opened) => return Some(opened),
                Err(reason) => reason,
            };
            if last_reason.as_ref() != Some(&reason) {
                if !self.send(Event::Waiting(reason.clone())) {
                    return None;
                }
                last_reason = Some(reason);
            }
            self.bus.pause(&self.stop, RETRY_INTERVAL);
        }
        None
    }

    fn try_connect(&mut self) -> Result<(B::Link, Event), Waiting> {
        let ports = self.bus.ports();
        let name = self.where_is_it(&ports)?;
        let link = match self.bus.open(&name, self.options.baud) {
            Ok(link) => link,
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                return Err(Waiting::Failed {
                    port: name,
                    reason: error.to_string(),
                });
            }
            // `serialport` has one kind for both: the list tells them apart.
            Err(_) if ports.iter().any(|port| port.is_named(&name)) => {
                return Err(Waiting::Busy(name));
            }
            Err(_) => return Err(Waiting::Absent(name)),
        };
        if self.identity.is_none() {
            // Listed again: it may have shown up since.
            self.identity = self
                .bus
                .ports()
                .into_iter()
                .find(|port| port.is_named(&name));
        }
        let was = std::mem::replace(&mut self.current, name.clone());
        let connected = Event::Connected {
            was: (!same_name(&was, &name)).then_some(was),
            port: name,
        };
        Ok((link, connected))
    }

    /// The name to open: where the device is now; the requested name while it is absent (opening
    /// fails, and we wait). Not when that name now belongs to another device: on Linux a freed
    /// `ttyACM0` goes to the next board plugged in.
    fn where_is_it(&self, ports: &[PortInfo]) -> Result<String, Waiting> {
        let requested = &self.options.port;
        let Some(identity) = self.identity.as_ref().filter(|port| port.has_identity()) else {
            return Ok(requested.clone());
        };
        // A device may have two ports: the same one, if it is there.
        let mut found = ports.iter().filter(|port| identity.same_device(port));
        let same = found.clone().find(|port| port.is_named(&self.current));
        if let Some(port) = same.or_else(|| found.next()) {
            return Ok(port.device.clone());
        }
        if ports.iter().any(|port| port.is_named(requested)) {
            return Err(Waiting::Reused(requested.clone()));
        }
        Ok(requested.clone())
    }

    /// `false` when nobody is listening any more.
    fn send(&self, event: Event) -> bool {
        self.out.send(event).is_ok()
    }
}

/// `usbser.sys` only sends the control lines when DTR is written (esptool does the same).
fn set_rts(link: &mut impl Link, on: bool) -> io::Result<()> {
    link.set_rts(on)?;
    link.set_dtr(false)
}

#[cfg(test)]
mod tests;
