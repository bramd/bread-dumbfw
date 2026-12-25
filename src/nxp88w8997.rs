// SPDX-License-Identifier: MIT
//! Starts the BI 40X's Bluetooth chip, a Marvell/NXP 88W8997, for btchip.rs. Its firmware goes
//! over SDIO (firmware.rs), which takes 3 s, 2 of which the firmware needs to start. Then the
//! kernel gets the serial port.

use crate::btchip::{set_power, Module};
use crate::hci;
use crate::uart::{self, Tty, Uart as _};
use crate::{msleep, say, sys};
use firmware::Image;
use sdio::{poll, reg, Radio, Sdio as _};
use std::time::{Duration, Instant};

pub mod firmware;
mod sdio;
mod wifi;

/// Laird's firmware, put in the image by device/build.sh.
const FIRMWARE: &str = "/etc/dumbfw/bluetooth.bin";

/// Attaches or detaches the chip's SDIO controller, so that the kernel looks for the chip
/// again. The eMMC has another one.
fn bind_sdio(on: bool) {
    if let Err(e) = sys::bind("atmel_mci", "f8000000.mmc", on) {
        say!("bluetooth: sdio controller: {e}");
    }
}

pub struct Nxp88w8997 {
    uart: Tty,
    /// Stock keeps this line high and never switches it.
    _power_down: sys::GpioOut,
    attached: bool,
}

impl Nxp88w8997 {
    /// High: the chip is on. Low from here, with the SDIO controller let go of first.
    pub fn power_line() -> Option<sys::GpioOut> {
        bind_sdio(false);
        sys::GpioOut::request("fffff400.gpio", 16, false)
    }

    pub fn open() -> Result<Self, String> {
        let power_down = sys::GpioOut::request("fffffa00.gpio", 26, true).ok_or("no power-down line")?;
        let uart = Tty::open(uart::PORT).map_err(|e| format!("{}: {e}", uart::PORT))?;
        Ok(Self { uart, _power_down: power_down, attached: false })
    }
}

impl Module for Nxp88w8997 {
    fn start(&mut self) -> Result<u16, String> {
        let image = std::fs::read(FIRMWARE).map_err(|e| e.to_string()).and_then(Image::parse).map_err(|e| format!("{FIRMWARE}: {e}"))?;
        self.uart.set_up(true).map_err(|e| format!("serial port: {e}"))?;
        self.uart.discard_input();
        set_power(true)?;
        let mut sdio = Radio::open().map_err(|e| format!("/dev/radio: {e}"))?;
        bind_sdio(true);
        poll("no chip on sdio", Duration::from_secs(2), || match sdio.read(reg::CARD_STATUS) {
            Err(e) if e.raw_os_error() == Some(libc::ENODEV) => Ok(None),
            r => r.map(Some),
        })?;
        let loaded = firmware::load(&mut sdio, &image)?;
        say!("bluetooth: firmware runs, {loaded:?}");
        let late = hci::reset(&mut self.uart, Duration::from_secs(3)).map_err(|e| format!("firmware runs, but bluetooth: {e}"))?;
        // WiFi is never used: its half of the firmware sleeps from here on, and without the SDIO
        // side (unbound next) nothing wakes it. Only once both halves are up: `firmware::load`
        // saw WiFi ready, and Bluetooth answered its reset. Measured: asleep within 1 ms at
        // every start. If it fails, Bluetooth still comes on, at most 2 s later.
        let asleep = Instant::now();
        match wifi::deep_sleep(&mut sdio) {
            Ok(0) => say!("bluetooth: wifi asleep after {} ms", asleep.elapsed().as_millis()),
            Ok(result) => say!("bluetooth: wifi refused deep sleep, result {result:#06x}"),
            Err(e) => say!("bluetooth: wifi deep sleep: {e}"),
        }
        // The rest goes over the serial port, which works without the SDIO side.
        drop(sdio);
        bind_sdio(false);
        if late {
            msleep(200); // an answer to an earlier attempt would confuse the kernel
        }
        self.uart.discard_input();
        self.attached = true;
        Ok(sys::bluetooth_attach(self.uart.file()).map_err(|e| format!("attach: {e}"))? as u16)
    }

    fn release(&mut self) {
        if std::mem::take(&mut self.attached) {
            if let Err(e) = sys::bluetooth_detach(self.uart.file()) {
                say!("bluetooth: detach: {e}");
            }
        }
        bind_sdio(false);
    }
}
