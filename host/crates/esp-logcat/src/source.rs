//! Where the bytes come from, as steps of the pipeline: a serial transport, or a saved file.
//! Shared by `stream`, `replay` and the TUI, so that each shows the same thing for the same input.

use std::io::{self, Read};

use logcat_serial::{Event as Input, Stop};

use crate::pipeline::{Event, Pipeline, reason};
use crate::stream::Flow;

/// A read of the file at a time: a pipe from a running program is shown as it arrives.
const CHUNK: usize = 64 * 1024;

/// What the transport gave, through the pipeline.
pub fn take(pipeline: &mut Pipeline, input: Input) -> Vec<Event> {
    match input {
        Input::Bytes(data) => pipeline.feed(&data),
        Input::Connected { .. } => pipeline.connected(input.to_string()),
        Input::Disconnected { .. } => pipeline.disconnected(input.to_string()),
        Input::Waiting(_) => pipeline.waiting(input.to_string()),
    }
}

/// A step of a file being read.
#[derive(Debug)]
pub enum Step<'a> {
    /// What is being read, before its bytes.
    Source(String),
    /// The next bytes.
    Bytes(&'a [u8]),
    /// It could not be read to its end.
    Failed(String),
    /// Its end.
    End,
}

impl Step<'_> {
    /// The step, through the pipeline.
    pub fn apply(self, pipeline: &mut Pipeline) -> Vec<Event> {
        match self {
            Self::Source(text) => pipeline.source(text),
            Self::Bytes(data) => pipeline.feed(data),
            Self::Failed(text) => pipeline.disconnected(text),
            Self::End => pipeline.finish(),
        }
    }
}

/// Reads `input` (called `name`) to its end, a step at a time, until `stop` or until `show`
/// says nobody reads any more. `true` when the file could not be read to its end.
///
/// # Errors
/// Those of `show`.
pub fn read_file(
    input: &mut dyn Read,
    name: &str,
    source: String,
    stop: &Stop,
    mut show: impl FnMut(Step<'_>) -> io::Result<Flow>,
) -> io::Result<bool> {
    if show(Step::Source(source))? == Flow::Closed {
        return Ok(false);
    }
    let mut buffer = vec![0; CHUNK];
    while !stop.is_set() {
        let flow = match input.read(&mut buffer) {
            Ok(0) => break,
            Ok(size) => show(Step::Bytes(buffer.get(..size).unwrap_or_default()))?,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => Flow::Continue,
            Err(error) => {
                show(Step::Failed(format!(
                    "{name}: read error ({})",
                    reason(&error)
                )))?;
                return Ok(true);
            }
        };
        if flow == Flow::Closed {
            return Ok(false);
        }
    }
    // After a stop the line in progress is not torn: it was not read to its end.
    if !stop.is_set() {
        show(Step::End)?;
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    /// The names of the steps `read_file` takes, with `answer` after each.
    fn steps(data: &[u8], stop: &Stop, answer: Flow) -> (Vec<String>, bool) {
        let mut seen = Vec::new();
        let failed = read_file(
            &mut io::Cursor::new(data.to_vec()),
            "f",
            "s".to_owned(),
            stop,
            |step| {
                seen.push(format!("{step:?}").split('(').next().unwrap().to_owned());
                Ok(answer)
            },
        )
        .unwrap();
        (seen, failed)
    }

    #[test]
    fn a_file_is_its_source_its_bytes_and_its_end() {
        let (seen, failed) = steps(b"a\n", &Stop::default(), Flow::Continue);
        assert_eq!(seen, ["Source", "Bytes", "End"]);
        assert!(!failed);
    }

    #[test]
    fn after_a_stop_the_end_is_not_told() {
        let stop = Stop::default();
        stop.set();
        let (seen, _) = steps(b"a", &stop, Flow::Continue);
        assert_eq!(seen, ["Source"]);
    }

    #[test]
    fn nobody_reading_stops_the_reading() {
        let (seen, failed) = steps(b"a\n", &Stop::default(), Flow::Closed);
        assert_eq!(seen, ["Source"]);
        assert!(!failed);
    }
}
