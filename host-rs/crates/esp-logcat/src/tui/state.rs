//! What the TUI shows and what each key does, without a terminal: the history, the pause, the
//! filter, the counters of the status line. The view draws it; the tests drive it.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent, MouseEventKind,
};

use crate::filter::Filter;
use crate::pipeline::{Event, NoticeKind, Pipeline};
use crate::render;

/// Events kept for redrawing (filter change, time column, resume).
pub const HISTORY: usize = 10_000;
/// Worker to UI; full = the worker waits (a replay is paced, not buffered).
pub const QUEUE: usize = 5_000;
/// Events moved to the screen every tick, at most.
pub const DRAIN_LIMIT: usize = 3_000;
/// The window of the rate.
pub const RATE_WINDOW: Duration = Duration::from_secs(3);
/// How long a rejected filter is said.
const ERROR_TIME: Duration = Duration::from_secs(5);
/// Lines a turn of the mouse wheel scrolls.
const WHEEL: usize = 3;
/// Columns ← and → scroll.
const SIDEWAYS: usize = 4;

/// The counters of the status line, as the worker had them after an event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Status {
    /// Device lines, of every kind.
    pub lines: u64,
    /// Invalid lines.
    pub invalid: u64,
    /// Lines lost.
    pub lost: u64,
    /// Lines written before the connection.
    pub missed: u64,
    /// Restarts of the device.
    pub restarts: u64,
}

impl Status {
    /// The counters of `pipeline` now.
    #[must_use]
    pub fn of(pipeline: &Pipeline) -> Self {
        let counters = pipeline.counters();
        Self {
            lines: pipeline.lines(),
            invalid: pipeline.invalid(),
            lost: counters.lost,
            missed: counters.missed,
            restarts: counters.restarts,
        }
    }
}

/// From the worker to the UI.
#[derive(Debug)]
pub enum Item {
    /// An event, with the counters after the read it came in (a whole read of the port or
    /// of the file: they can be a few lines ahead of the screen).
    Event(Event, Status),
    /// The input ended (the file, or the port after a stop).
    End,
    /// The worker went away without saying so (a bug of its own): said, and the end.
    Lost(String),
}

/// What the UI loop does after a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Goes on.
    Continue,
    /// Leaves the TUI.
    Quit,
}

/// The last word of the status line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// New lines show up as they come.
    Following,
    /// The screen holds still; lines are kept for later.
    Paused,
    /// Nothing more will come.
    Ended,
}

impl Mode {
    /// As the status line shows it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Following => "FOLLOWING",
            Self::Paused => "PAUSED",
            Self::Ended => "ENDED",
        }
    }
}

/// The filter being typed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FilterBox {
    text: Vec<char>,
    cursor: usize,
}

impl FilterBox {
    fn new(text: &str) -> Self {
        let text: Vec<char> = text.chars().collect();
        Self {
            cursor: text.len(),
            text,
        }
    }

    /// What was typed.
    #[must_use]
    pub fn text(&self) -> String {
        self.text.iter().collect()
    }

    /// Characters before the cursor.
    #[must_use]
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    fn edit(&mut self, code: KeyCode) {
        match code {
            KeyCode::Char(character) => {
                self.text.insert(self.cursor, character);
                self.cursor += 1;
            }
            KeyCode::Backspace if self.cursor > 0 => {
                self.cursor -= 1;
                self.text.remove(self.cursor);
            }
            KeyCode::Delete if self.cursor < self.text.len() => {
                self.text.remove(self.cursor);
            }
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(self.text.len()),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.text.len(),
            _ => {}
        }
    }
}

/// The TUI, without the terminal.
#[derive(Debug)]
pub struct State {
    label: String,
    port: &'static str,
    filter: Filter,
    /// A filter other than `*:V` was used: the summary says how many lines it hid.
    filtering: bool,
    /// Every line a filter hid when it came, for the summary (like `stream`).
    hidden_total: u64,
    paused: bool,
    show_time: bool,
    finished: bool,
    history: VecDeque<Event>,
    /// Arrived while paused.
    pending: VecDeque<Event>,
    /// History lines the current filter hides.
    hidden: usize,
    /// When lines came, and how many: the rate.
    arrivals: VecDeque<(Instant, u64)>,
    status: Status,
    /// Lines between the last one shown and the last one there is.
    from_bottom: usize,
    /// Columns cut on the left.
    column: usize,
    /// Lines the log shows at once, as last drawn.
    page: usize,
    editing: Option<FilterBox>,
    error: Option<(String, Instant)>,
}

impl State {
    /// A TUI on `label` (the port, or `replay FILE`), with that filter.
    #[must_use]
    pub fn new(label: String, filter: Filter) -> Self {
        Self {
            label,
            port: "starting",
            filtering: !filter.is_trivial(),
            filter,
            hidden_total: 0,
            paused: false,
            show_time: false,
            finished: false,
            history: VecDeque::new(),
            pending: VecDeque::new(),
            hidden: 0,
            arrivals: VecDeque::new(),
            status: Status::default(),
            from_bottom: 0,
            column: 0,
            page: 1,
            editing: None,
            error: None,
        }
    }

    // ---------------------------------------------------------------- what comes in

    /// Takes what the worker sent since the last tick.
    pub fn drain(&mut self, items: Vec<Item>, now: Instant) {
        let mut batch = Vec::new();
        for item in items {
            match item {
                Item::End => {
                    self.finished = true;
                    if self.port == "replaying" {
                        self.port = "ended";
                    }
                }
                Item::Lost(text) => {
                    self.finished = true;
                    self.port = "disconnected";
                    batch.push(Event::Notice(NoticeKind::Disconnected, text));
                }
                Item::Event(event, status) => {
                    self.status = status;
                    if let Event::Notice(kind, _) = &event {
                        // In the order they came.
                        self.port = port_state(*kind).unwrap_or(self.port);
                    }
                    batch.push(event);
                }
            }
        }
        while self
            .arrivals
            .front()
            .is_some_and(|&(when, _)| now.duration_since(when) > RATE_WINDOW)
        {
            self.arrivals.pop_front();
        }
        if batch.is_empty() {
            return;
        }
        let mut lines = 0;
        for event in &batch {
            if let Event::Line(line, _) = event {
                lines += 1;
                if !self.filter.accepts(line) {
                    self.hidden_total += 1;
                }
            }
        }
        self.arrivals.push_back((now, lines));
        if self.paused {
            self.pending.extend(batch);
            while self.pending.len() > HISTORY {
                self.pending.pop_front();
            }
        } else {
            self.show(batch);
        }
    }

    /// New events on the screen, which follows them.
    fn show(&mut self, batch: impl IntoIterator<Item = Event>) {
        let mut shown = false;
        for event in batch {
            shown |= !self.is_hidden(&event);
            self.remember(event);
        }
        if shown {
            self.from_bottom = 0;
        }
    }

    fn remember(&mut self, event: Event) {
        if self.history.len() == HISTORY
            && let Some(dropped) = self.history.pop_front()
            && self.is_hidden(&dropped)
        {
            self.hidden -= 1;
        }
        if self.is_hidden(&event) {
            self.hidden += 1;
        }
        self.history.push_back(event);
    }

    fn is_hidden(&self, event: &Event) -> bool {
        matches!(event, Event::Line(line, _) if !self.filter.accepts(line))
    }

    // ---------------------------------------------------------------- keys

    /// What a key does.
    pub fn key(&mut self, key: KeyEvent, now: Instant) -> Action {
        // Windows reports the release of a key too.
        if key.kind == KeyEventKind::Release {
            return Action::Continue;
        }
        // In raw mode Ctrl+C is a key, not a signal: coming from `stream`, it means "stop".
        // AltGr comes as Ctrl+Alt on Windows: those are characters (`/`, `?`, `@`, `[`...).
        let control = key.modifiers.contains(KeyModifiers::CONTROL)
            && !key.modifiers.contains(KeyModifiers::ALT);
        if control {
            return if key.code == KeyCode::Char('c') {
                Action::Quit
            } else {
                Action::Continue
            };
        }
        if let Some(typed) = &mut self.editing {
            match key.code {
                KeyCode::Enter => self.apply_filter(now),
                KeyCode::Esc => self.editing = None,
                code => typed.edit(code),
            }
            return Action::Continue;
        }
        match key.code {
            KeyCode::Char('q') => return Action::Quit,
            KeyCode::Char(' ') => self.toggle_pause(),
            KeyCode::Char('f') => self.editing = Some(FilterBox::new(&self.filter.to_string())),
            KeyCode::Char('t') => {
                self.show_time = !self.show_time;
                self.redrawn();
            }
            KeyCode::Char('c') => self.clear(),
            KeyCode::Up => self.scroll_up(1),
            KeyCode::Down => self.scroll_down(1),
            KeyCode::PageUp => self.scroll_up(self.page.saturating_sub(1).max(1)),
            KeyCode::PageDown => self.scroll_down(self.page.saturating_sub(1).max(1)),
            KeyCode::Home => self.scroll_up(usize::MAX),
            KeyCode::End => self.from_bottom = 0,
            KeyCode::Left => self.column = self.column.saturating_sub(SIDEWAYS),
            KeyCode::Right => self.column = self.column.saturating_add(SIDEWAYS),
            _ => {}
        }
        Action::Continue
    }

    /// The mouse wheel scrolls the log.
    pub fn mouse(&mut self, mouse: MouseEvent) {
        match mouse.kind {
            MouseEventKind::ScrollUp => self.scroll_up(WHEEL),
            MouseEventKind::ScrollDown => self.scroll_down(WHEEL),
            _ => {}
        }
    }

    fn toggle_pause(&mut self) {
        self.paused = !self.paused;
        if !self.paused {
            let arrived = std::mem::take(&mut self.pending);
            self.show(arrived);
        }
    }

    fn apply_filter(&mut self, now: Instant) {
        let Some(typed) = &self.editing else {
            return;
        };
        let text = typed.text();
        let specs: Vec<&str> = text.split_whitespace().collect();
        match Filter::parse(&specs) {
            Ok(filter) => {
                self.filtering |= !filter.is_trivial();
                self.filter = filter;
                self.hidden = self.history.iter().filter(|e| self.is_hidden(e)).count();
                self.editing = None;
                self.error = None;
                self.redrawn();
            }
            // The box stays open, to fix what was typed.
            Err(error) => self.error = Some((format!("filter not changed: {error}"), now)),
        }
    }

    /// The history was drawn again: following, the screen goes to its end.
    fn redrawn(&mut self) {
        if !self.paused {
            self.from_bottom = 0;
        }
        self.from_bottom = self.from_bottom.min(self.top());
    }

    fn clear(&mut self) {
        self.history.clear();
        self.pending.clear();
        self.hidden = 0;
        self.from_bottom = 0;
    }

    fn scroll_up(&mut self, lines: usize) {
        self.from_bottom = self.from_bottom.saturating_add(lines).min(self.top());
    }

    fn scroll_down(&mut self, lines: usize) {
        self.from_bottom = self.from_bottom.saturating_sub(lines);
    }

    /// `from_bottom` with the first line at the top of the screen.
    fn top(&self) -> usize {
        // `hidden` counts the hidden events of the history: no need to walk it.
        (self.history.len() - self.hidden).saturating_sub(self.page)
    }

    // ---------------------------------------------------------------- what the view reads

    /// The log is `lines` tall now.
    pub fn set_page(&mut self, lines: usize) {
        self.page = lines.max(1);
        self.from_bottom = self.from_bottom.min(self.top());
    }

    /// The widest line on the screen is `columns` wider than the log: ← and → stay inside.
    pub fn set_overflow(&mut self, columns: usize) {
        self.column = self.column.min(columns);
    }

    /// The history the filter lets through, oldest first.
    pub fn visible(&self) -> impl DoubleEndedIterator<Item = &Event> {
        self.history.iter().filter(|event| !self.is_hidden(event))
    }

    /// Lines between the last one shown and the last one there is.
    #[must_use]
    pub fn from_bottom(&self) -> usize {
        self.from_bottom
    }

    /// Columns cut on the left.
    #[must_use]
    pub fn column(&self) -> usize {
        self.column
    }

    /// The PC time column is on.
    #[must_use]
    pub fn show_time(&self) -> bool {
        self.show_time
    }

    /// The filter being typed, if the box is open.
    #[must_use]
    pub fn editing(&self) -> Option<&FilterBox> {
        self.editing.as_ref()
    }

    /// A rejected filter, for a few seconds.
    #[must_use]
    pub fn error(&self, now: Instant) -> Option<&str> {
        self.error
            .as_ref()
            .filter(|(_, when)| now.duration_since(*when) < ERROR_TIME)
            .map(|(text, _)| text.as_str())
    }

    /// `COM6 · connected`.
    #[must_use]
    pub fn title(&self) -> String {
        format!("{} · {}", self.label, self.port)
    }

    /// The first line of the status, as the Textual TUI writes it.
    #[must_use]
    pub fn counters(&self, now: Instant) -> String {
        let Status {
            lines,
            invalid,
            lost,
            missed,
            restarts,
        } = self.status;
        format!(
            "{lines} lines · lost {lost} · missed {missed} · restarts {restarts} · \
             invalid {invalid} · hidden {} · {}/s",
            self.hidden,
            self.rate(now)
        )
    }

    /// The filter in use, as it is written.
    #[must_use]
    pub fn filter(&self) -> String {
        self.filter.to_string()
    }

    /// Following, paused or ended.
    #[must_use]
    pub fn mode(&self) -> Mode {
        if self.paused {
            Mode::Paused
        } else if self.finished {
            Mode::Ended
        } else {
            Mode::Following
        }
    }

    /// Lines a second over the last 3 s, rounded half to even like Python's `round`.
    #[must_use]
    pub fn rate(&self, now: Instant) -> u64 {
        let lines: u64 = self
            .arrivals
            .iter()
            .filter(|&&(when, _)| now.duration_since(when) <= RATE_WINDOW)
            .map(|&(_, lines)| lines)
            .sum();
        #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
        #[allow(clippy::cast_sign_loss)]
        let rate = (lines as f64 / RATE_WINDOW.as_secs_f64()).round_ties_even() as u64;
        rate
    }

    /// What the summary adds: the lines a filter hid, if one was used.
    #[must_use]
    pub fn hidden_note(&self) -> String {
        if self.filtering {
            format!(" | {} hidden by filter", self.hidden_total)
        } else {
            String::new()
        }
    }

    /// The text of a device line or notice, escaped, without colors: for tests.
    #[must_use]
    pub fn plain(&self, event: &Event) -> String {
        match event {
            Event::Line(line, time) => {
                render::styled(line, time.as_ref().filter(|_| self.show_time)).plain()
            }
            Event::Notice(kind, text) => render::styled_notice(*kind, text).plain(),
            Event::Block { .. } => String::new(), // only the console reads blocks
        }
    }
}

/// The state of the port a notice tells.
fn port_state(kind: NoticeKind) -> Option<&'static str> {
    match kind {
        NoticeKind::Connected => Some("connected"),
        NoticeKind::Disconnected => Some("disconnected"),
        NoticeKind::Waiting => Some("waiting"),
        NoticeKind::Source => Some("replaying"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::indexing_slicing)]

    use super::*;
    use logcat_wire::line::classify;
    use logcat_wire::session::Timestamp;

    fn log(seq: u32, level: char, msg: &str) -> Event {
        let text = format!("0000:{seq:06} {:010} {level} APP: {msg}\n", seq * 10);
        Event::Line(
            classify(text.as_bytes()),
            Timestamp::parse(b"2026-11-08T10:15:02.120"),
        )
    }

    fn notice(kind: NoticeKind, text: &str) -> Event {
        Event::Notice(kind, text.to_owned())
    }

    fn status(lines: u64) -> Status {
        Status {
            lines,
            ..Status::default()
        }
    }

    fn items(events: Vec<Event>) -> Vec<Item> {
        let total = events.len() as u64;
        events
            .into_iter()
            .map(|event| Item::Event(event, status(total)))
            .collect()
    }

    fn press(state: &mut State, keys: &str) -> Action {
        let mut action = Action::Continue;
        for character in keys.chars() {
            action = state.key(
                KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE),
                Instant::now(),
            );
        }
        action
    }

    fn special(state: &mut State, code: KeyCode) {
        state.key(KeyEvent::new(code, KeyModifiers::NONE), Instant::now());
    }

    fn screen(state: &State) -> Vec<String> {
        state.visible().map(|event| state.plain(event)).collect()
    }

    fn tui(filter: &str) -> State {
        let specs: Vec<&str> = filter.split_whitespace().collect();
        let mut state = State::new("COM6".to_owned(), Filter::parse(&specs).unwrap());
        state.set_page(20);
        state
    }

    #[test]
    fn replay_shows_the_lines_and_the_counters() {
        let mut state = tui("");
        let now = Instant::now();
        state.drain(
            items(vec![
                notice(NoticeKind::Source, "replaying f"),
                log(1, 'I', "a"),
                log(2, 'E', "b"),
            ]),
            now,
        );
        assert_eq!(state.title(), "COM6 · replaying");
        assert_eq!(screen(&state).len(), 3);
        assert_eq!(
            state.counters(now),
            "3 lines · lost 0 · missed 0 · restarts 0 · invalid 0 · hidden 0 · 1/s"
        );
        assert_eq!(state.filter(), "*:V");
        assert_eq!(state.mode(), Mode::Following);
        state.drain(vec![Item::End], now);
        assert_eq!(
            (state.title().as_str(), state.mode()),
            ("COM6 · ended", Mode::Ended)
        );
    }

    #[test]
    fn the_rate_is_the_lines_of_the_last_3_s() {
        let start = Instant::now();
        for (count, rate) in [(15_u32, 5), (22, 7), (23, 8)] {
            let mut state = tui("");
            let lines: Vec<Event> = (1..=count).map(|seq| log(seq, 'I', "x")).collect();
            state.drain(items(lines), start);
            assert_eq!(state.rate(start), rate, "{count} lines");
            assert_eq!(state.rate(start + RATE_WINDOW), rate);
            assert_eq!(
                state.rate(start + RATE_WINDOW + Duration::from_millis(1)),
                0
            );
        }
    }

    #[test]
    fn a_filter_edited_live_redraws_the_history() {
        let mut state = tui("");
        state.drain(
            items(vec![log(1, 'I', "info"), log(2, 'W', "warn")]),
            Instant::now(),
        );
        press(&mut state, "f");
        assert_eq!(state.editing().unwrap().text(), "*:V");
        for _ in 0..3 {
            special(&mut state, KeyCode::Backspace);
        }
        press(&mut state, "*:W");
        special(&mut state, KeyCode::Enter);
        assert!(state.editing().is_none());
        assert_eq!(state.filter(), "*:W");
        assert_eq!(screen(&state).len(), 1);
        assert!(state.counters(Instant::now()).contains("hidden 1"));
    }

    #[test]
    fn an_invalid_filter_keeps_the_previous_one_and_the_box() {
        let mut state = tui("*:W");
        let now = Instant::now();
        press(&mut state, "f");
        press(&mut state, " APP:Z");
        state.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), now);
        assert_eq!(state.filter(), "*:W");
        assert!(state.editing().is_some());
        assert!(
            state
                .error(now)
                .unwrap()
                .starts_with("filter not changed: ")
        );
        assert!(state.error(now + ERROR_TIME).is_none());
        special(&mut state, KeyCode::Esc);
        assert!(state.editing().is_none());
    }

    #[test]
    fn typing_a_filter_does_not_trigger_the_shortcuts() {
        let mut state = tui("");
        press(&mut state, "f");
        assert_eq!(press(&mut state, " qtcf"), Action::Continue);
        assert!(!state.show_time());
        assert_eq!(state.mode(), Mode::Following);
        assert_eq!(state.editing().unwrap().text(), "*:V qtcf");
        special(&mut state, KeyCode::Home);
        special(&mut state, KeyCode::Delete);
        assert_eq!(state.editing().unwrap().text(), ":V qtcf");
        assert_eq!(state.editing().unwrap().cursor(), 0);
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(state.key(ctrl_c, Instant::now()), Action::Quit);
    }

    #[test]
    fn time_column_and_clear() {
        let mut state = tui("");
        state.drain(items(vec![log(1, 'I', "a")]), Instant::now());
        assert!(!screen(&state)[0].starts_with("10:15:02.120 "));
        press(&mut state, "t");
        assert!(screen(&state)[0].starts_with("10:15:02.120 "));
        press(&mut state, "c");
        assert!(screen(&state).is_empty());
        assert!(state.counters(Instant::now()).starts_with("1 lines"));
    }

    #[test]
    fn pause_holds_the_view_and_resume_shows_what_arrived() {
        let mut state = tui("");
        let now = Instant::now();
        state.drain(
            items(vec![
                notice(NoticeKind::Connected, "connected to COM6"),
                log(1, 'I', "a"),
            ]),
            now,
        );
        assert_eq!(state.title(), "COM6 · connected");
        press(&mut state, " ");
        state.drain(
            vec![Item::Event(log(2, 'I', "while paused"), status(2))],
            now,
        );
        assert!(!screen(&state).iter().any(|t| t.contains("while paused")));
        assert_eq!(state.mode(), Mode::Paused);
        assert!(state.counters(now).starts_with("2 lines"));
        press(&mut state, "t"); // a redraw keeps the pause
        press(&mut state, "f");
        special(&mut state, KeyCode::Enter);
        assert!(!screen(&state).iter().any(|t| t.contains("while paused")));
        press(&mut state, " ");
        assert!(screen(&state).iter().any(|t| t.contains("while paused")));
        state.drain(
            vec![Item::Event(
                notice(NoticeKind::Disconnected, "COM6: connection lost"),
                status(2),
            )],
            now,
        );
        assert_eq!(state.title(), "COM6 · disconnected");
        assert_eq!(press(&mut state, "q"), Action::Quit);
    }

    #[test]
    fn hidden_counts_the_history_and_clear_resets_it() {
        let mut state = tui("*:W");
        let lines: Vec<Event> = (1..=12_000).map(|seq| log(seq, 'I', "x")).collect();
        state.drain(items(lines), Instant::now());
        assert!(state.counters(Instant::now()).contains("hidden 10000"));
        press(&mut state, "f");
        for _ in 0..3 {
            special(&mut state, KeyCode::Backspace);
        }
        press(&mut state, "*:V");
        special(&mut state, KeyCode::Enter);
        assert!(state.counters(Instant::now()).contains("hidden 0"));
        assert_eq!(screen(&state).len(), HISTORY);
        press(&mut state, "c");
        assert!(state.counters(Instant::now()).contains("hidden 0"));
        // The summary counts every hidden line, like `stream`.
        assert_eq!(state.hidden_note(), " | 12000 hidden by filter");
    }

    #[test]
    fn without_a_filter_the_summary_says_nothing_of_it() {
        let mut state = tui("");
        state.drain(items(vec![log(1, 'I', "a")]), Instant::now());
        assert_eq!(state.hidden_note(), "");
    }

    #[test]
    fn scrolling_stays_inside_the_history_and_new_lines_follow() {
        let mut state = tui("");
        state.set_page(10);
        let lines: Vec<Event> = (1..=30).map(|seq| log(seq, 'I', "x")).collect();
        state.drain(items(lines), Instant::now());
        special(&mut state, KeyCode::PageUp);
        assert_eq!(state.from_bottom(), 9);
        special(&mut state, KeyCode::Home);
        assert_eq!(state.from_bottom(), 20);
        special(&mut state, KeyCode::Up);
        assert_eq!(state.from_bottom(), 20);
        special(&mut state, KeyCode::Down);
        assert_eq!(state.from_bottom(), 19);
        special(&mut state, KeyCode::Right);
        special(&mut state, KeyCode::Right);
        special(&mut state, KeyCode::Left);
        assert_eq!(state.column(), 4);
        state.drain(items(vec![log(31, 'I', "new")]), Instant::now());
        assert_eq!(state.from_bottom(), 0);
        special(&mut state, KeyCode::Home);
        press(&mut state, " ");
        state.drain(items(vec![log(32, 'I', "paused")]), Instant::now());
        assert_eq!(state.from_bottom(), 21); // paused: it stays where it was
    }

    #[test]
    fn the_history_keeps_the_last_events() {
        let mut state = tui("");
        let lines: Vec<Event> = (1..=10_005).map(|seq| log(seq, 'I', "x")).collect();
        state.drain(items(lines), Instant::now());
        let shown = screen(&state);
        assert_eq!(shown.len(), HISTORY);
        assert!(shown[0].starts_with("0000:000006 "));
    }

    #[test]
    fn altgr_characters_go_into_the_filter() {
        let mut state = tui("");
        press(&mut state, "f");
        let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;
        state.key(KeyEvent::new(KeyCode::Char('/'), altgr), Instant::now());
        assert_eq!(state.editing().unwrap().text(), "*:V/");
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(state.key(ctrl_c, Instant::now()), Action::Quit);
    }

    #[test]
    fn while_paused_only_the_last_events_are_kept() {
        let mut state = tui("");
        press(&mut state, " ");
        let lines: Vec<Event> = (1..=10_005).map(|seq| log(seq, 'I', "x")).collect();
        state.drain(items(lines), Instant::now());
        assert!(screen(&state).is_empty());
        press(&mut state, " ");
        let shown = screen(&state);
        assert_eq!(shown.len(), HISTORY);
        assert!(shown[0].starts_with("0000:000006 "));
    }

    #[test]
    fn hidden_lines_do_not_move_the_screen() {
        let mut state = tui("*:W");
        state.set_page(2);
        let warnings: Vec<Event> = (1..=5).map(|seq| log(seq, 'W', "x")).collect();
        state.drain(items(warnings), Instant::now());
        special(&mut state, KeyCode::Up);
        state.drain(items(vec![log(6, 'I', "hidden")]), Instant::now());
        assert_eq!(state.from_bottom(), 1);
        state.drain(items(vec![log(7, 'W', "shown")]), Instant::now());
        assert_eq!(state.from_bottom(), 0);
    }

    #[test]
    fn a_reader_that_went_away_is_said_and_ends() {
        let mut state = tui("");
        state.drain(
            vec![Item::Lost("reader stopped: gone".to_owned())],
            Instant::now(),
        );
        assert_eq!(state.mode(), Mode::Ended);
        assert_eq!(state.title(), "COM6 · disconnected");
        assert_eq!(screen(&state), ["-- reader stopped: gone --"]);
    }

    #[test]
    fn the_release_of_a_key_does_nothing() {
        let mut state = tui("");
        let mut key = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE);
        key.kind = KeyEventKind::Release;
        assert_eq!(state.key(key, Instant::now()), Action::Continue);
    }
}
