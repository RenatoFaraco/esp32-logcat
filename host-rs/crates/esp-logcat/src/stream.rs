//! `esp-logcat stream`: device lines to one output, exactly as the device wrote them (pipe and
//! grep friendly); notices and the summary to another.

use std::io::{self, ErrorKind, Write};
use std::time::Duration;

use logcat_serial::{Event as Input, Stop, Transport};

use crate::filter::Filter;
use crate::pipeline::{Event, NoticeKind, Pipeline};
use crate::render;

/// How often a stop is looked for while nothing arrives.
const TICK: Duration = Duration::from_millis(100);

/// Whether the stream goes on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    /// More, please.
    Continue,
    /// The reader of the lines went away (`| head`).
    Closed,
}

/// A stream in progress.
pub struct Stream<O, E> {
    pipeline: Pipeline,
    filter: Option<Filter>,
    hidden: u64,
    out: O,
    err: E,
}

impl<O: Write, E: Write> Stream<O, E> {
    /// Starts a stream, and says which filter is in use.
    pub fn new(filter: Filter, out: O, err: E) -> Self {
        let filter = (!filter.is_trivial()).then_some(filter);
        let mut stream = Self {
            pipeline: Pipeline::default(),
            filter,
            hidden: 0,
            out,
            err,
        };
        if let Some(filter) = &stream.filter {
            let text = format!("filter: {filter}");
            stream.say(&render::notice(&text));
        }
        stream
    }

    /// Takes what the transport gives.
    pub fn take(&mut self, input: Input) -> io::Result<Flow> {
        let events = match input {
            Input::Bytes(data) => self.pipeline.feed(&data),
            Input::Connected { .. } => self.pipeline.connected(input.to_string()),
            Input::Disconnected { .. } => self.pipeline.disconnected(input.to_string()),
            Input::Waiting(_) => vec![Event::Notice(NoticeKind::Waiting, input.to_string())],
        };
        self.show(events)
    }

    /// Prints the summary. It counts the hidden lines too.
    pub fn summary(&mut self) {
        let mut text = self.pipeline.summary();
        if self.filter.is_some() {
            text += &format!(" | {} hidden by filter", self.hidden);
        }
        self.say(&text);
    }

    fn show(&mut self, events: Vec<Event>) -> io::Result<Flow> {
        match self.write(events) {
            Ok(()) => Ok(Flow::Continue),
            Err(error) if error.kind() == ErrorKind::BrokenPipe => Ok(Flow::Closed),
            Err(error) => Err(error),
        }
    }

    fn write(&mut self, events: Vec<Event>) -> io::Result<()> {
        for event in events {
            match event {
                Event::Line(line) => {
                    if self.filter.as_ref().is_some_and(|f| !f.accepts(&line)) {
                        self.hidden += 1;
                        continue;
                    }
                    // In one write: a line is never seen in halves.
                    let mut text = render::line(&line);
                    text.push('\n');
                    self.out.write_all(text.as_bytes())?;
                }
                Event::Notice(_, text) => self.say(&render::notice(&text)),
            }
        }
        self.out.flush()
    }

    /// Without a place for the notices, the lines still go on.
    fn say(&mut self, text: &str) {
        let _ = self.err.write_all(format!("{text}\n").as_bytes());
        let _ = self.err.flush();
    }
}

/// Shows what a transport gives, until it is stopped or the output is closed. After a stop, what
/// was already received still comes out.
pub fn follow(
    transport: &Transport,
    stream: &mut Stream<impl Write, impl Write>,
    stop: &Stop,
) -> io::Result<()> {
    loop {
        match transport.next(TICK) {
            Ok(Some(event)) => {
                if stream.take(event)? == Flow::Closed {
                    return Ok(());
                }
            }
            // The reader only ends when stopped, or by a bug of its own.
            Ok(None) | Err(_) if stop.is_set() => return Ok(()),
            Ok(None) => {}
            Err(_) => return Err(io::Error::other("the serial reader ended")),
        }
    }
}
