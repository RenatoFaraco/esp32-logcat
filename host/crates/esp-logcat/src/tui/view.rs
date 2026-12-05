//! Draws the state: header, log, status, filter box, footer. Only the lines on the screen are
//! turned into text, however long the history.

use std::time::Instant;

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Position};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Padding, Paragraph};

use crate::pipeline::Event;
use crate::render::{self, Styled};
use crate::tui::state::State;

/// The keys, as the footer of the Textual TUI shows them.
const KEYS: [(&str, &str); 5] = [
    ("space", "pause/follow"),
    ("f", "filter"),
    ("t", "time"),
    ("c", "clear"),
    ("q", "quit"),
];
const PROMPT: &str = "filter: ";

/// Draws the whole screen.
pub fn draw(frame: &mut Frame<'_>, state: &mut State, now: Instant) {
    let error = state.error(now).map(render::escaped);
    let editing = state.editing().is_some();
    let [header, log, error_line, status, filter_box, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(u16::from(error.is_some())),
        Constraint::Length(2),
        Constraint::Length(u16::from(editing)),
        Constraint::Length(1),
    ])
    .areas(frame.area());

    let title = format!("esp-logcat — {}", render::escaped(&state.title()));
    frame.render_widget(
        Paragraph::new(title)
            .alignment(Alignment::Center)
            .style(Style::new().add_modifier(Modifier::REVERSED)),
        header,
    );

    state.set_page(usize::from(log.height));
    let lines = log_lines(state, usize::from(log.height));
    let widest = lines.iter().map(Line::width).max().unwrap_or(0);
    state.set_overflow(widest.saturating_sub(usize::from(log.width)));
    let column = u16::try_from(state.column()).unwrap_or(u16::MAX);
    frame.render_widget(Paragraph::new(lines).scroll((0, column)), log);

    if let Some(error) = error {
        frame.render_widget(
            Paragraph::new(error).style(Style::new().fg(Color::White).bg(Color::Red)),
            error_line,
        );
    }

    let mode = Span::styled(
        state.mode().name(),
        Style::new().add_modifier(Modifier::BOLD),
    );
    let lines = vec![
        Line::from(state.counters(now)),
        Line::from(vec![
            Span::raw(format!("filter: {}   ", render::escaped(&state.filter()))),
            mode,
        ]),
    ];
    frame.render_widget(
        Paragraph::new(lines)
            .block(Block::new().padding(Padding::horizontal(1)))
            .style(Style::new().bg(Color::DarkGray)),
        status,
    );

    if let Some(typed) = state.editing() {
        let text = render::escaped(&typed.text());
        frame.render_widget(Paragraph::new(format!("{PROMPT}{text}")), filter_box);
        let before: String = typed.text().chars().take(typed.cursor()).collect();
        // Columns on the screen, not characters: a CJK character takes two.
        let column = Line::from(format!("{PROMPT}{}", render::escaped(&before))).width();
        let x = filter_box
            .x
            .saturating_add(u16::try_from(column).unwrap_or(u16::MAX));
        frame.set_cursor_position(Position::new(x, filter_box.y));
    }

    let mut keys = Vec::new();
    for (key, what) in KEYS {
        keys.push(Span::styled(
            format!(" {key} "),
            Style::new().add_modifier(Modifier::BOLD | Modifier::REVERSED),
        ));
        keys.push(Span::raw(format!(" {what}  ")));
    }
    frame.render_widget(Paragraph::new(Line::from(keys)), footer);
}

/// The lines at the bottom of the history, `from_bottom` lines up.
fn log_lines(state: &State, height: usize) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = state
        .visible()
        .rev()
        .skip(state.from_bottom())
        .take(height)
        .map(|event| line(state, event))
        .collect();
    lines.reverse();
    lines
}

fn line(state: &State, event: &Event) -> Line<'static> {
    let styled = match event {
        Event::Line(line, time) => {
            render::styled(line, time.as_ref().filter(|_| state.show_time()))
        }
        Event::Notice(kind, text) => render::styled_notice(*kind, text),
        Event::Block { .. } => render::Styled::default(), // only the console reads blocks
    };
    spans(styled)
}

/// The palette of `render` (the same as `stream`), in ratatui's terms.
fn spans(styled: Styled) -> Line<'static> {
    Line::from(
        styled
            .0
            .into_iter()
            .map(|span| Span::styled(span.text, Style::from(span.style)))
            .collect::<Vec<_>>(),
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::indexing_slicing)]

    use super::*;
    use crate::filter::Filter;
    use crate::pipeline::NoticeKind;
    use crate::tui::state::{Item, Status};
    use logcat_wire::line::classify;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn rows(state: &mut State, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| draw(frame, state, Instant::now()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }

    fn feed(state: &mut State, data: &[&[u8]]) {
        let items = data
            .iter()
            .map(|line| {
                Item::Event(
                    Event::Line(classify(line), None),
                    Status {
                        lines: data.len() as u64,
                        ..Status::default()
                    },
                )
            })
            .collect();
        state.drain(items, Instant::now());
    }

    fn key(state: &mut State, code: KeyCode) {
        state.key(KeyEvent::new(code, KeyModifiers::NONE), Instant::now());
    }

    #[test]
    fn header_log_status_and_footer() {
        let mut state = State::new("COM6".to_owned(), Filter::default());
        state.drain(
            vec![Item::Event(
                Event::Notice(NoticeKind::Connected, "connected to COM6".to_owned()),
                Status::default(),
            )],
            Instant::now(),
        );
        feed(&mut state, &[b"0000:000001 0000000010 I APP: hello\n"]);
        let shown = rows(&mut state, 100, 8);
        assert_eq!(shown[0].trim(), "esp-logcat — COM6 · connected");
        assert_eq!(shown[1], "-- connected to COM6 --");
        assert_eq!(shown[2], "0000:000001 0000000010 I APP: hello");
        assert_eq!(
            shown[5],
            " 1 lines · lost 0 · missed 0 · restarts 0 · invalid 0 · hidden 0 · 0/s"
        );
        assert_eq!(shown[6], " filter: *:V   FOLLOWING");
        assert_eq!(
            shown[7],
            " space  pause/follow   f  filter   t  time   c  clear   q  quit"
        );
    }

    #[test]
    fn device_text_and_typed_filters_are_escaped() {
        let mut state = State::new("COM6\x1b[31m".to_owned(), Filter::default());
        feed(&mut state, &[b"I (1) T: a\x07b\n"]);
        key(&mut state, KeyCode::Char('f'));
        state.key(
            KeyEvent::new(KeyCode::Char('\u{1b}'), KeyModifiers::NONE),
            Instant::now(),
        );
        let shown = rows(&mut state, 80, 8);
        assert!(shown[0].contains("COM6\\x1b[31m"));
        assert_eq!(shown[1], "I (1) T: a\\x07b");
        assert_eq!(shown[6], "filter: *:V\\x1b");
        assert!(shown[5].starts_with(" filter: *:V   FOLLOWING"));
    }

    #[test]
    fn a_rejected_filter_is_said_above_the_status() {
        let mut state = State::new("COM6".to_owned(), Filter::default());
        key(&mut state, KeyCode::Char('f'));
        key(&mut state, KeyCode::Char('Z'));
        key(&mut state, KeyCode::Enter);
        let shown = rows(&mut state, 80, 8);
        assert!(shown[3].starts_with("filter not changed: "), "{shown:?}");
        assert_eq!(shown[6], "filter: *:VZ");
    }

    #[test]
    fn long_lines_are_cut_and_scroll_sideways() {
        let mut state = State::new("COM6".to_owned(), Filter::default());
        feed(&mut state, &[b"0123456789abcdefghij\n"]);
        assert_eq!(rows(&mut state, 10, 6)[1], "0123456789");
        key(&mut state, KeyCode::Right);
        assert_eq!(rows(&mut state, 10, 6)[1], "456789abcd");
        for _ in 0..10 {
            key(&mut state, KeyCode::Right);
            rows(&mut state, 10, 6);
        }
        assert_eq!(rows(&mut state, 10, 6)[1], "abcdefghij"); // no further than the end
        key(&mut state, KeyCode::Left);
        assert_eq!(rows(&mut state, 10, 6)[1], "6789abcdef");
    }

    #[test]
    fn the_cursor_counts_columns_not_characters() {
        let mut state = State::new("COM6".to_owned(), Filter::default());
        key(&mut state, KeyCode::Char('f'));
        key(&mut state, KeyCode::Char('\u{4e2d}')); // a CJK character: two columns
        let mut terminal = Terminal::new(TestBackend::new(40, 8)).unwrap();
        terminal
            .draw(|frame| draw(frame, &mut state, Instant::now()))
            .unwrap();
        let cursor = terminal.get_cursor_position().unwrap();
        assert_eq!(cursor.x, 8 + 3 + 2); // "filter: " + "*:V" + the character
    }

    #[test]
    fn a_tiny_or_paused_screen_still_draws() {
        let mut state = State::new("COM6".to_owned(), Filter::default());
        feed(&mut state, &[b"\xe4\xb8\xad\xe6\x96\x87 wide\n"]);
        key(&mut state, KeyCode::Char(' '));
        assert!(rows(&mut state, 60, 6)[4].contains("PAUSED"));
        for (width, height) in [(1, 1), (3, 3), (0, 0), (60, 4)] {
            rows(&mut state, width, height);
        }
    }

    #[test]
    fn the_log_shows_its_end_or_where_it_was_scrolled_to() {
        let mut state = State::new("COM6".to_owned(), Filter::default());
        let lines: Vec<Vec<u8>> = (1..=10)
            .map(|n| format!("line {n}\n").into_bytes())
            .collect();
        let refs: Vec<&[u8]> = lines.iter().map(Vec::as_slice).collect();
        feed(&mut state, &refs);
        let shown = rows(&mut state, 40, 7); // a log of 3 lines
        assert_eq!(&shown[1..4], ["line 8", "line 9", "line 10"]);
        key(&mut state, KeyCode::Up);
        assert_eq!(
            &rows(&mut state, 40, 7)[1..4],
            ["line 7", "line 8", "line 9"]
        );
        key(&mut state, KeyCode::Home);
        assert_eq!(
            &rows(&mut state, 40, 7)[1..4],
            ["line 1", "line 2", "line 3"]
        );
    }

    #[test]
    fn colors_come_from_the_palette_of_stream() {
        let styled = render::styled(&classify(b"0000:000001 0000000010 E APP: x\n"), None);
        let line = spans(styled);
        let level = line.spans.iter().find(|span| span.content == "E").unwrap();
        assert_eq!(level.style.fg, Some(Color::Red));
        assert!(level.style.add_modifier.contains(Modifier::BOLD));
    }
}
