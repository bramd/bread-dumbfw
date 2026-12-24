// SPDX-License-Identifier: MIT
//! Starts the Bluetooth chip of the BI 20X and the Mantis, a Realtek RTL8723DS, for
//! bluetooth.rs. The kernel's own driver (hci_h5) loads its firmware over the serial port. It
//! gets the port only when Bluetooth goes on: at boot it would hold up the kernel.

use crate::bluetooth::{set_power, Module};
use crate::{msleep, say, sys, write_file};
use std::time::{Duration, Instant};

const PORT: &str = "f001c000.serial";
const PORT_DRIVER: &str = "at91_usart_mode";

pub struct Rtl8723ds;

impl Rtl8723ds {
    /// BT_DIS# in the datasheet. High: Bluetooth is on.
    pub fn power_line() -> Option<sys::GpioOut> {
        sys::GpioOut::request("fffffa00.gpio", 25, false)
    }

    pub fn open() -> Result<Self, String> {
        // The port's own name in the DT fits no driver.
        write_file(&format!("/sys/bus/platform/devices/{PORT}/driver_override"), PORT_DRIVER).map_err(|e| format!("{PORT}: {e}"))?;
        Ok(Self)
    }
}

impl Module for Rtl8723ds {
    fn start(&mut self) -> Result<u16, String> {
        set_power(true)?;
        sys::bind(PORT_DRIVER, PORT, true).map_err(|e| format!("{PORT}: {e}"))?;
        // The kernel has a device once the chip answers. The driver waits 0.6 s before it asks.
        let begin = Instant::now();
        while begin.elapsed() < Duration::from_secs(2) {
            if let Some(number) = device() {
                say!("bluetooth: the chip answered {} ms after the driver's start", begin.elapsed().as_millis());
                return Ok(number);
            }
            msleep(10);
        }
        Err("the chip doesn't answer".into())
    }

    fn release(&mut self) {
        if let Err(e) = sys::bind(PORT_DRIVER, PORT, false) {
            say!("bluetooth: {PORT}: {e}");
        }
    }
}

/// The kernel's number for the only Bluetooth chip.
fn device() -> Option<u16> {
    let names = std::fs::read_dir("/sys/class/bluetooth").ok()?;
    names.flatten().find_map(|entry| number(entry.file_name().to_str()?))
}

/// From `hci0`. A connection has a name there too, such as `hci0:11`.
fn number(name: &str) -> Option<u16> {
    name.strip_prefix("hci")?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_numbers() {
        assert_eq!(["hci0", "hci12", "hci0:11", "hci", "rfkill0"].map(number), [Some(0), Some(12), None, None, None]);
    }
}
