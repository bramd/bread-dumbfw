// SPDX-License-Identifier: MIT
//! The power test, that a file on the stick asks for. Its plan is `dumbfw::power_test`.

use super::*;
use dumbfw::power_test::{self, PowerTest, Wanted};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

const POWER: &str = "dumbfw-power-test";

#[derive(Default)]
pub(super) struct Test {
    power: Option<PowerTest>,
    cpu_load: Option<Arc<AtomicBool>>,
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

impl Test {
    /// With `half`, it starts at once, with halves of that many seconds.
    pub(super) fn new(now: f64, half: Option<f64>) -> Test {
        Test { power: half.map(|half| PowerTest::new(now, half)), cpu_load: None }
    }

    pub(super) fn due(&self) -> f64 {
        self.power.as_ref().map_or(f64::INFINITY, PowerTest::due)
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
        st.with_chip(messages::SET_BLUETOOTH_BUSY, bluetooth::By::Firmware, move || {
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
    fn the_power_test_starts_with_the_cells_on_and_keeps_them_on() {
        let _firmware = firmware();
        let mut test = Test::default();
        assert_eq!((test.label(), test.due(), test.sample(|| panic!("no test"))), ("off", f64::INFINITY, false));
        assert_eq!(test.start_power(Asked::UnplugFirst), messages::JOB_UNPLUG_CHARGER);
        assert_eq!(test.label(), "off");
        state().sleep.turn_off(now());
        assert_eq!(test.start_power(Asked::Start), messages::JOB_POWER_TEST_STARTED);
        assert_eq!((test.label(), test.switching(), state().sleep.asleep()), ("warmup", false, false));
        // The sleep timeout has passed.
        state().sleep = Sleep::new(Some(60.0), None, now() - 100.0);
        Test::default().keep_awake();
        assert!(state().sleep.due(now()));
        state().sleep = Sleep::new(Some(60.0), None, now() - 100.0);
        test.keep_awake();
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
    fn starting_again_stops_the_load_of_the_test_before() {
        let _firmware = firmware();
        let stop = Arc::new(AtomicBool::new(false));
        let mut test = Test { cpu_load: Some(stop.clone()), ..Test::default() };
        test.start_power(Asked::Start);
        assert!(stop.load(Ordering::Relaxed) && test.cpu_load.is_none());
    }

    #[test]
    fn samples_after_the_warm_up() {
        let mut test = Test::new(now() - 1000.0, Some(power_test::HALF));
        assert!(test.sample(|| panic!("in the warm-up")), "over after 900 s");
        test.power.as_mut().unwrap().next(now());
        assert!(!test.sample(|| Some(0xc250)));
        assert_eq!(test.power.unwrap().volts(), "c250");
    }
}
