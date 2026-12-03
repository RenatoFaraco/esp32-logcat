//! The esp32-logcat wire format, without I/O.
//!
//! The contract is `docs/context/spec/wire-format.md` and the shared cases in `conformance/`,
//! which the firmware (C++) and the Python host read too. Bytes in, values out: nothing here
//! opens a port or a file, and no input makes it panic.
//!
//! `no_std` with `alloc`, so the firmware crate of ADR-011 can use it.

#![no_std]

extern crate alloc;

pub mod continuity;
pub mod crc;
pub mod encoding;
pub mod fifo;
pub mod frame;
pub mod line;
pub mod reply;
pub mod request;
pub mod session;
pub mod splitter;
