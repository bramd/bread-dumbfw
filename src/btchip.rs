// SPDX-License-Identifier: MIT
//! What both Bluetooth chips share. On, the chip gets power, its own file starts it
//! (nxp88w8997.rs or rtl8723ds.rs), and the kernel's Bluetooth stack takes over. Off, it loses
//! its power again: an idle chip with firmware still draws current. `bthid` does the
//! connections.
//!
//! All this can take seconds, so it does not belong in the main loop.

use crate::bluez::{self, op, Mgmt};
use crate::nxp88w8997::Nxp88w8997;
use crate::rtl8723ds::Rtl8723ds;
use crate::{msleep, say, sys};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// For the chip to really be off: the Realtek's least. The BI 40X's needs 10 ms.
const OFF_MS: u64 = 250;

/// High: the chip is on. Apart from `Chip`, so that it can be cut at any moment.
static POWER: OnceLock<sys::GpioOut> = OnceLock::new();

/// Set by `cut_power`: from then on nothing switches the chip on again.
static CUT: AtomicBool = AtomicBool::new(false);

/// Before a reset, which would leave the chip on: stock on the BI 40X expects
/// one without firmware. For good, so that a start running meanwhile can't power it again.
pub fn cut_power() {
    CUT.store(true, Ordering::SeqCst);
    if let Some(p) = POWER.get() {
        p.set(false);
    }
}

/// On from the chip's own file, once it is ready for the power.
pub(crate) fn set_power(on: bool) -> Result<(), String> {
    if on && CUT.load(Ordering::SeqCst) {
        return Err("the power is cut for a reboot".into());
    }
    if !POWER.get().is_some_and(|p| p.set(on)) {
        return Err("cannot switch the power".into());
    }
    if on && CUT.load(Ordering::SeqCst) {
        cut_power(); // it came just before we switched on
        return Err("the power is cut for a reboot".into());
    }
    Ok(())
}

/// Starts, and once more if that fails. After each failure `undo`.
fn twice<T>(it: &mut T, start: impl Fn(&mut T) -> Result<(), String>, undo: impl Fn(&mut T)) -> Result<(), String> {
    let mut result = Ok(());
    for attempt in 1..=2 {
        let begin = Instant::now();
        result = start(it);
        match &result {
            Ok(()) => {
                say!("bluetooth: on after {} ms", begin.elapsed().as_millis());
                break;
            }
            Err(e) => say!("bluetooth: attempt {attempt}: {e}"),
        }
        undo(it);
    }
    result
}

/// What each kind of chip does its own way.
pub(crate) trait Module: Send {
    /// Switches the chip on, and returns the kernel's number for it.
    fn start(&mut self) -> Result<u16, String>;
    /// Takes the chip back from the kernel, before its power goes off.
    fn release(&mut self);
}

pub struct Chip {
    chip: Box<dyn Module>,
    hci: Option<u16>,
}

impl Chip {
    /// Takes the chip, which is off since the kernel's start.
    pub fn open(bi40x: bool) -> Result<Chip, String> {
        let line = if bi40x { Nxp88w8997::power_line() } else { Rtl8723ds::power_line() };
        let _ = POWER.set(line.ok_or("no power line")?);
        let chip: Box<dyn Module> = if bi40x { Box::new(Nxp88w8997::open()?) } else { Box::new(Rtl8723ds::open()?) };
        Ok(Chip { chip, hci: None })
    }

    /// The kernel's number for the chip, once it runs.
    pub fn number(&self) -> Option<u16> {
        self.hci
    }

    /// Loads the firmware, which takes a while: off took the chip's power.
    pub fn start(&mut self) -> Result<(), String> {
        twice(self, Self::try_start, |chip| {
            let _ = chip.unload();
        })
    }

    fn try_start(&mut self) -> Result<(), String> {
        let mut mgmt = Mgmt::open(0xffff)?; // no chip yet
        let number = self.chip.start()?;
        self.hci = Some(number);
        mgmt.wait_added(number, Duration::from_secs(10))?;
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
        match bluez::set_link_defaults(number) {
            Ok(()) => say!("bluetooth: links: role switch and sniff allowed, lead not asked for, calls for {} ms", u32::from(bluez::PAGE_TIMEOUT) * 5 / 8),
            Err(e) => say!("bluetooth: link defaults: {e}"),
        }
        mgmt.command(op::SET_POWERED, &[1]).map_err(|e| format!("power on: {e}"))?;
        Ok(())
    }

    /// Off as if it never was on: links end properly, then the chip loses its power and firmware.
    pub fn stop(&mut self) -> Result<(), String> {
        if let Some(number) = self.hci {
            let off = Mgmt::open(number).and_then(|mut mgmt| mgmt.command(op::SET_POWERED, &[0]));
            if let Err(e) = off {
                say!("bluetooth: off: {e}");
            }
        }
        self.unload()?;
        say("bluetooth: off, chip off");
        Ok(())
    }

    /// Off counts when the power is off, however the rest went.
    fn unload(&mut self) -> Result<(), String> {
        self.hci = None;
        self.chip.release();
        set_power(false)?;
        msleep(OFF_MS);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU8;

    #[test]
    fn a_failed_start_gives_the_chip_back() {
        struct Fake(std::sync::Arc<AtomicU8>);
        impl Module for Fake {
            fn start(&mut self) -> Result<u16, String> {
                Err("no answer".into())
            }
            fn release(&mut self) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
        // Without a power line here, so that switching off fails too.
        // Without Bluetooth in the kernel it fails before the fake is asked.
        let released = std::sync::Arc::default();
        let mut chip = Chip { chip: Box::new(Fake(std::sync::Arc::clone(&released))), hci: Some(7) };
        assert!(chip.start().is_err());
        assert_eq!((released.load(Ordering::Relaxed), chip.number()), (2, None), "after both attempts");
    }

    #[test]
    fn tries_twice() {
        // The attempts that fail, then what was done and how it ended.
        for (failing, steps, ok) in [(0, "s", true), (1, "sus", true), (2, "susu", false)] {
            let mut done = String::new();
            let start = |done: &mut String| {
                done.push('s');
                if done.matches('s').count() > failing { Ok(()) } else { Err("no".into()) }
            };
            assert_eq!(twice(&mut done, start, |done| done.push('u')).is_ok(), ok);
            assert_eq!(done, steps);
        }
    }

    #[test]
    fn no_power_after_the_cut() {
        assert_eq!(set_power(true).unwrap_err(), "cannot switch the power"); // no line here
        cut_power();
        assert_eq!(set_power(true).unwrap_err(), "the power is cut for a reboot");
    }
}
