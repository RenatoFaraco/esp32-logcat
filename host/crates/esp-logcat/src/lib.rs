//! The esp-logcat host: what a frontend shows, without the frontend.
//!
//! The layers of ADR-008: bytes (logcat-serial) to lines (logcat-wire) to events with statistics
//! ([`pipeline`]), filtered ([`filter`]) and turned into text ([`render`]). Nothing here prints;
//! `stream` and the TUI are consumers.

pub mod console;
pub mod dump;
pub mod filter;
pub mod pipeline;
pub mod render;
pub mod shell;
pub mod source;
pub mod stream;
pub mod tui;
