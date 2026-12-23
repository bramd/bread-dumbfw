// SPDX-License-Identifier: MIT
//! Deep sleep: the kernel's suspend to RAM, with only the memory kept. On the BI 40X power,
//! the charger and the DS1337 clock's alarm 2 wake the reader (device/dts/bread-sama5d3_bi40.dts).

use crate::{now, read_file, say, sys, write_file};
use std::fs::File;
use std::time::Instant;

// DS1337. Alarm 2 and not the kernel's alarm 1: only its output is wired, as in stock's DT.
const MINUTES: u8 = 0x01;
const HOURS: u8 = 0x02;
const ALARM2: u8 = 0x0b; // minutes, hours, day
const CONTROL: u8 = 0x0e;
const STATUS: u8 = 0x0f;
const ANY_DAY: u8 = 0x80;
const INTCN: u8 = 0x04;
const A2: u8 = 0x02; // enable in CONTROL, flag in STATUS

/// The DS1337's byte registers, read and written over I2C. The firmware talks to the real chip
/// through a `/dev/i2c-*` `File`; the tests, to a model that re-runs the alarm match on every
/// access, as the chip does once a second.
pub trait Rtc {
    fn read_byte(&self, reg: u8) -> Option<u8>;
    fn write_byte(&self, reg: u8, value: u8) -> Option<()>;
}

impl Rtc for File {
    fn read_byte(&self, reg: u8) -> Option<u8> {
        sys::i2c_read_byte(self, reg)
    }
    fn write_byte(&self, reg: u8, value: u8) -> Option<()> {
        sys::i2c_write_byte(self, reg, value).ok()
    }
}

/// The clock's registers, minutes and hours in BCD, some minutes later.
fn later(minutes: u8, hours: u8, after: u32) -> Option<(u8, u8)> {
    let number =
        |b: u8| (b >> 4 < 10 && b & 15 < 10).then_some((b >> 4) as u32 * 10 + (b & 15) as u32);
    let bcd = |n: u32| (n / 10 * 16 + n % 10) as u8;
    // Bit 6 is 12-hour mode, which neither the kernel nor stock uses.
    let (m, h) = (
        number(minutes).filter(|m| *m < 60)?,
        number(hours).filter(|h| *h < 24)?,
    );
    let t = h * 60 + m + after;
    Some((bcd(t % 60), bcd(t / 60 % 24)))
}

/// Wakes the reader when the clock's minute has changed that many times; under a day, and at
/// least 2, as the next change may be too close.
fn set_alarm(rtc: &impl Rtc, minutes: u32) -> Option<()> {
    let (m, h) = later(
        rtc.read_byte(MINUTES)?,
        rtc.read_byte(HOURS)?,
        minutes.clamp(2, 1439),
    )?;
    // Program the new alarm before clearing its flag: the chip re-tests the match once a
    // second and re-latches A2F whether A2IE is on or not, and the previous alarm still
    // matches the current minute when this runs. With the new (later) registers in place,
    // clearing A2F then enabling A2IE leaves no window in which a stale match can re-set it
    // and assert the wake line before suspend. The day/mask register goes first, so a stale
    // mask can't widen the match while the minutes and hours are half-written.
    for (reg, value) in [(ALARM2 + 2, ANY_DAY), (ALARM2, m), (ALARM2 + 1, h)] {
        rtc.write_byte(reg, value)?;
    }
    clear_alarm(rtc)?;
    let control = rtc.read_byte(CONTROL)?;
    rtc.write_byte(CONTROL, control | INTCN | A2)
}

/// INTCN too: without it, as after a power loss, the chip puts 32 kHz on the wake-up line,
/// an interrupt at each edge.
fn alarm_off(control: u8) -> u8 {
    (control & !A2) | INTCN
}

/// Off, and its line high again: the next alarm only wakes by pulling it low.
pub fn clear_alarm(rtc: &impl Rtc) -> Option<()> {
    let control = rtc.read_byte(CONTROL)?;
    rtc.write_byte(CONTROL, alarm_off(control))?;
    let status = rtc.read_byte(STATUS)?;
    rtc.write_byte(STATUS, status & !A2)
}

/// Returns after waking, with the seconds slept. No time slept is an error: the kernel also
/// says it worked when it found a clock still running and didn't sleep.
pub fn suspend(rtc: &File, minutes: u32) -> Result<f64, String> {
    // Without USB's own clock off the kernel doesn't sleep, and it can't wake the reader then.
    for udc in std::fs::read_dir("/sys/class/udc")
        .into_iter()
        .flatten()
        .flatten()
    {
        write_file(
            &format!("{}/device/power/wakeup", udc.path().display()),
            "disabled",
        )
        .map_err(|e| format!("USB wake-up: {e}"))?;
    }
    if !read_file("/sys/power/mem_sleep").is_some_and(|m| m.contains("[deep]")) {
        return Err("this kernel has no deep sleep".into());
    }
    // The alarm also switches the reader off in time, and checks the battery.
    set_alarm(rtc, minutes).ok_or("cannot set the clock's alarm")?;
    let slept = enter();
    if clear_alarm(rtc).is_none() {
        say("deep sleep: cannot clear the clock's alarm");
    }
    slept.and_then(|s| {
        if s >= 1.0 {
            Ok(s)
        } else {
            Err("the kernel did not sleep".into())
        }
    })
}

/// Seconds the reader slept, as the clock counts them: whole ones.
fn enter() -> Result<f64, String> {
    let (with_sleep, without) = (now(), Instant::now());
    write_file("/sys/power/state", "mem").map_err(|e| e.to_string())?;
    Ok(now() - with_sleep - without.elapsed().as_secs_f64())
}

/// What `/sys/power/pm_test` can try, each going further than the one before, and none really
/// sleeping: the kernel comes back by itself after 5 s.
/// Without "processors": with only one, that is the same as "platform".
pub const TESTS: [&str; 4] = ["freezer", "devices", "platform", "core"];

pub fn test(level: &str) -> Result<(), String> {
    write_file("/sys/power/pm_test", level).map_err(|e| e.to_string())?;
    let result = enter();
    write_file("/sys/power/pm_test", "none").map_err(|e| e.to_string())?;
    result.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alarm_time() {
        assert_eq!(later(0x09, 0x08, 2), Some((0x11, 0x08)));
        assert_eq!(later(0x59, 0x23, 60), Some((0x59, 0x00)));
        assert_eq!(later(0x30, 0x19, 45), Some((0x15, 0x20)));
        assert_eq!(later(0x30, 0x19, 1439), Some((0x29, 0x19)));
        // 12-hour mode, and a chip that doesn't answer well.
        assert_eq!(
            (
                later(0x30, 0x47, 2),
                later(0xff, 0xff, 2),
                later(0x60, 0x01, 2)
            ),
            (None, None, None)
        );
    }

    #[test]
    fn alarm_off_quiets_the_wake_line() {
        // As after a power loss, and with the alarm on.
        assert_eq!((alarm_off(0x18), alarm_off(INTCN | A2)), (0x1c, INTCN));
    }

    /// A model of the DS1337 for the alarm-arming logic. On every I2C access it runs the
    /// once-per-second match test that sets the alarm flag (A2F) when alarm 2 matches the
    /// clock — whether or not A2IE is enabled, as the datasheet states. That is the worst case
    /// for a stale match re-latching A2F mid-programming: the real chip tests once a second, so
    /// the few-millisecond I2C window catches at most one tick, but the ordering must hold even
    /// when it lands between every transaction. The open-drain wake line is low while INTCN,
    /// A2IE and A2F are all set.
    struct Chip {
        regs: std::cell::RefCell<[u8; 128]>,
    }

    impl Chip {
        /// Clock at hours:minutes (BCD), alarm 2 set to the same time, A2IE off and A2F clear:
        /// the routine cycle, where the reader wakes from an alarm and re-suspends ~15 s later,
        /// still inside that alarm's minute.
        fn just_fired(hours: u8, minutes: u8) -> Chip {
            let mut regs = [0u8; 128];
            regs[HOURS as usize] = hours;
            regs[MINUTES as usize] = minutes;
            regs[ALARM2 as usize] = minutes;
            regs[ALARM2 as usize + 1] = hours;
            regs[ALARM2 as usize + 2] = ANY_DAY;
            regs[CONTROL as usize] = INTCN;
            regs[STATUS as usize] = 0;
            Chip {
                regs: std::cell::RefCell::new(regs),
            }
        }

        fn a2ie(&self) -> bool {
            self.regs.borrow()[CONTROL as usize] & A2 != 0
        }
        fn a2f(&self) -> bool {
            self.regs.borrow()[STATUS as usize] & A2 != 0
        }
        fn alarm2(&self) -> [u8; 3] {
            let r = self.regs.borrow();
            [
                r[ALARM2 as usize],
                r[ALARM2 as usize + 1],
                r[ALARM2 as usize + 2],
            ]
        }
        fn line_low(&self) -> bool {
            let r = self.regs.borrow();
            r[CONTROL as usize] & INTCN != 0
                && r[CONTROL as usize] & A2 != 0
                && r[STATUS as usize] & A2 != 0
        }

        /// The once-per-second match test: set A2F when alarm 2 (minutes and hours, any day)
        /// equals the clock, regardless of A2IE.
        fn tick(&self) {
            let mut r = self.regs.borrow_mut();
            let (cur_m, cur_h) = (r[MINUTES as usize], r[HOURS as usize]);
            let (al_m, al_h, al_d) = (
                r[ALARM2 as usize],
                r[ALARM2 as usize + 1],
                r[ALARM2 as usize + 2],
            );
            let m_match = al_m & 0x80 != 0 || al_m & 0x7f == cur_m & 0x7f;
            let h_match = al_h & 0x80 != 0 || al_h & 0x7f == cur_h & 0x7f;
            if m_match && h_match && al_d & 0x80 != 0 {
                r[STATUS as usize] |= A2;
            }
        }
    }

    impl Rtc for Chip {
        fn read_byte(&self, reg: u8) -> Option<u8> {
            self.tick();
            let value = self.regs.borrow()[reg as usize];
            self.tick();
            Some(value)
        }
        fn write_byte(&self, reg: u8, value: u8) -> Option<()> {
            self.tick();
            self.regs.borrow_mut()[reg as usize] = value;
            self.tick();
            Some(())
        }
    }

    #[test]
    fn set_alarm_keeps_the_wake_line_high() {
        // The 60-minute alarm is the worst case: the new minutes value equals the current one,
        // so a half-written alarm (new minutes, old hours) still matches while programming.
        for &after in &[2u32, 45, 60] {
            let chip = Chip::just_fired(0x08, 0x30);
            set_alarm(&chip, after);
            assert!(chip.a2ie(), "alarm interrupt enabled at {after} min");
            assert!(!chip.a2f(), "alarm flag stayed clear at {after} min");
            assert!(
                !chip.line_low(),
                "wake line asserted before suspend at {after} min"
            );
            // The alarm registers hold a time later than the clock, never the current minute.
            let [m, h, d] = chip.alarm2();
            assert_eq!(d, ANY_DAY);
            assert!(
                (h, m) != (0x08, 0x30),
                "alarm still matches the current time at {after} min"
            );
        }
    }
}
