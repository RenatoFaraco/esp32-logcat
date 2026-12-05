//! `--save` when the disk fails: the stream goes on, and says so once.
#![allow(missing_docs, clippy::unwrap_used, clippy::indexing_slicing)]

use std::io;
use std::sync::{Arc, Mutex};

use esp_logcat::pipeline::{Event, NoticeKind, Pipeline};
use logcat_wire::session::Timestamp;

/// Accepts `left` writes, then fails like a full disk. Keeps what it took.
#[derive(Clone)]
struct Disk {
    left: Arc<Mutex<usize>>,
    data: Arc<Mutex<Vec<u8>>>,
}

impl io::Write for Disk {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let mut left = self.left.lock().unwrap();
        if *left == 0 {
            return Err(io::Error::other("disk full"));
        }
        *left -= 1;
        self.data.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn time() -> Timestamp {
    Timestamp::MIN
}

fn kinds(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .map(|event| match event {
            Event::Line(..) => "line".to_owned(),
            Event::Notice(kind, _) => kind.name().to_owned(),
            Event::Block { .. } => "block".to_owned(),
        })
        .collect()
}

fn recording(writes: usize) -> (Pipeline, Disk) {
    let disk = Disk {
        left: Arc::new(Mutex::new(writes)),
        data: Arc::default(),
    };
    let mut pipeline = Pipeline::live(Some(time));
    pipeline.record(Box::new(disk.clone()), time);
    (pipeline, disk)
}

#[test]
fn a_failed_write_is_said_once_before_what_it_lost_and_the_stream_goes_on() {
    let (mut pipeline, disk) = recording(2); // the header and the first line
    let mut events = pipeline.feed(b"a\nb\n");
    events.extend(pipeline.connected("connected to COM6".to_owned()));
    events.extend(pipeline.feed(b"c\n"));
    assert_eq!(
        kinds(&events),
        ["line", "save_failed", "line", "connected", "line"]
    );
    let Event::Notice(NoticeKind::SaveFailed, text) = &events[1] else {
        panic!("{events:?}");
    };
    assert_eq!(text, "save stopped: disk full");
    let saved = disk.data.lock().unwrap().clone();
    assert_eq!(
        saved,
        b"# esp-logcat session v1\n0001-01-01T00:00:00.000 a\n"
    );
    assert!(pipeline.summary().starts_with("3 lines"));
}

#[test]
fn a_header_that_cannot_be_written_is_said_at_the_first_record() {
    let (mut pipeline, disk) = recording(0);
    assert_eq!(kinds(&pipeline.feed(b"a\n")), ["save_failed", "line"]);
    assert_eq!(kinds(&pipeline.feed(b"b\n")), ["line"]);
    assert!(disk.data.lock().unwrap().is_empty());
}
