//! `esp-logcat shell`: console commands to the device, replies back (PRD H4, ADR-012).
//!
//! A frontend over the same backend as `stream` (ADR-008): a reader thread runs the pipeline with
//! the framer (dump blocks by byte count) and feeds the [`Exchange`]; the main thread sends
//! requests and waits for their replies. The modes, as the Python host (up to v0.4.0) had them: one
//! command (with `--json`), commands from a pipe, and the interactive prompt, where the log
//! lines print above the line being typed.

use std::collections::BTreeMap;
use std::io::{self, BufRead};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use logcat_serial::{Event as Input, Stop, Transport, Writer};
use logcat_wire::line::Line;
use logcat_wire::reply::RequestId;

use crate::console::{self, COMMANDS, Exchange, Printed, Reply};
use crate::filter::Filter;
use crate::pipeline::{Event, NoticeKind, Pipeline};
use crate::render::{self, Span, Styled};

/// How long the first request waits for the port.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// A block's bytes extend its request only up to size / this rate + 2 s (the native port does
/// hundreds of kB/s: this is a floor, not an estimate).
const BLOCK_MIN_RATE: u64 = 20_000;
/// How often the reader looks for a stop, and a request for its time.
const TICK: Duration = Duration::from_millis(50);
/// The name of the reader thread.
const NAME: &str = "shell-reader";

/// The commands, for `help`.
pub const HELP: &str = "\
commands (the shell adds the request id):
  info                      who the device is: firmware, chip, uptime, reset reason
  stats                     logging counters: dropped lines, queue, stack, sinks
  log level <tag> <L>       set a tag's level at run time: E W I D V, or N to silence; * = default
  log tail                  the last lines kept in RAM
  log sync                  make what was logged durable in flash now (ok = it is there)
  log dump | log clear      the logs in flash (when the firmware has them)
  reboot                    restart the device
  crash panic | crash wdt   crash the device on purpose (recovery tests)
shell: help, quit (or Ctrl+D)";

const DIM: anstyle::Style = anstyle::Style::new().effects(anstyle::Effects::DIMMED);

/// Where the shell prints: stdout and stderr, or the prompt's printer.
pub trait Printer: Send {
    /// A line for stdout.
    fn out(&mut self, line: &Styled);
    /// A line for stderr.
    fn err(&mut self, line: &Styled);
}

/// A shared printer: the reader thread prints logs, the main thread replies.
pub type SharedPrinter = Arc<Mutex<dyn Printer>>;

fn print(printer: &SharedPrinter, printed: &Printed) {
    let mut printer = printer.lock().unwrap_or_else(PoisonError::into_inner);
    for line in &printed.out {
        printer.out(line);
    }
    for line in &printed.err {
        printer.err(line);
    }
}

fn text(text: &str, style: anstyle::Style) -> Styled {
    Styled(vec![Span {
        style,
        text: text.to_owned(),
    }])
}

/// Ctrl+C while a request waits: the request is abandoned.
#[derive(Debug, Default)]
pub struct Interrupt {
    waiting: AtomicBool,
    hit: AtomicBool,
}

impl Interrupt {
    /// Ctrl+C was pressed. `false` when no request waits: the caller decides what it means.
    pub fn hit(&self) -> bool {
        if !self.waiting.load(Ordering::SeqCst) {
            return false;
        }
        self.hit.store(true, Ordering::SeqCst);
        true
    }
}

/// The request was abandoned by Ctrl+C. `reply` is what had arrived: a `log dump` cut short
/// still has its good blocks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Interrupted {
    /// The request, failed as "interrupted", with the blocks read before.
    pub reply: Box<Reply>,
}

/// What the reader and the requests share.
struct State {
    exchange: Exchange,
    pipeline: Pipeline,
    done: BTreeMap<u16, Reply>,
    connected: bool,
    /// The last "waiting for the port", to explain why it did not open.
    waiting: String,
    /// Why the reader ended; `None` while it runs.
    ended: Option<String>,
    /// (request, block number, start): a `log dump` sends several blocks under one id, and each
    /// gets its own size / rate allowance from its own start.
    block_started: Option<(RequestId, u64, Duration)>,
    filter: Option<Filter>,
    hidden: u64,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    origin: Instant,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self) -> Duration {
        self.origin.elapsed()
    }
}

/// Owns the reader thread. [`Shell::request`] sends one command and waits for its reply.
pub struct Shell {
    shared: Arc<Shared>,
    writer: Writer,
    stop: Stop,
    reader: Option<JoinHandle<()>>,
}

impl Shell {
    /// Starts reading `transport`. With a printer, the log lines and the notices are shown,
    /// through `filter`; without one, only replies are.
    ///
    /// # Errors
    /// If the thread cannot be started.
    pub fn start(
        transport: Transport,
        stop: Stop,
        exchange: Exchange,
        filter: Filter,
        printer: Option<SharedPrinter>,
    ) -> io::Result<Self> {
        let filter = (!filter.is_trivial()).then_some(filter);
        if let (Some(printer), Some(filter)) = (&printer, &filter) {
            let notice = render::styled_notice(NoticeKind::Filter, &format!("filter: {filter}"));
            printer
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .err(&notice);
        }
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                exchange,
                pipeline: Pipeline::console(None),
                done: BTreeMap::new(),
                connected: false,
                waiting: String::new(),
                ended: None,
                block_started: None,
                filter,
                hidden: 0,
            }),
            changed: Condvar::new(),
            origin: Instant::now(),
        });
        let writer = transport.writer();
        let reader = {
            let shared = Arc::clone(&shared);
            let stop = stop.clone();
            thread::Builder::new()
                .name(NAME.to_owned())
                .spawn(move || read(&shared, transport, &stop, printer.as_ref()))?
        };
        Ok(Self {
            shared,
            writer,
            stop,
            reader: Some(reader),
        })
    }

    /// Waits until the port is open. `false` when it did not open in time.
    #[must_use]
    pub fn wait_connected(&self, time: Duration) -> bool {
        let state = self.shared.lock();
        let (state, _) = self
            .shared
            .changed
            .wait_timeout_while(state, time, |state| {
                !state.connected && state.ended.is_none()
            })
            .unwrap_or_else(PoisonError::into_inner);
        state.connected
    }

    /// Why the port did not open: the last notice about it.
    #[must_use]
    pub fn not_open(&self) -> String {
        let state = self.shared.lock();
        match (&state.ended, state.waiting.as_str()) {
            (Some(ended), _) => ended.clone(),
            (None, "") => "the port did not open".to_owned(),
            (None, waiting) => waiting.to_owned(),
        }
    }

    /// Why the reader stopped; `None` while it runs.
    #[must_use]
    pub fn reader_error(&self) -> Option<String> {
        self.shared.lock().ended.clone()
    }

    /// Sends one command and waits for its reply.
    ///
    /// # Errors
    /// [`Interrupted`] when Ctrl+C abandoned it (and the block it may be reading).
    pub fn request(&self, command: &str, interrupt: &Interrupt) -> Result<Reply, Interrupted> {
        // One line: no newline can start a second request. ASCII: what the device reads.
        let command: String = command
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .map(|char| if char.is_ascii() { char } else { '?' })
            .collect();
        // Ctrl+C from here on abandons this request, also before it is sent.
        interrupt.hit.store(false, Ordering::SeqCst);
        interrupt.waiting.store(true, Ordering::SeqCst);
        let reply = self.exchange(&command, interrupt);
        interrupt.waiting.store(false, Ordering::SeqCst);
        reply
    }

    fn exchange(&self, command: &str, interrupt: &Interrupt) -> Result<Reply, Interrupted> {
        if !self.shared.lock().connected {
            // After a reboot the native port enumerates again: wait for it like at the start.
            self.wait_connected_unless(CONNECT_TIMEOUT, interrupt);
        }
        if interrupt.hit.swap(false, Ordering::SeqCst) {
            let reply = Reply::failed(0, command, "interrupted");
            return Err(Interrupted {
                reply: Box::new(reply),
            });
        }
        let now = self.shared.now();
        let Some(id) = self.shared.lock().exchange.start(command, now) else {
            return Ok(Reply::failed(0, command, "every request id is in use"));
        };
        if let Err(error) = self.writer.send(format!("{id} {command}\n").as_bytes()) {
            let why = match error.kind() {
                io::ErrorKind::NotConnected => "the port is not open".to_owned(),
                _ => format!(
                    "cannot write to the port: {}",
                    crate::pipeline::reason(&error)
                ),
            };
            let now = self.shared.now();
            if let Some(reply) = self.shared.lock().exchange.cancel(id, &why, now) {
                return Ok(reply);
            }
            // Otherwise the reader ended it first (a restart, a disconnection): it is done.
        }
        self.wait(id, command, interrupt)
    }

    /// [`Shell::wait_connected`] that Ctrl+C also ends.
    fn wait_connected_unless(&self, time: Duration, interrupt: &Interrupt) {
        let deadline = Instant::now() + time;
        let mut state = self.shared.lock();
        while !state.connected && state.ended.is_none() && !interrupt.hit.load(Ordering::SeqCst) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            state = self
                .shared
                .changed
                .wait_timeout(state, left.min(TICK))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    fn wait(&self, id: u16, command: &str, interrupt: &Interrupt) -> Result<Reply, Interrupted> {
        let mut state = self.shared.lock();
        loop {
            let now = self.shared.now();
            for reply in state.exchange.expire(now) {
                state.pipeline.cancel_block(RequestId::Number(reply.id));
                state.done.insert(reply.id, reply);
            }
            if let Some(reply) = state.done.remove(&id) {
                return Ok(reply);
            }
            if interrupt.hit.swap(false, Ordering::SeqCst) {
                abandon(&mut state, id, "interrupted", now);
                let reply = state.done.remove(&id);
                let reply = reply.unwrap_or_else(|| Reply::failed(id, command, "interrupted"));
                return Err(Interrupted {
                    reply: Box::new(reply),
                });
            }
            if let Some(ended) = state.ended.clone() {
                let why = format!("the reader stopped: {ended}");
                abandon(&mut state, id, &why, now);
                let reply = state.done.remove(&id);
                return Ok(reply.unwrap_or_else(|| Reply::failed(id, command, &why)));
            }
            state = self
                .shared
                .changed
                .wait_timeout(state, TICK)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Stops the reader. What was arriving is not shown: the host cut it, not the device.
    /// Gives the summary of what was read.
    #[must_use]
    pub fn close(mut self) -> String {
        self.stop.set();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join(); // a reader that panicked already said so on stderr
        }
        let state = self.shared.lock();
        let mut summary = state.pipeline.summary();
        if state.filter.is_some() {
            summary += &format!(" | {} hidden by filter", state.hidden);
        }
        summary
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        self.stop.set();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

fn abandon(state: &mut State, id: u16, why: &str, now: Duration) {
    state.pipeline.cancel_block(RequestId::Number(id));
    if let Some(reply) = state.exchange.cancel(id, why, now) {
        state.done.insert(id, reply);
    }
}

/// The reader thread: the transport through the pipeline into the exchange.
fn read(shared: &Shared, transport: Transport, stop: &Stop, printer: Option<&SharedPrinter>) {
    let ended = loop {
        let input = match transport.next(TICK) {
            _ if stop.is_set() => break None,
            Ok(Some(input)) => input,
            Ok(None) => continue,
            // The reader only ends when stopped, or by a bug of its own.
            Err(_) => break Some("the serial reader ended".to_owned()),
        };
        let shown = take(shared, input, printer.is_some());
        if let Some(printer) = printer {
            print(printer, &shown);
        }
    };
    drop(transport); // the port is closed before the end is told
    let mut state = shared.lock();
    state.ended = Some(ended.unwrap_or_else(|| "the shell closed".to_owned()));
    shared.changed.notify_all();
}

/// One input of the transport: what it ends, and what it shows.
fn take(shared: &Shared, input: Input, show: bool) -> Printed {
    let now = shared.now();
    let mut state = shared.lock();
    let state = &mut *state;
    let events = match input {
        Input::Bytes(data) => {
            touch(state, now);
            let exchange = &state.exchange;
            state.pipeline.feed_framed(&data, |id| exchange.expects(id))
        }
        Input::Connected { .. } => state.pipeline.connected(input.to_string()),
        Input::Disconnected { .. } => state.pipeline.disconnected(input.to_string()),
        Input::Waiting(_) => state.pipeline.waiting(input.to_string()),
    };
    let mut shown = Printed::default();
    let mut ended = false;
    for event in events {
        let (replies, stray) = state.exchange.observe(&event, now);
        match &event {
            Event::Notice(NoticeKind::Connected, _) => state.connected = true,
            Event::Notice(NoticeKind::Disconnected, _) => state.connected = false,
            Event::Notice(NoticeKind::Waiting, text) => state.waiting.clone_from(text),
            _ => {}
        }
        ended |= !replies.is_empty() || matches!(event, Event::Notice(NoticeKind::Connected, _));
        for reply in replies {
            state.done.insert(reply.id, reply);
        }
        if show {
            display(state, &event, stray, &mut shown);
        }
    }
    if ended {
        shared.changed.notify_all();
    }
    shown
}

/// Bytes are arriving inside a block: its request lives on, up to its allowance.
fn touch(state: &mut State, now: Duration) {
    let Some((id, size, number)) = state.pipeline.block() else {
        state.block_started = None;
        return;
    };
    let start = match state.block_started {
        Some((started_id, started_number, start))
            if (started_id, started_number) == (id, number) =>
        {
            start
        }
        _ => {
            state.block_started = Some((id, number, now));
            now
        }
    };
    let allowance = Duration::from_secs_f64(size as f64 / BLOCK_MIN_RATE as f64);
    if let RequestId::Number(id) = id {
        let limit = start + allowance + console::REPLY_TIMEOUT;
        state.exchange.touch(id, now, limit);
    }
}

/// How the interactive shell shows one event: log lines as in `stream` (through the filter);
/// reply lines belong to their reply and print with it; a reply line nobody asked for prints as
/// raw (ADR-012 section 6).
fn display(state: &mut State, event: &Event, stray: bool, shown: &mut Printed) {
    match event {
        Event::Line(line, _) if stray => {
            let raw = Line::Raw(render::line(line));
            shown.out.push(render::styled(&raw, None));
        }
        Event::Line(Line::Reply(_), _) | Event::Block { .. } => {}
        Event::Line(line, _) => {
            if state
                .filter
                .as_ref()
                .is_some_and(|filter| !filter.accepts(line))
            {
                state.hidden += 1;
            } else {
                shown.out.push(render::styled(line, None));
            }
        }
        Event::Notice(kind, text) => shown.err.push(render::styled_notice(*kind, text)),
    }
}

// ------------------------------------------------------------------ the modes

/// Whether the words are a device command (else: filters for the interactive shell).
#[must_use]
pub fn is_command(words: &[String]) -> bool {
    words
        .first()
        .is_some_and(|word| COMMANDS.contains(&word.as_str()))
}

/// One command: its reply, printed. The exit code.
pub fn run_one(
    shell: &Shell,
    words: &[String],
    json: bool,
    printer: &SharedPrinter,
    interrupt: &Interrupt,
) -> Result<u8, Interrupted> {
    if !shell.wait_connected(CONNECT_TIMEOUT) {
        not_open(shell, printer);
        return Ok(1);
    }
    let reply = shell.request(&words.join(" "), interrupt)?;
    Ok(print_reply(&reply, json, printer))
}

fn not_open(shell: &Shell, printer: &SharedPrinter) {
    let line = format!("esp-logcat: {}", shell.not_open());
    let mut styled = Styled::default();
    styled.device(&line, anstyle::Style::new());
    printer
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .err(&styled);
}

/// Prints a reply, as text or as JSON. The exit code.
pub fn print_reply(reply: &Reply, json: bool, printer: &SharedPrinter) -> u8 {
    if json {
        let printed = Printed {
            out: vec![text(&console::reply_json(reply), anstyle::Style::new())],
            ..Printed::default()
        };
        print(printer, &printed);
        return console::exit_code(reply);
    }
    let printed = console::printed(reply);
    print(printer, &printed);
    printed.code
}

/// What a typed line asks for.
#[derive(Debug, PartialEq, Eq)]
pub enum Handled {
    /// It was done: the exit code.
    Code(u8),
    /// Quit.
    Quit,
}

/// One typed line: a built-in or a device command.
pub fn handle(
    shell: &Shell,
    command: &str,
    printer: &SharedPrinter,
    interrupt: &Interrupt,
) -> Result<Handled, Interrupted> {
    match command {
        "quit" | "exit" => return Ok(Handled::Quit),
        "help" => {
            let lines = HELP.lines().map(|line| text(line, anstyle::Style::new()));
            print(
                printer,
                &Printed {
                    out: lines.collect(),
                    ..Printed::default()
                },
            );
            return Ok(Handled::Code(0));
        }
        _ => {}
    }
    if !COMMANDS.contains(&command.split(' ').next().unwrap_or_default()) {
        let mut line = Styled::default();
        line.device(
            &format!("unknown command: {command} (help lists them)"),
            anstyle::Style::new(),
        );
        printer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .err(&line);
        return Ok(Handled::Code(1));
    }
    let reply = shell.request(command, interrupt)?;
    Ok(Handled::Code(print_reply(&reply, false, printer)))
}

/// Commands from a pipe, one per line, no prompt. Exit code 1 if any of them failed.
pub fn run_lines(
    shell: &Shell,
    input: impl BufRead,
    printer: &SharedPrinter,
    interrupt: &Interrupt,
) -> Result<u8, Interrupted> {
    if !shell.wait_connected(CONNECT_TIMEOUT) {
        not_open(shell, printer);
        return Ok(1);
    }
    let mut code = 0;
    for (number, line) in input.split(b'\n').enumerate() {
        let Ok(line) = line else {
            break;
        };
        let line = String::from_utf8_lossy(&line);
        // Windows PowerShell puts a byte order mark before piped text.
        let line = if number == 0 {
            line.strip_prefix('\u{feff}').unwrap_or(&line)
        } else {
            &line
        };
        let command = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if command.is_empty() || command.starts_with('#') {
            continue;
        }
        match handle(shell, &command, printer, interrupt)? {
            Handled::Quit => break,
            Handled::Code(result) => code = code.max(result),
        }
        if let Some(error) = shell.reader_error() {
            not_open_because(&error, printer);
            return Ok(1);
        }
    }
    Ok(code)
}

fn not_open_because(error: &str, printer: &SharedPrinter) {
    let mut line = Styled::default();
    line.device(&format!("esp-logcat: {error}"), anstyle::Style::new());
    printer
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .err(&line);
}

/// The interactive prompt: log lines print above the line being typed.
///
/// # Errors
/// When the terminal cannot be read.
pub fn run_prompt(
    shell: &Shell,
    editor: &mut rustyline::DefaultEditor,
    printer: &SharedPrinter,
    interrupt: &Interrupt,
) -> rustyline::Result<u8> {
    use rustyline::error::ReadlineError;
    print(
        printer,
        &Printed {
            out: vec![text(
                "esp-logcat shell: type help, quit or Ctrl+D to leave",
                DIM,
            )],
            ..Printed::default()
        },
    );
    let mut code = 0;
    loop {
        let line = match editor.readline("logcat> ") {
            Ok(line) => line,
            Err(ReadlineError::Interrupted) => continue, // Ctrl+C clears the line
            Err(ReadlineError::Eof) => break,
            Err(error) => return Err(error),
        };
        let command = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if command.is_empty() {
            continue;
        }
        let _ = editor.add_history_entry(command.as_str());
        match handle(shell, &command, printer, interrupt) {
            Ok(Handled::Quit) => break,
            Ok(Handled::Code(result)) => code = code.max(result),
            Err(Interrupted { .. }) => {
                let mut printer = printer.lock().unwrap_or_else(PoisonError::into_inner);
                printer.err(&text("interrupted", DIM));
                continue;
            }
        }
        if let Some(error) = shell.reader_error() {
            not_open_because(&error, printer);
            return Ok(1);
        }
    }
    Ok(code)
}

#[cfg(test)]
mod tests;
