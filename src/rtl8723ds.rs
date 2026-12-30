// SPDX-License-Identifier: MIT
//! Starts the Bluetooth chip of the BI 20X and the Mantis, a Realtek RTL8723DS, for
//! btchip.rs. The kernel's own driver (hci_h5) loads its firmware over the serial port. It
//! gets the port only when Bluetooth goes on: at boot it would hold up the kernel.

use crate::btchip::{set_power, Module};
use crate::{say, sys, write_file};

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
    fn start(&mut self) -> Result<(), String> {
        set_power(true)?;
        sys::bind(PORT_DRIVER, PORT, true).map_err(|e| format!("{PORT}: {e}"))
    }

    fn release(&mut self) {
        if let Err(e) = sys::bind(PORT_DRIVER, PORT, false) {
            say!("bluetooth: {PORT}: {e}");
        }
    }
}
