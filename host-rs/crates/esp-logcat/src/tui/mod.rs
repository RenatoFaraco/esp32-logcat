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
use std::sync::mpsc::{Receiver, sync_channel};
use std::time::{Duration, Instant};

use logcat_serial::Stop;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, KeyEventKind};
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
/// If the terminal cannot be used, or the worker cannot start.
pub fn run(
    label: String,
    filter: Filter,
    pipeline: Pipeline,
    source: Source,
    stop: Stop,
) -> io::Result<Ended> {
    // The terminal first: without one (a pipe), nothing was started, and the port closes as
    // `source` is dropped.
    let mut terminal = ratatui::try_init()?;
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

fn follow(
    terminal: &mut DefaultTerminal,
    state: &mut State,
    items: &Receiver<Item>,
) -> io::Result<()> {
    loop {
        terminal.draw(|frame| view::draw(frame, state, Instant::now()))?;
        if event::poll(TICK)? {
            match event::read()? {
                event::Event::Key(key) if key.kind != KeyEventKind::Release => {
                    if state.key(key, Instant::now()) == Action::Quit {
                        return Ok(());
                    }
                }
                event::Event::Mouse(mouse) => state.mouse(mouse),
                _ => {} // a resize is drawn by the next draw
            }
        }
        let arrived: Vec<Item> = items.try_iter().take(DRAIN_LIMIT).collect();
        state.drain(arrived, Instant::now());
    }
}
