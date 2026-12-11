// SPDX-License-Identifier: MIT
//! Switches the BI 40X's Bluetooth on and off for real. The first time the chip gets power
//! and its firmware over SDIO, which takes 3 s, 2 of which the firmware needs to start. Then
//! the kernel's Bluetooth stack takes over on the serial port, and on and off are only its
//! commands to the radio. `bthid` does the connections.
//!
//! All this can take seconds, so it does not belong in the main loop.

use crate::bluez::{op, Mgmt};
use crate::hci::{self, Hci};
use crate::radio::{self, Image, Radio, Tty, Uart};
use crate::{msleep, say, sys};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Laird's firmware, put in the image by device/build.sh.
const FIRMWARE: &str = "/etc/dumbfw/bluetooth.bin";

/// For the chip to really be off. 10 ms was enough in 4 of 4 restarts.
const OFF_MS: u64 = 100;

/// High: the chip is on. Apart from `Chip`, so that it can be cut at any moment.
static POWER: OnceLock<sys::GpioOut> = OnceLock::new();

/// Set by `cut_power`: from then on nothing switches the chip on again.
static CUT: AtomicBool = AtomicBool::new(false);

/// Before a reset, which would leave the chip on: stock expects one without firmware. For
/// good, so that a start running meanwhile can't power it again.
pub fn cut_power() {
    CUT.store(true, Ordering::SeqCst);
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
        msleep(OFF_MS);
        let power_down = sys::GpioOut::request("fffffa00.gpio", 26, true).ok_or("no power-down line")?;
        let uart = Tty::open(radio::PORT).map_err(|e| format!("{}: {e}", radio::PORT))?;
        Ok(Chip { uart, _power_down: power_down, attached: false, hci: None })
    }

    /// The kernel's number for the chip, once it runs.
    pub fn number(&self) -> Option<u16> {
        self.hci
    }

    fn set_power(&self, on: bool) -> Result<(), String> {
        if on && CUT.load(Ordering::SeqCst) {
            return Err("the power is cut for a reboot".into());
        }
        if POWER.get().is_some_and(|p| p.set(on)) { Ok(()) } else { Err("cannot switch the power".into()) }
    }

    fn set_radio(number: u16, on: bool) -> Result<(), String> {
        Mgmt::open(number).map_err(|e| e.to_string())?.command(op::SET_POWERED, &[on as u8]).map(|_| ())
    }

    /// Loads the firmware only if the chip doesn't have it yet, or no longer answers.
    /// `loading` is called first in that case, because it takes a while.
    pub fn start(&mut self, loading: impl FnOnce()) -> Result<(), String> {
        let begin = Instant::now();
        if let Some(number) = self.hci {
            match Self::set_radio(number, true) {
                Ok(()) => {
                    say!("bluetooth: on again after {} ms", begin.elapsed().as_millis());
                    return Ok(());
                }
                Err(e) => say!("bluetooth: on again: {e}"),
            }
            self.unload()?;
        }
        loading();
        let image = std::fs::read(FIRMWARE).map_err(|e| e.to_string()).and_then(Image::parse).map_err(|e| format!("{FIRMWARE}: {e}"))?;
        let mut result = Ok(());
        for attempt in 1..=2 {
            let begin = Instant::now();
            result = self.try_start(&image);
            match &result {
                Ok(()) => {
                    say!("bluetooth: on after {} ms", begin.elapsed().as_millis());
                    break;
                }
                Err(e) => say!("bluetooth: attempt {attempt}: {e}"),
            }
            let _ = self.unload();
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
        let mut late = false;
        let mut chip = Hci::new(&mut self.uart);
        while let Err(e) = chip.command_within(hci::op::RESET, &[], Duration::from_millis(100)) {
            if begin.elapsed() > Duration::from_secs(3) {
                return Err(format!("firmware runs, but bluetooth: {e}"));
            }
            late = true;
        }
        // The rest goes over the serial port, which the tester showed to work without the SDIO side.
        drop(sdio);
        bind_sdio(false);
        if late {
            msleep(200); // an answer to an earlier attempt would confuse the kernel
        }
        self.uart.discard_input();
        self.attached = true;
        let number = sys::bluetooth_attach(self.uart.file()).map_err(|e| format!("attach: {e}"))? as u16;
        self.hci = Some(number);
        let mut mgmt = Mgmt::open_ready(number, Duration::from_secs(10))?;
        mgmt.command(op::SET_POWERED, &[1]).map_err(|e| format!("power on: {e}"))?;
        Ok(())
    }

    /// The radio goes off, the chip keeps its firmware. If it doesn't listen, its power goes off.
    pub fn stop(&mut self) -> Result<(), String> {
        let Some(number) = self.hci else { return self.unload() };
        match Self::set_radio(number, false) {
            Ok(()) => {
                say("bluetooth: off, firmware stays loaded");
                Ok(())
            }
            Err(e) => {
                say!("bluetooth: off: {e}");
                self.unload()
            }
        }
    }

    /// Off counts when the power is off, however the rest went.
    fn unload(&mut self) -> Result<(), String> {
        self.hci = None;
        if std::mem::take(&mut self.attached) {
            if let Err(e) = sys::bluetooth_detach(self.uart.file()) {
                say!("bluetooth: detach: {e}");
            }
        }
        bind_sdio(false);
        self.set_power(false)?;
        msleep(OFF_MS);
        Ok(())
    }
}
