// SPDX-License-Identifier: MIT
//! The battery and its charger: when it charges, when it is empty, and what the status line
//! and the rest of the firmware know of them.

use super::*;
use dumbfw::rt9428;
use sound::Cue;

/// An empty battery is read again this much later, and the reader switches off if it still is.
const EMPTY_AGAIN: f64 = 10.0;

#[derive(Default)]
pub(super) struct Battery {
    pub(super) gauge: Option<Rt9428>,
    charger: Option<ChargerChip>,
    /// The charger's interrupt.
    pub(super) irq: Option<File>,
    /// Low enables charging. Unset, the pin's reset pull-up keeps the charger off.
    off_pin: Option<sys::GpioOut>,
    charge_on: bool,
    percent: Option<u8>,
    empty: Empty,
    charge_state: Option<u8>,
    /// External power at the last read; None while the charger can't be read.
    pub(super) power: Option<bool>,
    /// The last that could be read.
    pub(super) last_power: Option<bool>,
}

/// Since when the battery is empty.
#[derive(Default)]
struct Empty(Option<f64>);

impl Empty {
    /// Whether it still is after `EMPTY_AGAIN`. Not while a cable may be charging it.
    /// Unreadable is not empty, or the next read would come at once.
    fn read(&mut self, charge: Option<u16>, attached: i32, now: f64) -> bool {
        let empty = charge.is_some_and(rt9428::is_empty) && attached == 0;
        self.0 = empty.then(|| self.0.unwrap_or(now));
        self.0.is_some_and(|t| now - t >= EMPTY_AGAIN)
    }

    fn due(&self) -> f64 {
        self.0.map_or(f64::INFINITY, |t| t + EMPTY_AGAIN)
    }
}

/// By `Charge::state`. A charger that can't be read isn't trusted to go on at 100%.
fn is_charging(state: Option<u8>) -> bool {
    matches!(state, Some(1 | 2))
}

/// Until 100% and the charger is done, then again below 95%. Charging raises the voltage, so
/// the gauge says 100% too soon: stopped then, it soon falls below 95%.
fn may_charge(percent: u8, charge_on: bool, charging: bool) -> bool {
    percent < 95 || charge_on && (percent < 100 || charging)
}

impl Battery {
    /// Nothing outside a reader.
    pub(super) fn open(is_reader: bool, bi40x: bool) -> Battery {
        if !is_reader {
            return Battery::default();
        }
        let battery = Battery {
            gauge: Rt9428::open(),
            charger: ChargerChip::open(bi40x),
            off_pin: sys::GpioOut::request("fffff200.gpio", 2, true),
            ..Battery::default()
        };
        if battery.off_pin.is_none() {
            say("cannot drive PA2: the battery won't charge");
        }
        battery
    }

    /// The charger's line also wakes the reader from deep sleep, so the kernel has it as a key
    /// of the wake-up device. Except on the BI 40X, the cable's is one too.
    pub(super) fn listen(&mut self) {
        self.irq = self.charger.as_ref().and_then(|_| dumbfw::open_input(dumbfw::WAKE_NAME));
        say(if self.irq.is_some() { "charger: read on its interrupt and each minute" } else { "charger: read each minute" });
    }

    /// Whether the interrupt was about the charger.
    pub(super) fn interrupt(&mut self) -> bool {
        match self.irq.as_mut().map(dumbfw::read_events) {
            Some(Ok(events)) => events.iter().any(|e| e.kind == EV_KEY && matches!(e.code, sys::KEY_CONNECT | sys::KEY_BATTERY | sys::KEY_PROG2)),
            // Then each minute, as without it.
            Some(Err(e)) if e.kind() != std::io::ErrorKind::WouldBlock => {
                say!("charger: interrupt lost: {e}");
                self.irq = None;
                true
            }
            _ => false,
        }
    }

    /// When `step` has something to do, besides each minute and on the interrupts.
    pub(super) fn due(&self) -> f64 {
        self.charger.as_ref().map_or(f64::INFINITY, |c| c.due()).min(self.empty.due())
    }

    /// Reads both chips, with what is known of the cable: attached, and what it offers.
    /// Returns whether the battery is empty: the reader must go off.
    pub(super) fn step(&mut self, (attached, offer): (i32, Option<u8>), minute: bool, interrupt: bool) -> bool {
        let raw = self.gauge.as_ref().and_then(Rt9428::charge);
        let percent = raw.map(rt9428::percent);
        if let Some(p) = percent.filter(|_| self.percent != percent) {
            say!("battery {p}%");
            self.percent = percent;
        }
        // Stop cleanly before the battery's own protection cuts power.
        if self.empty.read(raw, attached, now()) {
            return true;
        }
        if let Some(chip) = &mut self.charger {
            for line in chip.step(now(), (attached, offer), minute, interrupt) {
                say(&line);
            }
        }
        let charge = self.charger.as_ref().and_then(ChargerChip::charge);
        self.power = charge.map(|c| c.power);
        // Plugging in or unplugging a charger wakes the cells; an unreadable chip doesn't.
        if let Some(power) = self.power {
            if self.last_power.replace(power).is_some_and(|p| p != power) {
                say!("external power {}", if power { "on" } else { "off" });
                fw().state.lock().unwrap().activity();
            }
        }
        let state = charge.map(|c| c.state);
        if state != self.charge_state {
            const TEXT: [&str; 4] = ["not charging", "pre-charge", "fast charging", "charge done"];
            // After a fault the BQ24075 blinks its line, twice a second.
            say_seldom!("charger: {}", state.map_or("unreadable", |s| TEXT[s as usize]));
            self.charge_state = state;
        }
        if let (Some(pin), Some(p)) = (&self.off_pin, percent) {
            let want = may_charge(p, self.charge_on, is_charging(self.charge_state));
            if want != self.charge_on && pin.set(!want) {
                self.charge_on = want;
                say!("charging {} at {p}%", if want { "enabled" } else { "disabled" });
            }
        }
        let mut st = fw().state.lock().unwrap();
        st.info.battery = percent;
        st.info.power = match charge {
            Some(Charge { state: 1 | 2, .. }) => Power::Charging,
            Some(Charge { power: true, .. }) => Power::Idle,
            _ => Power::None,
        };
        if st.info.power == Power::Charging {
            st.sleep.charging(now());
        }
        false
    }

    /// Not without the interrupt: the power is then known up to a minute late.
    pub(super) fn power_at_once(&self) -> Option<bool> {
        self.power.filter(|_| self.irq.is_some())
    }

    /// Read now: the last time can be a minute ago.
    pub(super) fn has_power(&self) -> bool {
        self.charger.as_ref().and_then(ChargerChip::charge).is_some_and(|c| c.power)
    }

    /// What the charger knows of the cable, as `Tusb320::read` has it.
    pub(super) fn attached(&self) -> i32 {
        self.charger.as_ref().map_or(-1, ChargerChip::attached)
    }

    pub(super) fn voltage(&self) -> Option<u16> {
        self.gauge.as_ref().and_then(Rt9428::voltage)
    }

    pub(super) fn facts(&self) -> Vec<String> {
        status::battery_facts(self.gauge.as_ref().and_then(Rt9428::charge).map(rt9428::percent), self.voltage())
    }

    pub(super) fn charger_facts(&self) -> Vec<String> {
        let full = self.off_pin.is_some() && !self.charge_on;
        self.charger.as_ref().map_or_else(|| charging::charge_facts(None, false), |c| c.facts(full))
    }
}

/// When a charger comes or goes. A computer gives power too, but its USB cues tell of that.
#[derive(Default)]
pub(super) struct ChargerCue {
    /// As last told, or as it was at the start.
    told: Option<bool>,
    power: bool,
    since: f64,
    computer: bool,
}

impl ChargerCue {
    /// A computer's USB connects within this time; a slower one gets both cues.
    const IN: f64 = 3.0;
    /// Longer than the port lets go of a cable to change its mode (`tusb320::DeviceOnly`).
    const OUT: f64 = 1.5;

    /// `power`: external power, None while unknown. `usb`: a computer has connected.
    pub(super) fn step(&mut self, now: f64, power: Option<bool>, usb: bool) -> Option<Cue> {
        let Some(power) = power else {
            self.power = self.told.unwrap_or_default(); // nothing to wait for
            return None;
        };
        let told = *self.told.get_or_insert(power);
        if power != self.power {
            (self.power, self.since) = (power, now);
        }
        self.computer |= power && usb;
        if !power && !told {
            self.computer = false; // it went before it was told
        }
        if power == told || now - self.since < if power { Self::IN } else { Self::OUT } {
            return None;
        }
        self.told = Some(power);
        let computer = if power { self.computer } else { std::mem::take(&mut self.computer) };
        (!computer).then_some(if power { Cue::ChargerIn } else { Cue::ChargerOut })
    }

    /// Whether a change waits to be told: `step` must be called again soon.
    pub(super) fn waiting(&self) -> bool {
        self.told.is_some_and(|told| told != self.power)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn charges_until_100_and_done_and_again_below_95() {
        let mut on = false;
        let mut step = |percent, charging| {
            on = may_charge(percent, on, charging);
            on
        };
        // Not from the start: only once below 95%.
        assert_eq!([96, 95, 94].map(|p| step(p, false)), [false, false, true]);
        // 100% too soon, then the charger is done.
        assert_eq!([95, 99, 100, 100].map(|p| step(p, true)), [true; 4]);
        assert!(!step(100, false));
        assert_eq!([99, 95, 94].map(|p| step(p, false)), [false, false, true]);
    }

    #[test]
    fn charging_goes_on_below_100_when_the_charger_pauses() {
        // Unplugged, or done before the gauge says so.
        assert!(may_charge(99, true, false));
        // A charger still busy for a moment after it was switched off doesn't start it again.
        assert!(!may_charge(100, false, true) && !may_charge(95, false, true));
    }

    #[test]
    fn only_a_charger_that_says_so_goes_on_at_100() {
        for (state, goes_on) in [(None, false), (Some(0), false), (Some(1), true), (Some(2), true), (Some(3), false)] {
            assert_eq!(may_charge(100, true, is_charging(state)), goes_on, "{state:?}");
        }
    }

    #[test]
    fn empty_only_when_it_still_is_10_s_later() {
        let low = Some(0x02ff);
        let mut empty = Empty::default();
        assert_eq!(empty.due(), f64::INFINITY);
        assert!(!empty.read(low, 0, 100.0));
        assert_eq!(empty.due(), 110.0);
        // A read in between, for something else.
        assert!(!empty.read(low, 0, 105.0) && empty.read(low, 0, 110.0));
        // Charged, a cable or perhaps one, or a failed read: from the start.
        for (charge, attached) in [(Some(0x0300), 0), (low, 2), (low, 1), (low, -1), (None, 0)] {
            assert!(!empty.read(charge, attached, 111.0));
            assert_eq!(empty.due(), f64::INFINITY);
            assert!(!empty.read(low, 0, 112.0) && !empty.read(low, 0, 121.0) && empty.read(low, 0, 122.0));
        }
    }

    #[test]
    fn without_chips_nothing_is_known() {
        let _firmware = testing::firmware();
        testing::state().info.battery = Some(50);
        testing::state().info.power = Power::Charging;
        let mut battery = Battery::open(false, true);
        assert!(!battery.step((0, None), true, false));
        assert_eq!((battery.power, battery.attached(), battery.due()), (None, -1, f64::INFINITY));
        assert_eq!(testing::state().info.battery, None);
        assert_eq!(testing::state().info.power, Power::None);
    }

    #[test]
    fn a_lost_interrupt_is_dropped_and_only_the_chargers_keys_count() {
        use std::io::Write;
        const GAUGE: u16 = 148; // KEY_PROG1
        let (mut keys, reader) = std::os::unix::net::UnixStream::pair().unwrap();
        reader.set_nonblocking(true).unwrap();
        let mut battery = Battery { irq: Some(std::os::fd::OwnedFd::from(reader).into()), power: Some(true), ..Default::default() };
        assert!(!battery.interrupt());
        for (kind, code, charger) in
            [(EV_KEY, sys::KEY_CONNECT, true), (EV_KEY, sys::KEY_BATTERY, true), (EV_KEY, sys::KEY_PROG2, true), (EV_KEY, GAUGE, false), (0, sys::KEY_CONNECT, false)]
        {
            let time = [[0; 2]; 4];
            keys.write_all(&[&time.concat()[..], &kind.to_le_bytes(), &code.to_le_bytes(), &1i32.to_le_bytes()].concat()).unwrap();
            assert_eq!(battery.interrupt(), charger, "{kind} {code}");
        }
        assert_eq!(battery.power_at_once(), Some(true));
        // A file that can't be read would wake the main loop all the time.
        battery.irq = Some(File::open("/").unwrap());
        assert!(battery.interrupt() && battery.irq.is_none());
        assert!(battery.power_at_once().is_none() && !battery.interrupt());
    }

    #[test]
    fn an_unreadable_charger_is_not_an_unplugged_one() {
        let _firmware = testing::firmware();
        let chip = ChargerChip::Bq25895(File::open("/dev/null").unwrap(), Default::default());
        let mut battery = Battery { charger: Some(chip), power: Some(true), last_power: Some(true), ..Default::default() };
        testing::cells_asleep();
        battery.step((2, None), false, true);
        assert_eq!((battery.power, battery.last_power), (None, Some(true)));
        let st = testing::state();
        assert_eq!(st.info.power, Power::None);
        assert!(st.sleep.asleep(), "no news to wake the cells for");
    }

    #[test]
    fn after_deep_sleep_the_reader_stays_awake_to_notice_an_empty_battery() {
        let low = Some(0x02ff);
        let (mut sleep, mut battery) = (Sleep::new(None, None, 0.0), Battery::default());
        sleep.turn_off(0.0);
        assert!(sleep.deep_due(1000.0));
        sleep.back(1000.0);
        assert!(!battery.empty.read(low, 0, 1001.0));
        let due = battery.due();
        assert!(!sleep.deep_due(due) && battery.empty.read(low, 0, due));
    }

    /// Runs steps of 0.25 s: (until, power, usb).
    fn charger_cues(parts: &[(f64, Option<bool>, bool)]) -> Vec<(f64, Cue)> {
        let (mut c, mut now, mut cues) = (ChargerCue::default(), 0.0, Vec::new());
        for &(until, power, usb) in parts {
            while now < until {
                cues.extend(c.step(now, power, usb).map(|cue| (now, cue)));
                now += 0.25;
            }
        }
        assert!(!c.waiting());
        cues
    }

    #[test]
    fn a_charger_is_heard_but_a_computer_only_by_its_usb() {
        let (on, off) = (Some(true), Some(false));
        assert_eq!(charger_cues(&[(10.0, off, false), (20.0, on, false), (30.0, off, false)]), [(13.0, Cue::ChargerIn), (21.5, Cue::ChargerOut)]);
        assert_eq!(charger_cues(&[(10.0, off, false), (12.0, on, false), (20.0, on, true), (30.0, off, false)]), []);
        // Its USB goes first, or long before, as when it sleeps.
        assert_eq!(charger_cues(&[(10.0, off, false), (20.0, on, true), (25.0, on, false), (30.0, off, false)]), []);
        // A computer that was there too short to be told, then a charger.
        assert_eq!(
            charger_cues(&[(10.0, off, false), (11.0, on, false), (12.0, on, true), (20.0, off, false), (30.0, on, false), (40.0, off, false)]),
            [(23.0, Cue::ChargerIn), (31.5, Cue::ChargerOut)]
        );
        // A charger after a computer.
        assert_eq!(charger_cues(&[(10.0, on, true), (20.0, off, false), (30.0, on, false)]), [(23.0, Cue::ChargerIn)]);
    }

    #[test]
    fn no_charger_cue_at_the_start_or_for_a_moment() {
        let (on, off) = (Some(true), Some(false));
        assert_eq!(charger_cues(&[(10.0, None, false), (20.0, on, false)]), []);
        assert_eq!(charger_cues(&[(10.0, on, false), (11.0, off, false), (20.0, on, false), (25.0, None, false)]), []);
        assert_eq!(charger_cues(&[(10.0, off, false), (12.0, on, false), (20.0, off, false)]), []);
        // Unknown before it was told: not waited for.
        assert_eq!(charger_cues(&[(10.0, off, false), (12.0, on, false), (20.0, None, false)]), []);
    }
}
