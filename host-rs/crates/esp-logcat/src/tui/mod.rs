//! `esp-logcat tui`: follow the device interactively (scroll, pause, change the filter live).
//!
//! Threads: a worker ([`worker`]) runs the backend (source, pipeline, `--save`) and only sends
//! events through a bounded queue. The UI moves at most [`state::DRAIN_LIMIT`] of them every
//! 50 ms and draws once, so ~1 kHz of device lines costs ~20 screen updates a second. The keys
//! and the status line are those of the Textual TUI (`host/src/esp_logcat/tui/app.py`).

pub mod state;
pub mod view;
pub mod worker;

use std::io;
use std::panic;
use std::sync::mpsc::{Receiver, TryRecvError, sync_channel};
use std::thread;
use std::time::{Duration, Instant};

use logcat_serial::Stop;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, KeyEventKind, MouseEventKind,
};
use ratatui::crossterm::execute;

use crate::filter::Filter;
use crate::pipeline::Pipeline;
use state::{Action, DRAIN_LIMIT, Item, QUEUE, State};
use worker::Source;

/// How often the UI takes what the worker sent.
const TICK: Duration = Duration::from_millis(50);

/// How a TUI session ended.
#[derive(Debug)]
pub struct Ended {
    /// The summary of the session, for the terminal after the TUI.
    pub summary: String,
    /// The file could not be read to its end.
    pub failed: bool,
}

/// Runs the TUI on `label` until `q` or Ctrl+C. `stop` is the one the transport was started
/// with: leaving sets it.
///
/// # Errors
/// If the terminal cannot be used, or the worker cannot start or panics.
pub fn run(
    label: String,
    filter: Filter,
    pipeline: Pipeline,
    source: Source,
    stop: Stop,
) -> io::Result<Ended> {
    // The terminal first: if it cannot be set up, nothing else was started (the port closes as
    // `source` is dropped). A failure halfway (raw mode on, the screen not) is undone.
    let mut terminal = ratatui::try_init().inspect_err(|_| ratatui::restore())?;
    guard_panics();
    let (out, items) = sync_channel(QUEUE);
    let worker = match worker::spawn(pipeline, source, stop.clone(), out) {
        Ok(worker) => worker,
        Err(error) => {
            ratatui::restore();
            return Err(error);
        }
    };
    let mut state = State::new(label, filter);
    let shown = execute!(io::stdout(), EnableMouseCapture)
        .and_then(|()| follow(&mut terminal, &mut state, &items));
    let _ = execute!(io::stdout(), DisableMouseCapture);
    ratatui::restore();

    // The worker ends at its next send, or at the next look at `stop`.
    stop.set();
    drop(items);
    let (pipeline, failed) = worker
        .join()
        .map_err(|_| io::Error::other("the reader thread panicked"))?;
    shown?;
    Ok(Ended {
        summary: pipeline.summary() + &state.hidden_note(),
        failed,
    })
}

/// A panic gives the terminal back as it was, mouse included. Not from the worker: the screen
/// is still in use, and the UI says the reader stopped.
fn guard_panics() {
    let restore = panic::take_hook(); // ratatui's: raw mode and screen, then the message
    panic::set_hook(Box::new(move |info| {
        if thread::current().name() == Some(worker::NAME) {
            return;
        }
        let _ = execute!(io::stdout(), DisableMouseCapture);
        restore(info);
    }));
}

fn follow(
    terminal: &mut DefaultTerminal,
    state: &mut State,
    items: &Receiver<Item>,
) -> io::Result<()> {
    let mut ended = false;
    loop {
        terminal.draw(|frame| view::draw(frame, state, Instant::now()))?;
        // Until the tick, or an input that changes the screen: the mouse moving over the
        // window does not draw it again.
        let tick = Instant::now() + TICK;
        while event::poll(tick.saturating_duration_since(Instant::now()))? {
            match event::read()? {
                event::Event::Key(key) if key.kind != KeyEventKind::Release => {
                    if state.key(key, Instant::now()) == Action::Quit {
                        return Ok(());
                    }
                    break;
                }
                event::Event::Mouse(mouse)
                    if matches!(
                        mouse.kind,
                        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                    ) =>
                {
                    state.mouse(mouse);
                    break;
                }
                event::Event::Resize(..) => break,
                _ => {}
            }
        }
        state.drain(take(items, &mut ended), Instant::now());
    }
}

/// What the worker sent, up to [`DRAIN_LIMIT`]. A worker gone without its end is said once.
fn take(items: &Receiver<Item>, ended: &mut bool) -> Vec<Item> {
    let mut arrived = Vec::new();
    while arrived.len() < DRAIN_LIMIT {
        match items.try_recv() {
            Ok(item) => {
                *ended |= matches!(item, Item::End);
                arrived.push(item);
            }
            Err(TryRecvError::Empty) => break,
            Err(TryRecvError::Disconnected) => {
                if !*ended {
                    *ended = true;
                    arrived.push(Item::Lost(
                        "reader stopped: the reader thread panicked".to_owned(),
                    ));
                }
                break;
            }
        }
    }
    arrived
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_worker_gone_without_its_end_is_said_once() {
        let (out, items) = sync_channel(4);
        drop(out);
        let mut ended = false;
        let arrived = take(&items, &mut ended);
        assert!(matches!(arrived.as_slice(), [Item::Lost(_)]));
        assert!(take(&items, &mut ended).is_empty());
    }

    #[test]
    fn a_worker_that_ended_is_not_lost() {
        let (out, items) = sync_channel(4);
        out.send(Item::End).unwrap();
        drop(out);
        let mut ended = false;
        assert!(matches!(take(&items, &mut ended).as_slice(), [Item::End]));
        assert!(take(&items, &mut ended).is_empty());
    }
}
