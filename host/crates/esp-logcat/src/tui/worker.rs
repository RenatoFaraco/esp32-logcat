//! The backend of the TUI, in its own thread: the source through the pipeline, and the events to
//! the UI. It never touches the screen; a full queue makes it wait, so a big replay is paced by
//! the UI instead of filling the memory. When the UI goes away, the next send fails and it ends.

use std::io::{self, Read};
use std::sync::mpsc::SyncSender;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use logcat_serial::{Stop, Transport};

use crate::pipeline::{Event, NoticeKind, Pipeline};
use crate::source::{self, read_file};
use crate::stream::Flow;
use crate::tui::state::{Item, Status};

/// How often a stop is looked for while the port is quiet.
const TICK: Duration = Duration::from_millis(100);
/// The name of the worker thread.
pub const NAME: &str = "tui-reader";

/// Where the bytes come from.
pub enum Source {
    /// A serial port, already open.
    Port(Transport),
    /// A saved file.
    File {
        /// The file.
        input: Box<dyn Read + Send>,
        /// Its name, for a read error.
        name: String,
    },
}

/// What the worker leaves: the pipeline (its summary), and whether the file was cut short.
pub type Done = (Pipeline, bool);

/// Starts the worker.
///
/// # Errors
/// If the thread cannot be started.
pub fn spawn(
    pipeline: Pipeline,
    source: Source,
    stop: Stop,
    out: SyncSender<Item>,
) -> io::Result<JoinHandle<Done>> {
    thread::Builder::new()
        .name(NAME.to_owned())
        .spawn(move || run(pipeline, source, &stop, &out))
}

fn run(mut pipeline: Pipeline, source: Source, stop: &Stop, out: &SyncSender<Item>) -> Done {
    let failed = match source {
        Source::Port(transport) => {
            follow(&mut pipeline, &transport, stop, out);
            drop(transport); // the port is closed before the end is told
            false
        }
        Source::File { mut input, name } => {
            let text = format!("replaying {name}");
            read_file(&mut input, &name, text, stop, |step| {
                let events = step.apply(&mut pipeline);
                Ok(send(&pipeline, events, out))
            })
            .unwrap_or(true)
        }
    };
    let _ = out.send(Item::End);
    (pipeline, failed)
}

fn follow(pipeline: &mut Pipeline, transport: &Transport, stop: &Stop, out: &SyncSender<Item>) {
    loop {
        let events = match transport.next(TICK) {
            Ok(Some(input)) => source::take(pipeline, input),
            Ok(None) | Err(_) if stop.is_set() => return,
            Ok(None) => continue,
            // The reader only ends when stopped, or by a bug of its own: said, never fatal.
            Err(_) => {
                let text = "reader stopped: the serial reader ended".to_owned();
                send(
                    pipeline,
                    vec![Event::Notice(NoticeKind::Disconnected, text)],
                    out,
                );
                return;
            }
        };
        if send(pipeline, events, out) == Flow::Closed {
            return;
        }
    }
}

/// Sends the events, with the counters after them. `Closed` when the UI went away.
fn send(pipeline: &Pipeline, events: Vec<Event>, out: &SyncSender<Item>) -> Flow {
    let status = Status::of(pipeline);
    for event in events {
        if out.send(Item::Event(event, status)).is_err() {
            return Flow::Closed;
        }
    }
    Flow::Continue
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use std::sync::mpsc::sync_channel;
    use std::time::Instant;

    fn file(data: &[u8]) -> Source {
        Source::File {
            input: Box::new(io::Cursor::new(data.to_vec())),
            name: "f".to_owned(),
        }
    }

    #[test]
    fn a_file_ends_with_its_end() {
        let (out, items) = sync_channel(100);
        let worker = spawn(
            Pipeline::file(false),
            file(b"0000:000001 0000000010 I APP: a\n"),
            Stop::default(),
            out,
        )
        .unwrap();
        let (pipeline, failed) = worker.join().unwrap();
        let got: Vec<Item> = items.try_iter().collect();
        assert!(!failed);
        assert_eq!(got.len(), 3);
        assert!(
            matches!(&got[0], Item::Event(Event::Notice(NoticeKind::Source, text), _) if text == "replaying f")
        );
        assert!(matches!(&got[1], Item::Event(Event::Line(..), status) if status.lines == 1));
        assert!(matches!(got[2], Item::End));
        assert!(pipeline.summary().starts_with("1 lines"));
    }

    struct Broken;

    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("gone"))
        }
    }

    #[test]
    fn a_read_error_is_told_and_marks_the_file_cut_short() {
        let (out, items) = sync_channel(100);
        let source = Source::File {
            input: Box::new(Broken),
            name: "f".to_owned(),
        };
        let worker = spawn(Pipeline::file(false), source, Stop::default(), out).unwrap();
        let (_, failed) = worker.join().unwrap();
        assert!(failed);
        let texts: Vec<String> = items
            .try_iter()
            .filter_map(|item| match item {
                Item::Event(Event::Notice(_, text), _) => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(texts, ["replaying f", "f: read error (gone)"]);
    }

    #[test]
    fn leaving_with_a_full_queue_ends_the_worker_at_once() {
        let line = b"0000:000001 0000000010 I APP: a\n";
        let big: Vec<u8> = line
            .iter()
            .copied()
            .cycle()
            .take(line.len() * 50_000)
            .collect();
        let (out, items) = sync_channel(10);
        let stop = Stop::default();
        let worker = spawn(Pipeline::file(false), file(&big), stop.clone(), out).unwrap();
        let first = items.recv().unwrap(); // the worker is running, and the queue fills up
        drop(first);
        let start = Instant::now();
        stop.set();
        drop(items);
        worker.join().unwrap();
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    /// What `--save` wrote, shared with the test.
    #[derive(Clone, Default)]
    struct Saved(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl io::Write for Saved {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(data);
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn save_records_the_session_while_showing() {
        let saved = Saved::default();
        let mut pipeline = Pipeline::file(false);
        pipeline.record(Box::new(saved.clone()), || {
            logcat_wire::session::Timestamp::MIN
        });
        let (out, items) = sync_channel(100);
        let line = b"0000:000001 0000000010 I APP: a\n";
        let worker = spawn(pipeline, file(line), Stop::default(), out).unwrap();
        worker.join().unwrap();
        assert_eq!(items.try_iter().count(), 3);
        let file = saved.0.lock().unwrap().clone();
        assert!(file.starts_with(b"# esp-logcat session v1\n"));
        assert!(file.ends_with(
            b"# - raw 303030303a30303030303120303030303030303031302049204150503a20610a\n"
        ));
    }
}
