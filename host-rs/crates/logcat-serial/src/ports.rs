//! Which ports there are, and whether two of them are the same device.

use std::io;

use serialport::{SerialPortType, UsbPortInfo};

/// Espressif's USB-Serial-JTAG.
const NATIVE_USB: (u16, u16) = (0x303A, 0x1001);

/// On Windows, `serialport` gives the first field of the instance id as the serial number of a
/// device that has none (`6` for `6&20693439&0&2`): it says nothing about the device. Real ones
/// are longer (the native USB has the MAC).
const MIN_SERIAL_NUMBER: usize = 6;

/// A serial port.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PortInfo {
    /// The name to open.
    pub device: String,
    /// USB vendor and product ids.
    pub usb: Option<(u16, u16)>,
    /// USB serial number, when the device has one.
    pub serial_number: Option<String>,
    /// Where it is plugged in.
    pub location: Option<String>,
    /// What the system calls it. Not ours: escape it before showing it.
    pub description: String,
}

impl PortInfo {
    /// Whether it is the native USB-Serial-JTAG of an Espressif chip.
    #[must_use]
    pub fn is_native(&self) -> bool {
        self.usb == Some(NATIVE_USB)
    }

    /// Whether both are the same physical device: the serial number when there is one (native
    /// USB: the MAC), else the USB location (the CH340K has no serial number).
    #[must_use]
    pub fn same_device(&self, other: &Self) -> bool {
        if self.usb.is_none() || self.usb != other.usb {
            return false;
        }
        if self.serial_number.is_some() {
            return self.serial_number == other.serial_number;
        }
        self.location.is_some() && self.location == other.location
    }

    /// Whether this is the port of that name.
    pub(crate) fn is_named(&self, name: &str) -> bool {
        same_name(&self.device, name)
    }

    /// Whether the device can be told from others, so that it can be followed to another name.
    pub(crate) fn has_identity(&self) -> bool {
        self.usb.is_some() && (self.serial_number.is_some() || self.location.is_some())
    }
}

/// Whether both are the name of one port. Windows ignores case (`com6`).
pub(crate) fn same_name(one: &str, other: &str) -> bool {
    if cfg!(windows) {
        one.eq_ignore_ascii_case(other)
    } else {
        one == other
    }
}

/// The ports of this computer.
pub fn list() -> io::Result<Vec<PortInfo>> {
    let ports = serialport::available_ports().map_err(io::Error::from)?;
    Ok(ports
        .into_iter()
        .filter(|port| !(cfg!(target_os = "macos") && is_dial_in(&port.port_name)))
        .map(|port| match port.port_type {
            SerialPortType::UsbPort(usb) => from_usb(port.port_name, usb),
            _ => PortInfo {
                device: port.port_name,
                ..PortInfo::default()
            },
        })
        .collect())
}

/// macOS lists each port twice: `cu.*`, the one to use, and `tty.*`, which waits for a carrier.
fn is_dial_in(name: &str) -> bool {
    name.starts_with("/dev/tty.")
}

fn from_usb(device: String, usb: UsbPortInfo) -> PortInfo {
    PortInfo {
        device,
        usb: Some((usb.vid, usb.pid)),
        serial_number: usb
            .serial_number
            .filter(|number| number.len() >= MIN_SERIAL_NUMBER),
        location: usb.location.map(|place| place.to_string()),
        description: usb.product.unwrap_or_default(),
    }
}

/// The port to use when none was asked for: the only native USB port, else the only port.
#[must_use]
pub fn choose(ports: &[PortInfo]) -> Option<&PortInfo> {
    let mut native = ports.iter().filter(|port| port.is_native());
    match (native.next(), native.next(), ports) {
        (Some(only), None, _) | (None, None, [only]) => Some(only),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn port(device: &str, usb: (u16, u16), serial: Option<&str>, place: Option<&str>) -> PortInfo {
        PortInfo {
            device: device.to_owned(),
            usb: Some(usb),
            serial_number: serial.map(str::to_owned),
            location: place.map(str::to_owned),
            description: String::new(),
        }
    }

    fn native(device: &str, mac: &str) -> PortInfo {
        port(device, NATIVE_USB, Some(mac), None)
    }

    fn bridge(device: &str, place: &str) -> PortInfo {
        port(device, (0x1A86, 0x7522), None, Some(place))
    }

    fn chosen(ports: &[PortInfo]) -> Option<&str> {
        choose(ports).map(|port| port.device.as_str())
    }

    #[test]
    fn the_native_port_is_chosen_then_the_only_one() {
        let com6 = native("COM6", "80:53:E0:0A:5D:AC");
        let com7 = native("COM7", "11:22:33:44:55:66");
        let com10 = bridge("COM10", "1-3.2");
        let com11 = bridge("COM11", "1-3.3");
        assert_eq!(chosen(&[com10.clone(), com6.clone()]), Some("COM6"));
        assert_eq!(chosen(std::slice::from_ref(&com10)), Some("COM10"));
        assert_eq!(chosen(&[]), None);
        assert_eq!(chosen(&[com10, com11]), None);
        assert_eq!(chosen(&[com6, com7]), None);
    }

    #[test]
    fn the_same_device_by_serial_number_or_location() {
        let com6 = native("COM6", "80:53:E0:0A:5D:AC");
        assert!(com6.same_device(&native("COM7", "80:53:E0:0A:5D:AC")));
        assert!(!com6.same_device(&native("COM6", "11:22:33:44:55:66")));
        let com10 = bridge("COM10", "1-3.2");
        assert!(com10.same_device(&bridge("COM8", "1-3.2")));
        assert!(!com10.same_device(&bridge("COM8", "1-4")));
        assert!(!com10.same_device(&com6));
        let unknown = PortInfo {
            device: "COM1".to_owned(),
            ..PortInfo::default()
        };
        assert!(!unknown.same_device(&unknown));
        assert!(!unknown.has_identity());
    }

    #[test]
    fn the_second_name_of_a_port_on_macos() {
        assert!(is_dial_in("/dev/tty.usbmodem1101"));
        assert!(!is_dial_in("/dev/cu.usbmodem1101"));
    }

    fn usb(serial: &str) -> UsbPortInfo {
        UsbPortInfo {
            vid: 0x1A86,
            pid: 0x7522,
            serial_number: Some(serial.to_owned()),
            manufacturer: None,
            product: Some("USB-SERIAL CH340K (COM10)".to_owned()),
            location: Some(serialport::Location::new("1".to_owned(), vec![3, 2])),
        }
    }

    #[test]
    fn the_start_of_an_instance_id_is_not_a_serial_number() {
        let bridge = from_usb("COM10".to_owned(), usb("6"));
        assert_eq!(bridge.serial_number, None);
        assert!(bridge.has_identity());
        let real = from_usb("COM10".to_owned(), usb("80:53:E0:0A:5D:AC"));
        assert_eq!(real.serial_number.as_deref(), Some("80:53:E0:0A:5D:AC"));
    }
}
