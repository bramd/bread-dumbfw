// SPDX-License-Identifier: MIT
//! Deep sleep: the kernel's suspend to RAM, with only the memory kept. On the BI 40X power,
//! the charger and the DS1337 clock's alarm 2 wake the reader (device/dts/buttons-bi40.dtsi).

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

/// The clock's registers, minutes and hours in BCD, some minutes later.
fn later(minutes: u8, hours: u8, after: u32) -> Option<(u8, u8)> {
    let number = |b: u8| (b >> 4 < 10 && b & 15 < 10).then_some((b >> 4) as u32 * 10 + (b & 15) as u32);
    let bcd = |n: u32| (n / 10 * 16 + n % 10) as u8;
    // Bit 6 is 12-hour mode, which neither the kernel nor stock uses.
    let (m, h) = (number(minutes).filter(|m| *m < 60)?, number(hours).filter(|h| *h < 24)?);
    let t = h * 60 + m + after;
    Some((bcd(t % 60), bcd(t / 60 % 24)))
}

/// Wakes the reader when the clock's minute has changed that many times; under a day, and at
/// least 2, as the next change may be too close.
fn set_alarm(rtc: &File, minutes: u32) -> Option<()> {
    clear_alarm(rtc)?;
    let (m, h) = later(sys::i2c_read_byte(rtc, MINUTES)?, sys::i2c_read_byte(rtc, HOURS)?, minutes.clamp(2, 1439))?;
    for (reg, value) in [(ALARM2, m), (ALARM2 + 1, h), (ALARM2 + 2, ANY_DAY)] {
        sys::i2c_write_byte(rtc, reg, value).ok()?;
    }
    let control = sys::i2c_read_byte(rtc, CONTROL)?;
    sys::i2c_write_byte(rtc, CONTROL, control | INTCN | A2).ok()
}

/// The control register with INTCN set and alarm 2 disabled, whatever it held: the wake
/// line high and quiet, not toggling at 32 kHz as the chip does out of power-up.
fn alarm_off(control: u8) -> u8 {
    (control & !A2) | INTCN
}

/// Off, and its line high again: the next alarm only wakes by pulling it low.
fn clear_alarm(rtc: &File) -> Option<()> {
    let control = sys::i2c_read_byte(rtc, CONTROL)?;
    sys::i2c_write_byte(rtc, CONTROL, alarm_off(control)).ok()?;
    let status = sys::i2c_read_byte(rtc, STATUS)?;
    sys::i2c_write_byte(rtc, STATUS, status & !A2).ok()
}

/// Configures the clock's control register once, after it is opened: INTCN set so the wake
/// line stays high until an alarm fires. The DS1337 powers up with INTCN=0, outputting a
/// 32.768 kHz square wave on SQW/INTB, which on the BI 40X drives an interrupt storm.
pub fn init(rtc: &File) -> Option<()> {
    clear_alarm(rtc)
}

/// Returns after waking, with the seconds slept. No time slept is an error: the kernel also
/// says it worked when it found a clock still running and didn't sleep.
pub fn suspend(rtc: &File, minutes: u32) -> Result<f64, String> {
    // Without USB's own clock off the kernel doesn't sleep, and it can't wake the reader then.
    for udc in std::fs::read_dir("/sys/class/udc").into_iter().flatten().flatten() {
        write_file(&format!("{}/device/power/wakeup", udc.path().display()), "disabled").map_err(|e| format!("USB wake-up: {e}"))?;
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
    slept.and_then(|s| if s >= 1.0 { Ok(s) } else { Err("the kernel did not sleep".into()) })
}

/// Seconds the reader slept, as the clock counts them: whole ones.
fn enter() -> Result<f64, String> {
    let (with_sleep, without) = (now(), Instant::now());
    write_file("/sys/power/state", "mem").map_err(|e| e.to_string())?;
    Ok(now() - with_sleep - without.elapsed().as_secs_f64())
}

/// What `/sys/power/pm_test` can try, each going further than the one before, and none really
/// sleeping: the kernel comes back by itself after 5 s.
pub const TESTS: [&str; 5] = ["freezer", "devices", "platform", "processors", "core"];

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
        assert_eq!((later(0x30, 0x47, 2), later(0xff, 0xff, 2), later(0x60, 0x01, 2)), (None, None, None));
    }

    #[test]
    fn alarm_off_quiets_the_wake_line() {
        // The control register's power-on state: EOSC=0, RS2=1, RS1=1, INTCN=0 (square wave on).
        assert_eq!(alarm_off(0x18), 0x1c);
        // INTCN set whatever it was; alarm 2 cleared.
        assert_eq!(alarm_off(0), INTCN);
        assert_eq!(alarm_off(A2), INTCN);
        assert_eq!(alarm_off(INTCN | A2), INTCN);
        // Already quiet: unchanged.
        assert_eq!(alarm_off(INTCN), INTCN);
    }
}
