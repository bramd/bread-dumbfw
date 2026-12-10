// SPDX-License-Identifier: MIT
//! The reader's hardware clock, which keeps UTC. Only read for now; setting it belongs
//! here too. A user who sets the time in stock changes its offset (settings.rs), not the
//! chip, so the two have to be changed together.

use crate::sys;
use std::fs::File;

/// 2020 to 2099. Any other date is a clock that was never set.
const PLAUSIBLE: std::ops::Range<i64> = 1_577_836_800..4_102_444_800;

pub enum Clock {
    /// The BI 40X's own chip.
    Ds1337(File),
    /// The SoC's clock on the other models, through the kernel's driver.
    Kernel,
}

impl Clock {
    /// The BI 40X's device tree has no clock for the kernel, so falling back there (no I2C bus, as in
    /// the VM) can't give another clock's time.
    pub fn open(ds1337: bool) -> Clock {
        let chip = if ds1337 { sys::i2c_open("i2c@f0014000", 0x68) } else { None };
        chip.map_or(Clock::Kernel, Clock::Ds1337)
    }

    /// Seconds since 1970, local time; `None` when it can't be read or was never set.
    /// Only the sum is checked: the offset may well make up for a chip that is far off.
    pub fn local(&self, offset: i64) -> Option<i64> {
        self.read()?.checked_add(offset).filter(|t| PLAUSIBLE.contains(t))
    }

    fn read(&self) -> Option<i64> {
        match self {
            Clock::Ds1337(f) => {
                // Status register, oscillator stop flag: the time was lost.
                if sys::i2c_read_byte(f, 0x0f)? & 0x80 != 0 {
                    return None;
                }
                // One transfer: the chip holds its registers still meanwhile.
                ds1337_time(&sys::i2c_read_block(f, 0)?)
            }
            Clock::Kernel => crate::read_file("/sys/class/rtc/rtc0/since_epoch")?.trim().parse().ok(),
        }
    }
}

/// Registers 0-6: seconds, minutes, hours, weekday, day, month, year, all BCD.
fn ds1337_time(r: &[u8; 7]) -> Option<i64> {
    let bcd = |v: u8, max: i64| {
        let (tens, ones) = ((v >> 4) as i64, (v & 15) as i64);
        (ones <= 9 && tens * 10 + ones <= max).then_some(tens * 10 + ones)
    };
    if r[2] & 0x40 != 0 {
        return None; // 12-hour mode: Linux, and so stock, never uses it
    }
    let (s, m, h) = (bcd(r[0] & 0x7f, 59)?, bcd(r[1] & 0x7f, 59)?, bcd(r[2] & 0x3f, 23)?);
    let (day, month, year) = (bcd(r[4] & 0x3f, 31)?, bcd(r[5] & 0x1f, 12)?, bcd(r[6], 99)?);
    if day == 0 || month == 0 {
        return None;
    }
    Some(days(2000 + year, month, day) * 86400 + h * 3600 + m * 60 + s)
}

/// Days from 1970-01-01 to a Gregorian date, counting years from March so that the
/// leap day comes last.
fn days(year: i64, month: i64, day: i64) -> i64 {
    let (y, m) = if month > 2 { (year, month - 3) } else { (year - 1, month + 9) };
    365 * y + y / 4 - y / 100 + y / 400 + (153 * m + 2) / 5 + day - 1 - 719_468
}

/// `2026-09-29` and `14:51:43`, from seconds since 1970 in local time.
pub fn date_time(t: i64) -> (String, String) {
    let (day, s) = (t.div_euclid(86400), t.rem_euclid(86400));
    let mut year = 1970 + day.div_euclid(366);
    while days(year + 1, 1, 1) <= day {
        year += 1;
    }
    let month = (1..=12).rev().find(|&m| days(year, m, 1) <= day).unwrap_or(1);
    let date = format!("{year:04}-{month:02}-{:02}", day - days(year, month, 1) + 1);
    (date, format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        for (t, date, time) in [
            (0, "1970-01-01", "00:00:00"),
            (951_782_400, "2000-02-29", "00:00:00"),
            (1_735_689_599, "2024-12-31", "23:59:59"),
            (1_790_167_870, "2026-09-23", "12:51:10"), // from a stock boot log
            (1_835_395_200, "2028-02-29", "00:00:00"),
        ] {
            assert_eq!(date_time(t), (date.into(), time.into()));
        }
        // Every day of 2000-2099 converts there and back.
        for day in days(2000, 1, 1)..=days(2099, 12, 31) {
            let (date, _) = date_time(day * 86400);
            let n: Vec<i64> = date.split('-').map(|p| p.parse().unwrap()).collect();
            assert_eq!(days(n[0], n[1], n[2]), day, "{date}");
        }
    }

    #[test]
    fn ds1337_registers() {
        assert_eq!(ds1337_time(&[0x10, 0x51, 0x12, 4, 0x23, 0x09, 0x26]), Some(1_790_167_870));
        assert_eq!(ds1337_time(&[0x10, 0x51, 0x12, 4, 0x23, 0x89, 0x26]), Some(1_790_167_870)); // century bit
        assert_eq!(ds1337_time(&[0xff; 7]), None);
        assert_eq!(ds1337_time(&[0; 7]), None);
        assert_eq!(ds1337_time(&[0x1a, 0, 0, 1, 1, 1, 0x26]), None); // not BCD
        assert_eq!(ds1337_time(&[0, 0, 0x52, 1, 1, 1, 0x26]), None); // 12-hour mode
    }
}
