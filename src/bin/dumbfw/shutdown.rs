// SPDX-License-Identifier: MIT
//! Deep sleep, switching off, and what comes before either.

use super::*;
use dumbfw::partition;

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
    let seconds = suspend::sleep_for(fw().state.lock().unwrap().sleep.off_in(now()));
    say!("deep sleep: gauge {}, up to {seconds} s", gauge_words(gauge));
    feed_watchdog();
    let slept = suspend::suspend(seconds);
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
    for level in suspend::TESTS {
        announce(&messages::sleep_test(level));
        save(&format!("before sleep test {level}"));
        feed_watchdog();
        let result = suspend::test(level);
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
    let slept = suspend::suspend(60);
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
