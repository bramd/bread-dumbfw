// SPDX-License-Identifier: MIT
//! Local time. The kernel sets its own clock from the hardware clock at boot, in UTC. A user
//! who sets the time in stock changes stock's offset to it (settings.rs), not the hardware clock.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// 2020 up to where the kernel's and C's 32-bit time ends, in 2038. Any other date was never set.
const PLAUSIBLE: std::ops::RangeInclusive<i64> = 1_577_836_800..=i32::MAX as i64;

fn utc() -> Duration {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default()
}

/// Seconds since 1970, local time; `None` when the kernel couldn't read the hardware clock or
/// it was never set. Only the sum is checked: the offset may well make up for a clock that is far off.
pub fn local(offset: i64) -> Option<i64> {
    if crate::read_file("/sys/class/rtc/rtc0/hctosys")?.trim() != "1" {
        return None;
    }
    (utc().as_secs() as i64).checked_add(offset).filter(|t| PLAUSIBLE.contains(t))
}

/// Seconds until the clock shows another time.
pub fn until_next_second() -> f64 {
    1.0 - utc().subsec_nanos() as f64 / 1e9
}

/// `2026-09-29` and `14:51:43`, from seconds since 1970 in local time.
pub fn date_time(t: i64) -> (String, String) {
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::gmtime_r(&(t as libc::time_t), &mut tm) };
    (
        format!("{:04}-{:02}-{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday),
        format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        for (t, date, time) in [
            (1_735_689_599, "2024-12-31", "23:59:59"),
            (1_790_167_870, "2026-09-23", "12:51:10"), // from a stock boot log
            (1_835_395_200, "2028-02-29", "00:00:00"),
        ] {
            assert_eq!(date_time(t), (date.into(), time.into()));
        }
    }
}
