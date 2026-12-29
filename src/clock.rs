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
    local_at(&crate::read_file("/sys/class/rtc/rtc0/hctosys")?, utc().as_secs() as i64, offset)
}

fn local_at(hctosys: &str, utc: i64, offset: i64) -> Option<i64> {
    if hctosys.trim() != "1" {
        return None;
    }
    utc.checked_add(offset).filter(|t| PLAUSIBLE.contains(t))
}

pub fn until_next_second() -> f64 {
    1.0 - utc().subsec_nanos() as f64 / 1e9
}

fn parts(t: i64) -> libc::tm {
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::gmtime_r(&(t as libc::time_t), &mut tm) };
    tm
}

fn days_in_month(mut tm: libc::tm) -> i32 {
    // Day 0 of the next month, which timegm makes the last of this one.
    (tm.tm_mon, tm.tm_mday) = (tm.tm_mon + 1, 0);
    unsafe { libc::timegm(&mut tm) };
    tm.tm_mday
}

/// `t` with one more or less in a field, counted from 0 for the year to 5 for the seconds. They
/// go round, the years from 2026 to 2037. With another year or month the day becomes `day`, or
/// the month's last.
pub fn step(t: i64, field: usize, up: bool, day: i32) -> i64 {
    let mut tm = parts(t);
    let days = days_in_month(tm);
    let (value, first, last) = match field {
        0 => (&mut tm.tm_year, 126, 137),
        1 => (&mut tm.tm_mon, 0, 11),
        2 => (&mut tm.tm_mday, 1, days),
        3 => (&mut tm.tm_hour, 0, 23),
        4 => (&mut tm.tm_min, 0, 59),
        _ => (&mut tm.tm_sec, 0, 59),
    };
    *value += if up { 1 } else { -1 };
    if !(first..=last).contains(value) {
        *value = if up { first } else { last };
    }
    if field < 2 {
        tm.tm_mday = day.min(days_in_month(tm));
    }
    unsafe { libc::timegm(&mut tm) as i64 }
}

pub fn day(t: i64) -> i32 {
    parts(t).tm_mday
}

/// `2026-09-29` and `14:51:43`, from seconds since 1970 in local time.
pub fn date_time(t: i64) -> (String, String) {
    let tm = parts(t);
    (
        format!("{:04}-{:02}-{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday),
        format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_time_rather_than_a_wrong_one() {
        const T: i64 = 1_790_167_870;
        assert_eq!(local_at("1", T, 7200), Some(T + 7200));
        assert_eq!(local_at("0", T, 0), None, "the kernel couldn't read the clock");
        assert_eq!(local_at("1", 0, 0), None, "never set");
        assert_eq!(local_at("1", 0, T), Some(T), "the offset makes up for it");
        assert_eq!(local_at("1", T, i32::MAX.into()), None);
        assert_eq!(local_at("1", T, i64::MAX), None);
    }

    #[test]
    fn each_field_steps_and_goes_round() {
        let text = |t| {
            let (date, time) = date_time(t);
            format!("{date} {time}")
        };
        const LAST: i64 = 2_145_916_799; // 2037-12-31 23:59:59
        const FIRST: i64 = 1_767_225_600; // 2026-01-01 00:00:00
        let steps = [
            ("2026-12-31 23:59:59", "2037-01-01 00:00:00"),
            ("2037-01-31 23:59:59", "2026-12-01 00:00:00"),
            ("2037-12-01 23:59:59", "2026-01-31 00:00:00"),
            ("2037-12-31 00:59:59", "2026-01-01 23:00:00"),
            ("2037-12-31 23:00:59", "2026-01-01 00:59:00"),
            ("2037-12-31 23:59:00", "2026-01-01 00:00:59"),
        ];
        for (field, (up, down)) in steps.into_iter().enumerate() {
            let (after, before) = (step(LAST, field, true, 31), step(FIRST, field, false, 1));
            assert_eq!((text(after), text(before)), (up.into(), down.into()));
            assert_eq!([step(after, field, false, 31), step(before, field, true, 1)], [LAST, FIRST]);
        }
    }

    #[test]
    fn a_day_the_month_lacks_is_its_last_one() {
        let date = |t| date_time(t).0;
        let january = 1_832_889_600; // 2028-01-31
        let february = step(january, 1, true, 31);
        assert_eq!([february, step(february, 1, true, 31)].map(date), ["2028-02-29", "2028-03-31"]);
        let next_year = step(february, 0, true, 29);
        assert_eq!([next_year, step(next_year, 0, false, 29)].map(date), ["2029-02-28", "2028-02-29"]);
        assert_eq!(date(step(february, 2, true, 31)), "2028-02-01");
        let past = 1_580_428_800; // 2020-01-31
        assert_eq!([step(past, 0, true, 31), step(past, 0, false, 31)].map(date), ["2026-01-31", "2037-01-31"]);
    }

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
