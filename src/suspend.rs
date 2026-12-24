// SPDX-License-Identifier: MIT
//! Deep sleep: the kernel's suspend to RAM, with only the memory kept. Power, a cable or
//! charger (device/dts/) and the alarm of the SoC's clock wake the reader.

use crate::{now, read_file, say, sys, write_file};
use std::io;
use std::time::Instant;

/// The SoC's clock. It needn't have the right time.
const CLOCK: &str = "/sys/bus/platform/devices/fffffeb0.rtc/rtc";

/// Wakes the reader after that many seconds; 0 for no alarm.
fn set_alarm(seconds: u32) -> io::Result<()> {
    let clock = std::fs::read_dir(CLOCK)?.next().ok_or(io::ErrorKind::NotFound)??;
    let alarm = format!("{}/wakealarm", clock.path().display());
    // The kernel refuses to replace an alarm.
    write_file(&alarm, "0")?;
    write_file(&alarm, &format!("+{seconds}"))
}

/// The BI 40X's own clock chip has an alarm and a 32 kHz output on a line nothing uses: both off,
/// as they take power.
pub fn quiet_ds1337() {
    const CONTROL: u8 = 0x0e;
    const NO_OUTPUT: u8 = 0x04; // INTCN; the clock keeps running
    let chip = sys::i2c_open_shared("i2c@f0014000", 0x68);
    if chip.is_some_and(|chip| sys::i2c_write_byte(&chip, CONTROL, NO_OUTPUT).is_err()) {
        say("clock: cannot turn its output off");
    }
}

/// Seconds to sleep, with that many left until the reader switches off: at most an hour, for
/// the battery, and long enough to be asleep when the alarm goes.
pub fn sleep_for(off_in: Option<f64>) -> u32 {
    off_in.map_or(3600, |s| s as u32 + 1).clamp(60, 3600)
}

/// Returns after waking, with the seconds slept. No time slept is an error: the kernel also
/// says it worked when it found a clock still running and didn't sleep.
pub fn suspend(seconds: u32) -> Result<f64, String> {
    // Without USB's own clock off the kernel doesn't sleep, and it can't wake the reader then.
    for udc in std::fs::read_dir("/sys/class/udc").into_iter().flatten().flatten() {
        write_file(&format!("{}/device/power/wakeup", udc.path().display()), "disabled").map_err(|e| format!("USB wake-up: {e}"))?;
    }
    if !read_file("/sys/power/mem_sleep").is_some_and(|m| m.contains("[deep]")) {
        return Err("this kernel has no deep sleep".into());
    }
    // The alarm also switches the reader off in time, and checks the battery.
    set_alarm(seconds).map_err(|e| format!("the clock's alarm: {e}"))?;
    let slept = enter();
    if let Err(e) = set_alarm(0) {
        say!("deep sleep: cannot clear the clock's alarm: {e}");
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
    fn sleeps_until_the_reader_switches_off() {
        assert_eq!([None, Some(9000.0), Some(1800.5), Some(0.0)].map(sleep_for), [3600, 3600, 1801, 60]);
    }
}
