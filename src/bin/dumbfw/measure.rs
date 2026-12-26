// SPDX-License-Identifier: MIT
//! The tests that a file on the stick asks for: the power test (its plan is
//! `dumbfw::power_test`) and that of deep sleep.

use super::*;
use dumbfw::power_test::{self, PowerTest, Wanted};
use dumbfw::write_file;
use shutdown::{enter, gauge_words, suspend};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

const POWER: &str = "dumbfw-power-test";
const DEEP_SLEEP: &str = "dumbfw-sleep-test";
/// Seconds from being ready to the deep sleep test.
const DEEP_SLEEP_AFTER: f64 = 20.0;

#[derive(Default)]
pub(super) struct Tests {
    power: Option<PowerTest>,
    cpu_load: Option<Arc<AtomicBool>>,
    /// When to try deep sleep, once: infinite until the reader is ready.
    deep_sleep: Option<f64>,
}

/// What came of the file that asks for the power test.
#[derive(Debug, PartialEq)]
pub(super) enum Asked {
    Start,
    UnplugFirst,
}

/// Whether the stick asks for the power test. Starting deletes the file, so that it runs once.
pub(super) fn power_asked(stick: &str, has_power: impl FnOnce() -> bool) -> Option<Asked> {
    let file = format!("{stick}/{POWER}");
    if !Path::new(&file).exists() {
        return None;
    }
    // On a charger there is no drain to measure.
    if has_power() {
        return Some(Asked::UnplugFirst);
    }
    fs::remove_file(&file).map_err(|e| say!("{POWER}: {e}")).ok().map(|()| Asked::Start)
}

impl Tests {
    /// Whether the stick asks for deep sleep. The file goes first: a reader that hangs must not
    /// do it again at the next start.
    pub(super) fn ask_deep_sleep(&mut self, stick: &str) {
        let file = format!("{stick}/{DEEP_SLEEP}");
        let asked = Path::new(&file).exists() && fs::remove_file(&file).map_err(|e| say!("{DEEP_SLEEP}: {e}")).is_ok();
        self.deep_sleep = asked.then_some(f64::INFINITY);
    }

    /// With `half`, the power test starts at once, with halves of that many seconds.
    pub(super) fn ready(&mut self, now: f64, half: Option<f64>) {
        self.power = half.map(|half| PowerTest::new(now, half));
        self.deep_sleep = self.deep_sleep.map(|_| now + DEEP_SLEEP_AFTER);
    }

    /// When the main loop must wake for a test.
    pub(super) fn due(&self, now: f64) -> f64 {
        // Only while ahead: a cable can hold it off, and then any pass looks again.
        let deep_sleep = self.deep_sleep.filter(|t| *t > now).unwrap_or(f64::INFINITY);
        self.power.as_ref().map_or(f64::INFINITY, PowerTest::due).min(deep_sleep)
    }

    /// Returns what to show.
    pub(super) fn start_power(&mut self, asked: Asked) -> Text {
        if asked == Asked::UnplugFirst {
            return messages::JOB_UNPLUG_CHARGER;
        }
        self.stop_cpu_load(); // of a test that still ran
        let test = PowerTest::new(now(), power_test::HALF);
        set_state(Some(&test.wanted()));
        self.power = Some(test);
        messages::JOB_POWER_TEST_STARTED
    }

    /// Notes the voltage when that is due. Returns whether this step of the power test is over.
    pub(super) fn sample(&mut self, voltage: impl FnOnce() -> Option<u16>) -> bool {
        let Some(t) = &mut self.power else { return false };
        let over = t.over(now());
        if t.sample_due(now()) {
            t.sample(now(), voltage());
        }
        over
    }

    /// Whether the power test switches a load on and off.
    pub(super) fn switching(&self) -> bool {
        self.power.as_ref().is_some_and(|t| t.load().is_some())
    }

    /// For the gauge's line in the log.
    pub(super) fn label(&self) -> &'static str {
        self.power.as_ref().map_or("off", |t| t.label())
    }

    fn stop_cpu_load(&mut self) {
        if let Some(stop) = self.cpu_load.take() {
            stop.store(true, Ordering::Relaxed);
        }
    }

    /// Logs the step of the power test that is over, and starts the next one.
    pub(super) fn next(&mut self, power: Option<bool>, route: Route) {
        self.stop_cpu_load();
        let Some(t) = &mut self.power else { return };
        if let Some((name, on)) = t.load() {
            say!("volts load={name} on={on} power={power:?} 02={}", t.volts());
        }
        // A stick left in gets the log after each load, in case the battery runs out before the end.
        let load_done = t.load_done();
        let more = t.next(now());
        if !more {
            say("power test: done");
        }
        let saved = load_done && save_log();
        if more {
            let wanted = t.wanted();
            say!("power test: {} {}", t.label(), if t.load().is_some_and(|l| l.1) { "on" } else { "off" });
            set_state(Some(&wanted));
            self.cpu_load = wanted.cpu.then(power_test::keep_cpu_busy);
        } else {
            self.power = None;
            // All saved: off, so nobody comes back to an empty battery.
            if saved {
                shutdown::power_off(messages::STAY_POWER_TEST_DONE, route);
            }
            set_state(None);
            notice(messages::JOB_POWER_TEST_DONE);
        }
    }

    /// No sleep timeout while the power test wants the cells on.
    pub(super) fn keep_awake(&self) {
        if self.power.as_ref().is_some_and(|t| t.wanted().cells) {
            fw().state.lock().unwrap().activity();
        }
    }

    /// Not with a host's cable.
    pub(super) fn deep_sleep_due(&self, attached: i32, now: f64) -> bool {
        attached != 2 && self.deep_sleep.is_some_and(|t| now >= t)
    }

    pub(super) fn deep_sleep(&mut self, gauge: Option<&Rt9428>) {
        self.deep_sleep = None;
        test_deep_sleep(gauge);
    }
}

/// Puts the reader in the state for a step of the power test, without saving any setting.
/// None ends the test.
fn set_state(wanted: Option<&Wanted>) {
    let mut st = fw().state.lock().unwrap();
    let (cells, bt) = match wanted {
        Some(w) => (w.cells, w.bluetooth),
        None => (true, st.settings.bluetooth),
    };
    if cells {
        st.wake();
    } else if st.sleep.turn_off(now()) {
        st.cells_off();
    }
    if st.bluetooth.on.is_some_and(|on| on != bt) {
        bluetooth::with_chip(&mut st, messages::SET_BLUETOOTH_BUSY, bluetooth::By::Firmware, move || {
            bluetooth::switch(bt);
        });
    }
}

/// With the state of the hardware in a file of its own; returns whether it was saved.
fn save_log() -> bool {
    let save = || {
        let _ = fs::write(format!("{STICK}/dumbfw-hardware.txt"), power_test::hardware_state());
        stick::save_log("power test")
    };
    stick::mounted(save) == Some(true)
}

/// What `/sys/power/pm_test` can try, each going further than the one before, and none really
/// sleeping: the kernel comes back by itself after 5 s.
/// Without "processors": with only one, that is the same as "platform".
const TEST_LEVELS: [(&str, Text); 4] = [
    ("freezer", messages::STAY_TEST_FREEZER),
    ("devices", messages::STAY_TEST_DEVICES),
    ("platform", messages::STAY_TEST_PLATFORM),
    ("core", messages::STAY_TEST_CORE),
];

fn try_level(level: &str) -> Result<(), String> {
    write_file("/sys/power/pm_test", level).map_err(|e| e.to_string())?;
    let result = enter();
    write_file("/sys/power/pm_test", "none").map_err(|e| e.to_string())?;
    result.map(|_| ())
}

/// Each part of going to sleep by itself, and then a minute for real. The log is
/// saved before each, to show where the reader hung.
fn test_deep_sleep(gauge: Option<&Rt9428>) {
    let save = |title: &str| {
        for _ in 0..100 {
            feed_watchdog();
            if stick::mounted(|| stick::save_log(title)).is_some() {
                return;
            }
            msleep(100);
        }
        say("deep sleep test: no stick to save the log on");
    };
    if !bluetooth::off_for_sleep() {
        return notice(messages::JOB_SLEEP_TEST_FAILED);
    }
    for (level, text) in TEST_LEVELS {
        notice(text);
        save(&format!("before sleep test {level}"));
        feed_watchdog();
        let result = try_level(level);
        say!("deep sleep test: {level}: {result:?}");
        if result.is_err() {
            save("after the sleep test");
            return notice(messages::JOB_SLEEP_TEST_FAILED);
        }
    }
    notice(messages::STAY_SLEEPING);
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
    notice(if slept.is_ok() { messages::JOB_SLEEP_TEST_OK } else { messages::JOB_SLEEP_TEST_FAILED });
}

#[cfg(test)]
mod tests {
    use super::testing::{firmware, state};
    use super::*;

    /// An empty folder as the stick.
    fn stick(name: &str) -> String {
        let dir = std::env::temp_dir().join(format!("dumbfw-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir.to_str().unwrap().into()
    }

    #[test]
    fn a_file_asks_for_the_power_test_once() {
        let stick = stick("power");
        assert_eq!(power_asked(&stick, || panic!("nothing asked")), None);
        fs::write(format!("{stick}/{POWER}"), "").unwrap();
        assert_eq!(power_asked(&stick, || true), Some(Asked::UnplugFirst));
        assert_eq!(power_asked(&stick, || false), Some(Asked::Start));
        assert_eq!(power_asked(&stick, || false), None);
        // One that cannot be deleted would start it each time.
        fs::create_dir(format!("{stick}/{POWER}")).unwrap();
        assert_eq!(power_asked(&stick, || false), None);
        fs::remove_dir_all(&stick).unwrap();
    }

    #[test]
    fn a_file_asks_for_deep_sleep_once_the_reader_is_ready() {
        let stick = stick("deep-sleep");
        let mut tests = Tests::default();
        tests.ask_deep_sleep(&stick);
        tests.ready(10.0, None);
        assert!(!tests.deep_sleep_due(0, 1000.0) && tests.due(10.0) == f64::INFINITY);
        let file = format!("{stick}/{DEEP_SLEEP}");
        fs::write(&file, "").unwrap();
        tests.ask_deep_sleep(&stick);
        assert!(!Path::new(&file).exists() && !tests.deep_sleep_due(0, 1000.0));
        tests.ready(10.0, None);
        assert_eq!(tests.due(10.0), 30.0);
        assert!(!tests.deep_sleep_due(0, 29.0) && tests.deep_sleep_due(0, 30.0));
        // Held off by a host's cable, without waking for it all the time.
        assert!(!tests.deep_sleep_due(2, 30.0) && tests.due(30.0) == f64::INFINITY);
        fs::remove_dir_all(&stick).unwrap();
    }

    #[test]
    fn the_power_test_starts_with_the_cells_on_and_keeps_them_on() {
        let _firmware = firmware();
        let mut tests = Tests::default();
        assert_eq!((tests.label(), tests.sample(|| panic!("no test"))), ("off", false));
        assert_eq!(tests.start_power(Asked::UnplugFirst), messages::JOB_UNPLUG_CHARGER);
        assert_eq!(tests.label(), "off");
        state().sleep.turn_off(now());
        assert_eq!(tests.start_power(Asked::Start), messages::JOB_POWER_TEST_STARTED);
        assert_eq!((tests.label(), tests.switching(), state().sleep.asleep()), ("warmup", false, false));
        // The sleep timeout has passed.
        state().sleep = Sleep::new(Some(60.0), None, now() - 100.0);
        Tests::default().keep_awake();
        assert!(state().sleep.due(now()));
        state().sleep = Sleep::new(Some(60.0), None, now() - 100.0);
        tests.keep_awake();
        assert!(!state().sleep.due(now()));
    }

    #[test]
    fn the_cells_follow_the_power_test_and_come_back_after_it() {
        let _firmware = firmware();
        for (wanted, asleep) in [(Some(false), true), (Some(true), false), (Some(false), true), (None, false)] {
            set_state(wanted.map(|cells| Wanted { cpu: false, cells, bluetooth: false }).as_ref());
            assert_eq!(state().sleep.asleep(), asleep);
        }
    }

    #[test]
    fn at_once_for_the_vm() {
        let mut tests = Tests::default();
        tests.ready(10.0, Some(1.0));
        assert_eq!((tests.label(), tests.due(10.0)), ("warmup", 25.0));
    }

    #[test]
    fn starting_again_stops_the_load_of_the_test_before() {
        let _firmware = firmware();
        let stop = Arc::new(AtomicBool::new(false));
        let mut tests = Tests { cpu_load: Some(stop.clone()), ..Tests::default() };
        tests.start_power(Asked::Start);
        assert!(stop.load(Ordering::Relaxed) && tests.cpu_load.is_none());
    }

    #[test]
    fn samples_after_the_warm_up() {
        let mut tests = Tests::default();
        tests.ready(now() - 1000.0, Some(power_test::HALF));
        assert!(tests.sample(|| panic!("in the warm-up")), "over after 900 s");
        tests.power.as_mut().unwrap().next(now());
        assert!(!tests.sample(|| Some(0xc250)));
        assert_eq!(tests.power.unwrap().volts(), "c250");
    }
}
