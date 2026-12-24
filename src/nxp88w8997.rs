// SPDX-License-Identifier: MIT
//! Starts the BI 40X's Bluetooth chip, a Marvell/NXP 88W8997, for bluetooth.rs. Its firmware goes
//! over SDIO (radio.rs), which takes 3 s, 2 of which the firmware needs to start. Then the
//! kernel gets the serial port.

use crate::bluetooth::set_power;
use crate::hci::{self, Hci};
use crate::radio::{self, Image, Radio, Tty, Uart};
use crate::{msleep, say, sys};
use std::time::{Duration, Instant};

/// Laird's firmware, put in the image by device/build.sh.
const FIRMWARE: &str = "/etc/dumbfw/bluetooth.bin";

fn bind_sdio(on: bool) {
    if let Err(e) = radio::bind_sdio(on) {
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
        let uart = Tty::open(radio::PORT).map_err(|e| format!("{}: {e}", radio::PORT))?;
        Ok(Self { uart, _power_down: power_down, attached: false })
    }

    /// Switches the chip on, and returns the kernel's number for it.
    pub fn start(&mut self) -> Result<u16, String> {
        let image = std::fs::read(FIRMWARE).map_err(|e| e.to_string()).and_then(Image::parse).map_err(|e| format!("{FIRMWARE}: {e}"))?;
        self.uart.mode(radio::FAST, true).map_err(|e| format!("serial port: {e}"))?;
        self.uart.discard_input();
        set_power(true)?;
        let mut sdio = Radio::open().map_err(|e| format!("/dev/radio: {e}"))?;
        bind_sdio(true);
        sdio.wait(Duration::from_secs(2)).ok_or("no chip on sdio")?;
        let loaded = radio::load_sdio(&mut sdio, &image, &mut |_| ())?;
        say!("bluetooth: firmware runs, {loaded:?}");
        let late = reset(&mut self.uart, Duration::from_secs(3)).map_err(|e| format!("firmware runs, but bluetooth: {e}"))?;
        // WiFi is never used: its half of the firmware sleeps from now on. Without the SDIO
        // side (unbound next) nothing wakes it. Sent only once both halves are up: the
        // firmware status said ready (WiFi, in `load_sdio`) and Bluetooth answered its
        // reset. Tested on the reader: asleep within a millisecond at every start. If it
        // fails, Bluetooth still comes on: no answer costs at most 2 s, and the log says why.
        let asleep = Instant::now();
        match radio::wifi_deep_sleep(&mut sdio) {
            Ok(0) => say!("bluetooth: wifi asleep after {} ms", asleep.elapsed().as_millis()),
            Ok(result) => say!("bluetooth: wifi refused deep sleep, result {result:#06x}"),
            Err(e) => say!("bluetooth: wifi deep sleep: {e}"),
        }
        // The rest goes over the serial port, which the tester showed to work without the SDIO side.
        drop(sdio);
        bind_sdio(false);
        if late {
            msleep(200); // an answer to an earlier attempt would confuse the kernel
        }
        self.uart.discard_input();
        self.attached = true;
        Ok(sys::bluetooth_attach(self.uart.file()).map_err(|e| format!("attach: {e}"))? as u16)
    }

    /// Takes the chip back from the kernel, before its power goes off.
    pub fn release(&mut self) {
        if std::mem::take(&mut self.attached) {
            if let Err(e) = sys::bluetooth_detach(self.uart.file()) {
                say!("bluetooth: detach: {e}");
            }
        }
        bind_sdio(false);
    }
}

/// Resets Bluetooth, again until it answers; returns whether it took more than one try.
fn reset(uart: &mut dyn Uart, limit: Duration) -> Result<bool, String> {
    let begin = Instant::now();
    let mut late = false;
    let mut chip = Hci::new(uart);
    while let Err(e) = chip.command_within(hci::op::RESET, &[], Duration::from_millis(100)) {
        if begin.elapsed() > limit {
            return Err(e);
        }
        late = true;
    }
    Ok(late)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hci::tests::Canned;

    #[test]
    fn reset_until_an_answer() {
        let answer = vec![4, 0x0e, 4, 1, 0x03, 0x0c, 0];
        let limit = Duration::from_secs(10);
        let mut port = Canned::new([answer.clone()]);
        assert_eq!(reset(&mut port, limit), Ok(false));
        let mut port = Canned::new([vec![], answer]);
        assert_eq!(reset(&mut port, limit), Ok(true));
        assert_eq!(port.sent, [[1, 0x03, 0x0c, 0]; 2]);
        assert_eq!(reset(&mut Canned::new([]), Duration::ZERO), Err("no answer".into()));
    }
}
