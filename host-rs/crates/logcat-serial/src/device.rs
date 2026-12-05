//! The real ports, through the `serialport` crate.

use std::io::{self, ErrorKind, Read as _, Write as _};
use std::time::Duration;

use serialport::{ClearBuffer, SerialPort};

use crate::ports::{self, PortInfo};
use crate::transport::{Bus, Link};

/// How long a read waits for the first byte; also how long a stop may take.
const READ_TIMEOUT: Duration = Duration::from_millis(100);

/// The ports of this computer.
#[derive(Debug, Default)]
pub struct System;

impl Bus for System {
    type Link = Device;

    fn ports(&mut self) -> Vec<PortInfo> {
        ports::list().unwrap_or_default()
    }

    fn open(&mut self, name: &str, baud: u32) -> io::Result<Device> {
        // On Windows both lines are released from the first SetCommState on. On Linux the kernel
        // raises both at open: DTR (download mode) goes down before RTS (reset) does, or the
        // chip would leave reset into download mode.
        let mut port = serialport::new(name, baud)
            .timeout(READ_TIMEOUT)
            .dtr_on_open(false)
            .open()?;
        // A pseudo-terminal has no control lines: not a reason to refuse it.
        let _ = port.write_request_to_send(false);
        let _ = port.write_data_terminal_ready(false);
        // What the driver kept from before the connection is not live output.
        let _ = port.clear(ClearBuffer::Input);
        Ok(Device(port))
    }
}

/// Whether nothing came in time. A timeout of the system is not that: it has its own code.
fn is_idle(error: &io::Error) -> bool {
    error.kind() == ErrorKind::TimedOut && error.raw_os_error().is_none()
}

/// An open port.
pub struct Device(Box<dyn SerialPort>);

impl Link for Device {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self.0.read(buffer) {
            Ok(0) => Err(ErrorKind::UnexpectedEof.into()),
            Ok(count) => Ok(count),
            Err(error) if is_idle(&error) => {
                // A removed device may look idle to read(): it fails here first.
                self.0.bytes_to_read()?;
                Ok(0)
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => Ok(0),
            Err(error) => Err(error),
        }
    }

    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        self.0.write_all(data)?;
        self.0.flush()
    }

    fn set_dtr(&mut self, on: bool) -> io::Result<()> {
        Ok(self.0.write_data_terminal_ready(on)?)
    }

    fn set_rts(&mut self, on: bool) -> io::Result<()> {
        Ok(self.0.write_request_to_send(on)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timeout_of_the_system_is_not_idleness() {
        assert!(is_idle(&ErrorKind::TimedOut.into()));
        assert!(!is_idle(&ErrorKind::Interrupted.into()));
        // ERROR_SEM_TIMEOUT, ETIMEDOUT on Linux.
        let system = io::Error::from_raw_os_error(if cfg!(windows) { 121 } else { 110 });
        assert!(!is_idle(&system));
    }
}
