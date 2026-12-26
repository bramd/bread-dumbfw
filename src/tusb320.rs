// SPDX-License-Identifier: MIT
//! The BI 40X's USB-C port: by its PORT pin the TUSB320 may take either role, so a PC with a
//! USB-C port of its own makes the reader host about half the time, and nothing works. So
//! dumbfw makes the port device only (`DeviceOnly`): sticks go into the USB-A port, which
//! U-Boot boots from too. The other models have no such chip.
//!
//! It also says how much current the source offers, for the charger.

use crate::{msleep, now, say, sys};
use std::fs::File;
use std::io;

/// Bits 5:4: what the source offers, as its device.
const REG_OFFER: u8 = 0x08;
/// Bits 7:6: which side we are.
const REG_STATUS: u8 = 0x09;
const REG_CONTROL: u8 = 0x0a;
/// Register 0x0A, bits 5:4: the mode. 0 follows the PORT pin (as at power-on); 1 is UFP,
/// the device side only. It can only change while nothing is attached.
const MODE_MASK: u8 = 0x30;
const MODE_UFP: u8 = 0x10;
/// Register 0x45, bit 2: Rd and Rp off, so that the other side sees the cable go and the
/// chip becomes unattached. Bits 1:0 are TI's and keep their value.
const REG_TERMINATION: u8 = 0x45;
const DISABLE_RD_RP: u8 = 0x04;
/// Register 9: set when the state changed, which holds the interrupt line low; writing it clears.
const INTERRUPT_STATUS: u8 = 0x10;

pub struct Tusb320(File);

impl Tusb320 {
    pub fn open() -> Option<Self> {
        sys::i2c_open("i2c@f801c000", 0x60).map(Tusb320)
    }

    /// Whether it is the chip we know: only then is its offer used for the charger.
    pub fn is_known(&self) -> bool {
        let name = chip_name(&[0, 1, 2, 3, 4, 5, 6, 7].map(|r| sys::i2c_read_byte(&self.0, r)));
        let known = name == "TUSB320";
        say!("USB-C controller: {name}{}", if known { "" } else { ", not the TUSB320 we know: its current offer is not used" });
        known
    }

    /// 0 nothing, 1 we are host, 2 we are device, 3 an accessory, -1 unreadable.
    fn attached(&self) -> i32 {
        sys::i2c_read_byte(&self.0, REG_STATUS).map_or(-1, |r| (r >> 6) as i32)
    }

    /// The attached state and, as device, the `offer`. `clear` also clears its interrupt, and
    /// reads again if a change in between set it anew, as the datasheet asks.
    pub fn read(&self, clear: bool, offer: bool) -> (i32, Option<u8>) {
        let mut read = (-1, None);
        for _ in 0..4 {
            let a = self.attached();
            read = (a, if offer && a == 2 { sys::i2c_read_byte(&self.0, REG_OFFER) } else { None });
            if !clear || sys::i2c_write_byte(&self.0, REG_STATUS, INTERRUPT_STATUS).is_err() {
                break;
            }
            if sys::i2c_read_byte(&self.0, REG_STATUS).is_none_or(|r| r & INTERRUPT_STATUS == 0) {
                break;
            }
        }
        read
    }

    /// Takes the next step to a port that is device only.
    pub fn keep_device_only(&self, mode: &mut DeviceOnly, attached: i32) {
        match mode.step(now(), attached, sys::i2c_read_byte(&self.0, REG_CONTROL)) {
            Step::Nothing => {}
            Step::SetMode(v) => say!("USB-C: device only: {:?}", sys::i2c_write_byte(&self.0, REG_CONTROL, v)),
            Step::LetGo => say!("USB-C: host, letting go of the cable for the device-only mode: {:?}", self.set_terminations(false)),
            Step::Reconnect => {
                // Twice if need be: while they are off, no cable attaches.
                let r = self.set_terminations(true).or_else(|_| self.set_terminations(true));
                say!("USB-C: host, taking back the cable for the device-only mode: {r:?}");
                if r.is_err() {
                    mode.letting_go = Some(f64::NEG_INFINITY); // again at the next look
                }
            }
        }
    }

    /// Rd and Rp on, or off to let go of the cable.
    fn set_terminations(&self, on: bool) -> io::Result<()> {
        let t = sys::i2c_read_byte(&self.0, REG_TERMINATION).ok_or_else(|| io::Error::other("unreadable"))?;
        let t = if on { t & !DISABLE_RD_RP } else { t | DISABLE_RD_RP };
        sys::i2c_write_byte(&self.0, REG_TERMINATION, t)
    }

    /// Rd and Rp on, if they were off; returns whether that was needed and worked.
    /// The chip keeps them off until it loses power, so after a crash while letting go of a cable no cable attaches.
    pub fn take_back(&self) -> bool {
        let off = sys::i2c_read_byte(&self.0, REG_TERMINATION).is_some_and(|t| t & DISABLE_RD_RP != 0);
        off && self.set_terminations(true).is_ok()
    }

    /// Back to its PORT pin, as stock finds it after power-on: it keeps its mode until it
    /// loses power. With a cable in, it lets go of it for the write.
    pub fn back_to_port_pin(&self) {
        if let Some(control) = sys::i2c_read_byte(&self.0, REG_CONTROL).filter(|&c| is_device_only(c)) {
            if self.attached() > 0 && self.set_terminations(false).is_ok() {
                for _ in 0..20 {
                    if self.attached() == 0 {
                        break;
                    }
                    msleep(50);
                }
            }
            let r = sys::i2c_write_byte(&self.0, REG_CONTROL, port_mode(control));
            say!("USB-C: back to its PORT pin: {r:?}");
        }
        // Also if the main loop had them off to let go of a cable.
        self.take_back();
    }
}

/// From the registers 0x00-0x07 (DEVICE_ID): a TUSB320 spells "TUSB320" from 0x06 down to
/// 0x00, with 0x07 zero.
fn chip_name(id: &[Option<u8>]) -> String {
    let bytes: Option<Vec<u8>> = id.iter().rev().copied().collect();
    match bytes {
        Some(b) => b.iter().filter(|c| **c != 0).map(|&c| if c.is_ascii_graphic() { c as char } else { '?' }).collect(),
        None => "unreadable".into(),
    }
}

/// What the USB-C source offers, by the attached state (2: its device, so it
/// powers us) and `REG_OFFER`.
pub(crate) fn offered_ma(attached: i32, reg8: Option<u8>) -> Option<u16> {
    match (attached, reg8.map(|r| (r >> 4) & 3)) {
        (2, Some(1)) => Some(1500),
        (2, Some(3)) => Some(3000),
        _ => None,
    }
}

pub(crate) fn offer_name(attached: i32, reg8: Option<u8>) -> &'static str {
    match (attached, reg8.map(|r| (r >> 4) & 3)) {
        (2, Some(0)) => "default (500 mA)",
        (2, Some(1)) => "1.5 A",
        (2, Some(2)) => "accessory (500 mA)",
        (2, Some(3)) => "3 A",
        (2, None) => "unreadable",
        (1, _) => "none: we power the port",
        _ => "none",
    }
}

/// Register 0x0A with the mode set to UFP; the debounce time kept, the soft reset bit not set.
fn ufp_mode(control: u8) -> u8 {
    (control & 0xc0) | MODE_UFP
}

/// Register 0x0A with the mode back to the PORT pin; only the debounce time kept.
fn port_mode(control: u8) -> u8 {
    control & 0xc0
}

fn is_device_only(control: u8) -> bool {
    control & MODE_MASK == MODE_UFP
}

/// How long the chip may take to let go after Rd and Rp are off (its debounce is 133 ms).
const LET_GO: f64 = 1.0;
/// While switching: read again this soon.
const SOON: f64 = 0.1;
/// Writes of the mode in a row that didn't stick: then it is only tried again at the
/// chip's next read (its interrupt, or the minute), not every SOON.
const SET_TRIES: u32 = 5;

#[derive(Debug, PartialEq)]
enum Step {
    Nothing,
    /// Write this to `REG_CONTROL`.
    SetMode(u8),
    /// Rd and Rp off or on again (`REG_TERMINATION`, `DISABLE_RD_RP`).
    LetGo,
    Reconnect,
}

/// Makes the port device only. The mode can change only while nothing is attached:
/// - unattached: at once;
/// - as device: at the next unplug, as the role is right already;
/// - as host: it lets go of the cable for a moment (Rd and Rp off), sets the mode and takes
///   it back. If it doesn't let go within `LET_GO`, it waits until the cable goes.
pub struct DeviceOnly {
    letting_go: Option<f64>,
    gave_up: bool,
    again: f64,
    set_tries: u32,
}

impl Default for DeviceOnly {
    fn default() -> Self {
        DeviceOnly { letting_go: None, gave_up: false, again: f64::INFINITY, set_tries: 0 }
    }
}

impl DeviceOnly {
    /// `state`: as from `attached`; `control`: register 0x0A, if it could be read.
    fn step(&mut self, now: f64, state: i32, control: Option<u8>) -> Step {
        self.again = f64::INFINITY;
        if state == 0 {
            self.gave_up = false;
        }
        let set = control.is_some_and(is_device_only);
        if set {
            self.set_tries = 0;
        }
        if let Some(since) = self.letting_go {
            if set || now - since >= LET_GO {
                self.letting_go = None;
                self.gave_up = !set;
                return Step::Reconnect;
            }
            self.again = now + SOON;
            return control.filter(|_| state == 0).map_or(Step::Nothing, |c| Step::SetMode(ufp_mode(c)));
        }
        let Some(control) = control else { return Step::Nothing };
        match (set, state) {
            (true, _) => Step::Nothing,
            (false, 0) => {
                self.set_tries += 1;
                if self.set_tries < SET_TRIES {
                    self.again = now + SOON;
                }
                Step::SetMode(ufp_mode(control))
            }
            (false, 1) if !self.gave_up => {
                self.letting_go = Some(now);
                self.again = now + SOON;
                Step::LetGo
            }
            _ => Step::Nothing,
        }
    }

    /// When to read the chip again while switching.
    pub fn due(&self) -> f64 {
        self.again
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offers() {
        assert_eq!(offered_ma(2, Some(0x10)), Some(1500));
        assert_eq!(offered_ma(2, Some(0x30)), Some(3000));
        assert_eq!(offered_ma(2, Some(0x00)), None);
        assert_eq!(offered_ma(2, Some(0x20)), None);
        assert_eq!(offered_ma(1, Some(0x30)), None);
        assert_eq!(offered_ma(2, None), None);
        assert_eq!(offer_name(2, Some(0x30)), "3 A");
        assert_eq!(offer_name(1, Some(0)), "none: we power the port");
    }

    #[test]
    fn names_of_the_chip() {
        let id = |s: &[u8; 8]| s.iter().map(|b| Some(*b)).collect::<Vec<_>>();
        assert_eq!(chip_name(&id(b"023BSUT\0")), "TUSB320");
        assert_eq!(chip_name(&id(b"123BSUT\0")), "TUSB321");
        assert_eq!(chip_name(&[Some(0x30), None]), "unreadable");
        assert_eq!(chip_name(&id(b"\x01abc\0\0\0\0")), "cba?");
    }

    #[test]
    fn a_mode_that_doesnt_stick_is_not_written_every_tenth_of_a_second() {
        let mut d = DeviceOnly::default();
        for i in 1..=SET_TRIES {
            assert_eq!(d.step(i as f64, 0, Some(0x48)), Step::SetMode(0x50));
            assert_eq!(d.due(), if i < SET_TRIES { i as f64 + SOON } else { f64::INFINITY });
        }
        // Still at the next read, and again soon once it took.
        assert_eq!(d.step(60.0, 0, Some(0x48)), Step::SetMode(0x50));
        assert_eq!(d.due(), f64::INFINITY);
        assert_eq!(d.step(61.0, 0, Some(0x50)), Step::Nothing);
        assert_eq!(d.step(62.0, 0, Some(0x48)), Step::SetMode(0x50));
        assert_eq!(d.due(), 62.0 + SOON);
    }

    #[test]
    fn device_only_at_once_when_unattached() {
        let mut d = DeviceOnly::default();
        // Debounce bits kept, the soft reset bit never set.
        assert_eq!(d.step(1.0, 0, Some(0x48)), Step::SetMode(0x50));
        assert_eq!(d.due(), 1.0 + SOON);
        assert_eq!(d.step(1.1, 0, Some(0x50)), Step::Nothing);
        assert_eq!(d.due(), f64::INFINITY);
        assert_eq!(d.step(5.0, 1, Some(0x50)), Step::Nothing);
    }

    #[test]
    fn as_device_the_mode_waits_for_the_next_unplug() {
        let mut d = DeviceOnly::default();
        assert_eq!(d.step(1.0, 2, Some(0x00)), Step::Nothing);
        assert_eq!(d.due(), f64::INFINITY);
        assert_eq!(d.step(9.0, 0, Some(0x00)), Step::SetMode(0x10));
    }

    #[test]
    fn as_host_it_lets_go_sets_the_mode_and_reconnects() {
        let mut d = DeviceOnly::default();
        assert_eq!(d.step(1.0, 1, Some(0x00)), Step::LetGo);
        assert_eq!(d.step(1.1, 1, Some(0x00)), Step::Nothing);
        assert_eq!(d.due(), 1.1 + SOON);
        assert_eq!(d.step(1.2, 0, Some(0x00)), Step::SetMode(0x10));
        assert_eq!(d.step(1.3, 0, Some(0x10)), Step::Reconnect);
        assert_eq!(d.due(), f64::INFINITY);
        assert_eq!(d.step(1.4, 2, Some(0x10)), Step::Nothing);
    }

    #[test]
    fn a_chip_that_doesnt_let_go_is_left_alone_until_the_cable_goes() {
        let mut d = DeviceOnly::default();
        assert_eq!(d.step(1.0, 1, Some(0x00)), Step::LetGo);
        assert_eq!(d.step(1.5, 1, Some(0x00)), Step::Nothing);
        assert_eq!(d.step(2.0, 1, Some(0x00)), Step::Reconnect);
        assert_eq!(d.due(), f64::INFINITY);
        assert!((3..60).all(|i| d.step(i as f64, 1, Some(0x00)) == Step::Nothing));
        assert_eq!(d.step(61.0, 0, Some(0x00)), Step::SetMode(0x10));
        // The mode didn't take, and the next cable makes us host again: a new try.
        assert_eq!(d.step(62.0, 1, Some(0x00)), Step::LetGo);
    }

    #[test]
    fn a_mode_that_never_sticks_lets_go_only_once_per_cable() {
        let mut d = DeviceOnly::default();
        assert_eq!(d.step(1.0, 1, Some(0x00)), Step::LetGo);
        assert_eq!(d.step(1.1, 0, Some(0x00)), Step::SetMode(0x10));
        assert_eq!(d.step(1.9, 0, Some(0x00)), Step::SetMode(0x10));
        assert_eq!(d.step(2.0, 0, Some(0x00)), Step::Reconnect);
        assert_eq!(d.step(2.2, 1, Some(0x00)), Step::Nothing, "or the cable would go again and again");
        assert_eq!(d.due(), f64::INFINITY);
        assert_eq!(d.step(9.0, 0, Some(0x00)), Step::SetMode(0x10));
        assert_eq!(d.step(10.0, 1, Some(0x00)), Step::LetGo);
    }

    #[test]
    fn an_unread_chip_is_left_alone() {
        let mut d = DeviceOnly::default();
        assert_eq!(d.step(1.0, -1, None), Step::Nothing);
        assert_eq!(d.due(), f64::INFINITY);
    }

    #[test]
    fn a_failed_read_while_letting_go_doesnt_leave_the_cable_off() {
        let mut d = DeviceOnly::default();
        assert_eq!(d.step(1.0, 1, Some(0x00)), Step::LetGo);
        assert_eq!(d.step(1.5, 0, None), Step::Nothing);
        assert_eq!(d.due(), 1.5 + SOON);
        assert_eq!(d.step(2.0, 0, None), Step::Reconnect);
        // Taking it back failed: once more at the next look, whatever that finds.
        d.letting_go = Some(f64::NEG_INFINITY);
        assert_eq!(d.step(60.0, 0, Some(0x10)), Step::Reconnect);
        assert_eq!(d.step(61.0, 0, Some(0x10)), Step::Nothing);
    }

    #[test]
    fn back_to_the_port_pin() {
        assert_eq!(port_mode(0x58), 0x40); // without the soft reset bit
        assert!(is_device_only(0x50) && !is_device_only(0x40) && !is_device_only(0x30));
    }
}
