// SPDX-License-Identifier: MIT
//! Deep sleep, switching off, and what comes before either. When is up to `Sleep`.
//!
//! Deep sleep is the kernel's suspend to RAM, with only the memory kept. Power, a cable or
//! charger (device/dts/) and the alarm of the SoC's clock wake the reader.

use super::*;
use dumbfw::{partition, read_file, write_file};
use std::io;
use std::time::Instant;

/// The SoC's clock. It needn't have the right time.
const CLOCK: &str = "/sys/bus/platform/devices/fffffeb0.rtc/rtc";

pub(super) fn usbc_to_stock() {
    if let Some(chip) = Tusb320::open() {
        chip.back_to_port_pin();
    }
}

/// Before a reboot or power-off. The watchdog is fed between the steps: together they can take
/// longer than its 30 s.
pub(super) fn finish_up() {
    feed_watchdog();
    within(2, "USB-C", usbc_to_stock);
    within(2, "disconnecting", || {
        bluetooth::stop();
        msleep(100);
    });
    btchip::cut_power();
    feed_watchdog();
    if fw().state.lock().unwrap().saving.unsaved() {
        within(5, "saving the slots", slots::save);
    }
    feed_watchdog();
    if !partition::close(std::time::Duration::from_secs(5)) {
        say("a partition is still in use after 5 s");
    }
    feed_watchdog();
    msleep(100); // for the chip to lose its power
}

/// Plays a cue and waits for it, but no more than 3 s: a playback that never drains must not stall us.
fn play_and_wait(route: Option<sound::Route>, cue: sound::Cue) {
    if let Some(r) = route.filter(|_| sound_on()) {
        within(3, "a sound", move || sound::play_now(r, cue));
    }
}

pub(super) fn power_off(why: &str, route: Option<sound::Route>) {
    announce(why);
    // Heard as soon as the hold counts, so the button can be let go.
    play_and_wait(route, sound::Cue::PowerOff);
    finish_up();
    feed_watchdog();
    let e = sys::power_off();
    say!("power off failed ({e}), rebooting instead");
    sys::reboot();
}

/// The BI 40X's own clock chip has an alarm and a 32 kHz output on a line nothing uses: both off,
/// as they take power.
pub(super) fn quiet_ds1337() {
    const CONTROL: u8 = 0x0e;
    const NO_OUTPUT: u8 = 0x04; // INTCN; the clock keeps running
    let chip = sys::i2c_open_shared("i2c@f0014000", 0x68);
    if chip.is_some_and(|chip| sys::i2c_write_byte(&chip, CONTROL, NO_OUTPUT).is_err()) {
        say("clock: cannot turn its output off");
    }
}

/// Wakes the reader after that many seconds; 0 for no alarm.
fn set_alarm(seconds: u32) -> io::Result<()> {
    let clock = fs::read_dir(CLOCK)?.next().ok_or(io::ErrorKind::NotFound)??;
    let alarm = format!("{}/wakealarm", clock.path().display());
    // The kernel refuses to replace an alarm.
    write_file(&alarm, "0")?;
    write_file(&alarm, &format!("+{seconds}"))
}

/// Seconds to sleep, with that many left until the reader switches off: at most an hour, for
/// the battery, and long enough to be asleep when the alarm goes.
fn sleep_for(off_in: Option<f64>) -> u32 {
    off_in.map_or(3600, |s| s as u32 + 1).clamp(60, 3600)
}

/// Returns after waking, with the seconds slept. No time slept is an error: the kernel also
/// says it worked when it found a clock still running and didn't sleep.
fn suspend(seconds: u32) -> Result<f64, String> {
    // Without USB's own clock off the kernel doesn't sleep, and it can't wake the reader then.
    for udc in fs::read_dir("/sys/class/udc").into_iter().flatten().flatten() {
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

/// Voltage and charge as the gauge has them, to measure what the sleep took.
fn gauge_words(gauge: Option<&Rt9428>) -> String {
    format!("{:04x?}", gauge.map(|g| [g.voltage(), g.charge()].map(|w| w.unwrap_or(0))).unwrap_or_default())
}

/// Until power, a cable or the clock wakes the reader. The keypad must be closed.
pub(super) fn deep_sleep(gauge: Option<&Rt9428>) {
    feed_watchdog();
    if !bluetooth::off_for_sleep() {
        return no_sleep();
    }
    // Again, for the 5 V: a stick may have been in when the cells went off.
    if let Err(e) = cells_power_off() {
        say!("cells_off failed: {e}");
    }
    let seconds = sleep_for(fw().state.lock().unwrap().sleep.off_in(now()));
    say!("deep sleep: gauge {}, up to {seconds} s", gauge_words(gauge));
    feed_watchdog();
    let slept = suspend(seconds);
    feed_watchdog();
    say!("deep sleep: gauge {}, slept {slept:?}", gauge_words(gauge));
    if slept.is_err() {
        return no_sleep();
    }
    fw().state.lock().unwrap().sleep.back(now());
}

/// Not over and over: each try takes Bluetooth down.
fn no_sleep() {
    let mut st = fw().state.lock().unwrap();
    st.sleep.deep_again(3600.0, now());
    st.bluetooth_back();
}

/// What `/sys/power/pm_test` can try, each going further than the one before, and none really
/// sleeping: the kernel comes back by itself after 5 s.
/// Without "processors": with only one, that is the same as "platform".
const TEST_LEVELS: [&str; 4] = ["freezer", "devices", "platform", "core"];

fn try_level(level: &str) -> Result<(), String> {
    write_file("/sys/power/pm_test", level).map_err(|e| e.to_string())?;
    let result = enter();
    write_file("/sys/power/pm_test", "none").map_err(|e| e.to_string())?;
    result.map(|_| ())
}

/// Asked by a file on the stick: each part of going to sleep by itself, and then a
/// minute for real. The log is saved before each, to show where the reader hung.
pub(super) fn test_deep_sleep(gauge: Option<&Rt9428>) {
    let save = |title: &str| {
        for _ in 0..100 {
            feed_watchdog();
            if dumbfw::mount_stick() {
                save_stick_log(&format!("{STICK}/dumbfw-log.txt"), title);
                sys::umount(STICK);
                return sys::sync();
            }
            msleep(100);
        }
        say("deep sleep test: no stick to save the log on");
    };
    if !bluetooth::off_for_sleep() {
        return notice(messages::SLEEP_TEST_FAILED);
    }
    for level in TEST_LEVELS {
        announce(&messages::sleep_test(level));
        save(&format!("before sleep test {level}"));
        feed_watchdog();
        let result = try_level(level);
        say!("deep sleep test: {level}: {result:?}");
        if result.is_err() {
            save("after the sleep test");
            return notice(messages::SLEEP_TEST_FAILED);
        }
    }
    announce(messages::SLEEPING);
    save("before sleeping");
    fw().state.lock().unwrap().cells_off();
    say!("deep sleep test: gauge {}", gauge_words(gauge));
    feed_watchdog();
    let slept = suspend(60);
    feed_watchdog();
    say!("deep sleep test: gauge {}, slept {slept:?}", gauge_words(gauge));
    {
        let mut st = fw().state.lock().unwrap();
        st.sleep.back(now());
        st.shown = None;
    }
    save("after the sleep test");
    notice(if slept.is_ok() { messages::SLEEP_TEST_OK } else { messages::SLEEP_TEST_FAILED });
}

#[cfg(test)]
mod tests {
    use super::testing::{firmware, state};
    use super::*;

    #[test]
    fn sleeps_until_the_reader_switches_off() {
        assert_eq!([None, Some(9000.0), Some(1800.5), Some(0.0)].map(sleep_for), [3600, 3600, 1801, 60]);
    }

    #[test]
    fn a_failed_deep_sleep_waits_an_hour() {
        let _firmware = firmware();
        let off = now();
        state().sleep.turn_off(off);
        assert!(state().sleep.deep_due(off + 3500.0));
        no_sleep();
        let st = state();
        assert!(!st.sleep.deep_due(off + 3500.0) && st.sleep.deep_due(now() + 3600.0));
    }
}
