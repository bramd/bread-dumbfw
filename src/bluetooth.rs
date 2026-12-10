// SPDX-License-Identifier: MIT
//! Switches the BI 40X's Bluetooth on and off for real: power, firmware over SDIO, and the
//! kernel's Bluetooth stack on the chip's serial port. Nothing can connect yet.
//!
//! Starting takes seconds at worst, so it does not belong in the main loop.

use crate::bluez::{op, Mgmt};
use crate::hci::{self, Hci};
use crate::radio::{self, Image, Radio, Tty, Uart};
use crate::{msleep, partition, say, sys, STICK};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// The firmware to prefer. Without it, stock's own file is used.
const ON_STICK: &str = "dumbfw-bluetooth.bin";
const STOCK_PART: &str = "/dev/mmcblk0p5";
const STOCK_DIR: &str = "usr/lib/firmware/lrdmwl";

static FIRMWARE: OnceLock<Image> = OnceLock::new();
/// High: the chip is on. Apart from `Chip`, so that it can be cut at any moment.
static POWER: OnceLock<sys::GpioOut> = OnceLock::new();

/// Call while the stick is mounted.
pub fn read_stick_firmware() {
    let Ok(data) = std::fs::read(format!("{STICK}/{ON_STICK}")) else { return };
    match Image::parse(data) {
        Ok(image) => {
            say!("bluetooth: {ON_STICK}, {} bytes", image.size());
            let _ = FIRMWARE.set(image);
        }
        Err(e) => say!("bluetooth: {ON_STICK} not used: {e}"),
    }
}

/// The files for Bluetooth on the serial port, which is how the reader is wired.
fn is_stock_firmware(name: &str) -> bool {
    name.starts_with("88W8997_") && name.contains("_sdio_uart_") && name.ends_with(".bin")
}

fn firmware() -> Result<&'static Image, String> {
    if let Some(image) = FIRMWARE.get() {
        return Ok(image);
    }
    let image = partition::read(STOCK_PART, |dir| {
        let dir = format!("{dir}/{STOCK_DIR}");
        let names = std::fs::read_dir(&dir).map_err(|e| e.to_string())?.flatten().filter_map(|e| e.file_name().into_string().ok());
        let name = names.filter(|n| is_stock_firmware(n)).max().ok_or("no file")?;
        let image = std::fs::read(format!("{dir}/{name}")).map_err(|e| e.to_string()).and_then(Image::parse)?;
        say!("bluetooth: stock's {name}, {} bytes", image.size());
        Ok(image)
    });
    let image = image.and_then(|i| i).map_err(|e: String| format!("stock's firmware: {e}"))?;
    Ok(FIRMWARE.get_or_init(|| image))
}

/// Before a reset, which would leave the chip on: stock expects one without firmware.
pub fn cut_power() {
    if let Some(p) = POWER.get() {
        p.set(false);
    }
}

fn bind_sdio(on: bool) {
    if let Err(e) = radio::bind_sdio(on) {
        say!("bluetooth: sdio controller: {e}");
    }
}

pub struct Chip {
    uart: Tty,
    /// Stock keeps this line high and never switches it.
    _power_down: sys::GpioOut,
    attached: bool,
    /// The kernel's number for the running chip.
    hci: Option<u16>,
}

impl Chip {
    /// Takes the chip, which is on after a reset, and switches it off.
    pub fn open() -> Result<Chip, String> {
        bind_sdio(false);
        let power = sys::GpioOut::request("fffff400.gpio", 16, false).ok_or("no power line")?;
        let _ = POWER.set(power);
        let power_down = sys::GpioOut::request("fffffa00.gpio", 26, true).ok_or("no power-down line")?;
        let uart = Tty::open(radio::PORT).map_err(|e| format!("{}: {e}", radio::PORT))?;
        Ok(Chip { uart, _power_down: power_down, attached: false, hci: None })
    }

    fn set_power(&self, on: bool) -> Result<(), String> {
        if POWER.get().is_some_and(|p| p.set(on)) { Ok(()) } else { Err("cannot switch the power".into()) }
    }

    pub fn start(&mut self) -> Result<(), String> {
        let image = firmware()?;
        let mut result = Ok(());
        for attempt in 1..=2 {
            let begin = Instant::now();
            result = self.try_start(image);
            match &result {
                Ok(()) => {
                    say!("bluetooth: on after {} ms", begin.elapsed().as_millis());
                    break;
                }
                Err(e) => say!("bluetooth: attempt {attempt}: {e}"),
            }
            let _ = self.stop();
        }
        result
    }

    fn try_start(&mut self, image: &Image) -> Result<(), String> {
        self.uart.mode(radio::FAST, true).map_err(|e| format!("serial port: {e}"))?;
        self.uart.discard_input();
        self.set_power(true)?;
        let mut sdio = Radio::open().map_err(|e| format!("/dev/radio: {e}"))?;
        bind_sdio(true);
        sdio.wait(Duration::from_secs(2)).ok_or("no chip on sdio")?;
        let loaded = radio::load_sdio(&mut sdio, image, &mut |_| ())?;
        say!("bluetooth: firmware runs, {loaded:?}");
        let begin = Instant::now();
        let mut chip = Hci::new(&mut self.uart);
        while let Err(e) = chip.command_within(hci::op::RESET, &[], Duration::from_millis(100)) {
            if begin.elapsed() > Duration::from_secs(3) {
                return Err(format!("firmware runs, but bluetooth: {e}"));
            }
        }
        // An answer to an earlier attempt would confuse the kernel.
        msleep(200);
        self.uart.discard_input();
        self.attached = true;
        let number = sys::bluetooth_attach(self.uart.file()).map_err(|e| format!("attach: {e}"))? as u16;
        self.hci = Some(number);
        let mut mgmt = Mgmt::open_ready(number, Duration::from_secs(10))?;
        mgmt.command(op::SET_POWERED, &[1]).map_err(|e| format!("power on: {e}"))?;
        Ok(())
    }

    /// Off counts when the power is off, however the rest went.
    pub fn stop(&mut self) -> Result<(), String> {
        if let Some(number) = self.hci.take() {
            let off = Mgmt::open(number).map_err(|e| e.to_string()).and_then(|mut m| m.command(op::SET_POWERED, &[0]));
            if let Err(e) = off {
                say!("bluetooth: power off: {e}");
            }
        }
        if std::mem::take(&mut self.attached) {
            if let Err(e) = sys::bluetooth_detach(self.uart.file()) {
                say!("bluetooth: detach: {e}");
            }
        }
        bind_sdio(false);
        self.set_power(false)?;
        // So that a start right after this finds a chip that has really been off.
        msleep(300);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn stock_firmware_names() {
        assert!(super::is_stock_firmware("88W8997_ST_sdio_uart_v5.5.41.5.bin"));
        for other in ["88W8997_sdio.bin", "88W8997_ST_sdio_sdio_v5.5.41.5.bin", "88W8997_ST_usb_usb_v5.5.41.5.bin", "regulatory.db"] {
            assert!(!super::is_stock_firmware(other));
        }
    }
}
