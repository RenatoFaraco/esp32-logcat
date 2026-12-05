//! Serial ports: discovery, opening without resetting the board, reconnection.
//!
//! The board facts this relies on are in `docs/context/hardware.md`:
//! - the CH340K bridge drives EN (reset) with RTS and GPIO9 (download mode) with DTR, so the port
//!   is opened with both released;
//! - Windows' `usbser.sys` (native USB) only forwards the control lines when DTR is written, so
//!   DTR is written again after every RTS change;
//! - an EN reset drops the native USB port, which may come back under another COM number.

mod device;
mod ports;
mod transport;

pub use device::System;
pub use ports::{PortInfo, choose, list};
pub use transport::{Bus, Ended, Event, Link, Options, Stop, Transport, Waiting, Writer};
