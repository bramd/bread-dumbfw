// SPDX-License-Identifier: MIT
//! Switches the BI 40X's Bluetooth on and off for real. On, the chip gets power and its
//! firmware over SDIO, which takes 3 s, 2 of which the firmware needs to start. Then the
//! kernel's Bluetooth stack takes over on the serial port. Off, the chip loses its power
//! again: an idle chip with firmware still draws current. `bthid` does the connections.
//!
//! All this can take seconds, so it does not belong in the main loop.

use crate::bluez::{self, op, Mgmt};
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

    /// Loads the firmware, which takes a while: off took the chip's power.
    pub fn start(&mut self) -> Result<(), String> {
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
        let number = sys::bluetooth_attach(self.uart.file()).map_err(|e| format!("attach: {e}"))? as u16;
        self.hci = Some(number);
        let mut mgmt = Mgmt::open_ready(number, Duration::from_secs(10))?;
        // The kernel writes these itself whenever it sets page scan, at each power-on too,
        // so they need no setting again.
        match mgmt.command(op::SET_DEF_SYSTEM_CONFIG, &bluez::page_scan_config()) {
            Ok(_) => say!("bluetooth: page scan {}", bluez::PAGE_SCAN_TEXT),
            Err(e) => say!("bluetooth: page scan defaults: {e}"),
        }
        // BLE is never used: the chip then needs no LE host state. Its answer shows in the
        // chip line ("ble host off").
        match mgmt.command(op::SET_LE, &[0]) {
            Ok(_) => say!("bluetooth: ble off"),
            Err(e) => say!("bluetooth: ble off: {e}"),
        }
        match bluez::lead(number) {
            Ok(()) => say!("bluetooth: we lead every link"),
            Err(e) => say!("bluetooth: leading: {e}"),
        }
        mgmt.command(op::SET_POWERED, &[1]).map_err(|e| format!("power on: {e}"))?;
        Ok(())
    }

    /// Off as if it never was on: links end properly, then the chip loses its power and
    /// firmware. On again loads it again.
    pub fn stop(&mut self) -> Result<(), String> {
        if let Some(number) = self.hci {
            if let Err(e) = Self::set_radio(number, false) {
                say!("bluetooth: off: {e}");
            }
        }
        self.unload()?;
        say("bluetooth: off, chip off");
        Ok(())
    }

    /// Off counts when the power is off, however the rest went. `start` loads the firmware again.
    pub fn unload(&mut self) -> Result<(), String> {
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
