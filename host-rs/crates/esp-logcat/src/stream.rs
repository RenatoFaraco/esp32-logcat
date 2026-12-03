//! `esp-logcat stream` and `replay`: device lines to one output, exactly as the device wrote them
//! (pipe and grep friendly); notices and the summary to another.

use std::io::{self, ErrorKind, Write};
use std::time::Duration;

use logcat_serial::{Event as Input, Stop, Transport};

use crate::filter::Filter;
use crate::pipeline::{Event, NoticeKind, Pipeline};
use crate::render::{self, Styled};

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
    colors: bool,
    show_time: bool,
}

impl<O: Write, E: Write> Stream<O, E> {
    /// Starts a live stream without colors, and says which filter is in use.
    pub fn new(filter: Filter, out: O, err: E) -> Self {
        let mut stream = Self::with(Pipeline::default(), filter, out, err);
        stream.begin();
        stream
    }

    /// A stream on that pipeline. Nothing is written until [`Stream::begin`].
    pub fn with(pipeline: Pipeline, filter: Filter, out: O, err: E) -> Self {
        Self {
            pipeline,
            filter: (!filter.is_trivial()).then_some(filter),
            hidden: 0,
            out,
            err,
            colors: false,
            show_time: false,
        }
    }

    /// Writes ANSI codes for the colors: the outputs strip them where they cannot show them.
    #[must_use]
    pub fn colored(mut self, colors: bool) -> Self {
        self.colors = colors;
        self
    }

    /// Shows the PC time of each line, where it is known.
    #[must_use]
    pub fn show_time(mut self, show: bool) -> Self {
        self.show_time = show;
        self
    }

    /// Says which filter is in use: first, before any line.
    pub fn begin(&mut self) {
        if let Some(filter) = &self.filter {
            let text = format!("filter: {filter}");
            self.say(&render::styled_notice(NoticeKind::Filter, &text));
        }
    }

    /// Takes what the transport gives.
    pub fn take(&mut self, input: Input) -> io::Result<Flow> {
        let events = match input {
            Input::Bytes(data) => self.pipeline.feed(&data),
            Input::Connected { .. } => self.pipeline.connected(input.to_string()),
            Input::Disconnected { .. } => self.pipeline.disconnected(input.to_string()),
            Input::Waiting(_) => self.pipeline.waiting(input.to_string()),
        };
        self.show(events)
    }

    /// Shows what the pipeline gives for something else: a file, its end.
    pub fn apply(&mut self, input: impl FnOnce(&mut Pipeline) -> Vec<Event>) -> io::Result<Flow> {
        let events = input(&mut self.pipeline);
        self.show(events)
    }

    /// Prints the summary. It counts the hidden lines too.
    pub fn summary(&mut self) {
        let mut text = self.pipeline.summary();
        if self.filter.is_some() {
            text += &format!(" | {} hidden by filter", self.hidden);
        }
        let summary = Styled(vec![render::Span {
            style: render::SUMMARY_STYLE,
            text,
        }]);
        self.say(&summary);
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
                Event::Line(line, time) => {
                    if self.filter.as_ref().is_some_and(|f| !f.accepts(&line)) {
                        self.hidden += 1;
                        continue;
                    }
                    let time = time.as_ref().filter(|_| self.show_time);
                    // In one write: a line is never seen in halves.
                    let mut text = self.text(&render::styled(&line, time));
                    text.push('\n');
                    self.out.write_all(text.as_bytes())?;
                }
                Event::Notice(kind, text) => self.say(&render::styled_notice(kind, &text)),
            }
        }
        self.out.flush()
    }

    fn text(&self, styled: &Styled) -> String {
        if self.colors {
            styled.ansi()
        } else {
            styled.plain()
        }
    }

    /// Without a place for the notices, the lines still go on.
    fn say(&mut self, styled: &Styled) {
        let text = self.text(styled);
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
