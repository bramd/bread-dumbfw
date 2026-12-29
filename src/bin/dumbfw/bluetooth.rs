// SPDX-License-Identifier: MIT
//! The Bluetooth side: switching the chip, which takes a while and so has its own thread, and
//! what the service (`bthid`) asks and tells.

use super::*;
use dumbfw::bluez;
use dumbfw::btchip::Chip;
use dumbfw::bthid::{Service, Wanted};
use dumbfw::bluez::LinkKey;

/// Seconds between the sounds while pairing.
pub(super) const PAIRING_ECHO: f64 = 10.0;

static CHIP: Mutex<Option<Chip>> = Mutex::new(None);
static SERVICE: Mutex<Option<Service>> = Mutex::new(None);

/// What the main loop and the service share.
#[derive(Default)]
pub(super) struct State {
    /// Whether the chip is on; None until `set_up`.
    pub(super) on: Option<bool>,
    /// What a thread is doing with the chip.
    pub(super) busy: Option<ChipWork>,
    /// It goes on again when the cells wake from deep sleep.
    after_sleep: bool,
    /// Counts what has the slot's device called again: a key, or choosing the slot again.
    pub(super) presses: u32,
    /// While pairing, when its sound comes again.
    pub(super) pairing_echo: f64,
    /// To send, with the device's address.
    pub(super) key_reports: Vec<(String, Vec<u8>)>,
    /// The last of those: braille, keyboard, volume keys.
    last_key_reports: Vec<(String, Vec<u8>)>,
    /// The device that knows of a key held down.
    holding: Option<String>,
}

/// Closes the connections properly, so that a PC knows at once.
pub(super) fn stop() {
    if let Some(s) = SERVICE.lock().unwrap().take() {
        s.stop();
    }
}

/// Starts or stops the chip itself; returns whether that worked.
pub(super) fn switch(on: bool) -> bool {
    stop();
    let mut chip = CHIP.lock().unwrap();
    let result = match chip.as_mut() {
        Some(chip) if on => chip.start().and_then(|()| start_service(chip)),
        Some(chip) => chip.stop(),
        None => Err("no chip".into()),
    };
    let ok = result.map_err(|e| say!("bluetooth: {}: {e}", if on { "start" } else { "stop" })).is_ok();
    if ok || !on {
        // A stop that fails has ended the service too.
        let mut st = fw().state.lock().unwrap();
        st.bluetooth.on = Some(on);
        if !on {
            st.radio_off();
        }
    }
    ok
}

/// Without it nothing can connect, so the chip goes off again when it fails.
fn start_service(chip: &mut Chip) -> Result<(), String> {
    let number = chip.number().ok_or("no chip number")?;
    match Service::start(number, fw().product, fw().keyboard.is_some(), &Bluetooth) {
        Ok(service) => {
            *SERVICE.lock().unwrap() = Some(service);
            Ok(())
        }
        Err(e) => {
            let _ = chip.stop();
            Err(format!("no hid: {e}"))
        }
    }
}

/// Who switches the chip; see `tells_user`.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum By {
    User,
    /// In the settings, which show what the chip does and stay open.
    Menu,
    /// For itself: deep sleep, coming back from it, a failure, a test.
    Firmware,
}

#[derive(Clone, Copy)]
pub(super) struct ChipWork {
    /// The answer to who presses meanwhile.
    text: Text,
    by: By,
}

/// Whether a connection that comes or goes is told, with a sound and the view. Not in the
/// settings, nor when the firmware switches the chip: going into deep sleep that woke the cells,
/// and power then turned them off instead of on.
fn tells_user(work: Option<ChipWork>) -> bool {
    work.is_none_or(|w| w.by == By::User)
}

/// Takes the chip, off since the kernel's start, and brings it to what the settings say. Only a
/// failure gives a message: who always has Bluetooth on sees it on the status line.
pub(super) fn set_up(bi40x: bool) {
    let mut st = fw().state.lock().unwrap();
    st.bluetooth.on = Some(false);
    let on = st.settings.bluetooth;
    st.with_chip(if on { messages::SET_BLUETOOTH_STARTING } else { messages::SET_BLUETOOTH_BUSY }, By::Firmware, move || {
        match Chip::open(bi40x) {
            Ok(chip) => *CHIP.lock().unwrap() = Some(chip),
            Err(e) => say!("bluetooth: {e}"),
        }
        if on && !switch(true) {
            notice(messages::SET_BLUETOOTH_FAILED);
        }
    });
}

/// Waits for a device to pair with the slot. Bluetooth must be on.
pub(super) fn pair(slot: usize) {
    let mut st = fw().state.lock().unwrap();
    if let Some(text) = st.no_bluetooth() {
        return st.notice(text);
    }
    if st.bluetooth.on != Some(true) {
        return st.notice(messages::SET_BLUETOOTH_OFF);
    }
    let name = Target::Slot(slot).name();
    say!("pairing {name}");
    st.hosts.start_pairing(slot, now());
    st.show(false);
    st.notice_of(messages::CONN_PAIRING, name, "");
    st.cues.push(sound::Cue::PairingStarted);
    st.bluetooth.pairing_echo = now() + PAIRING_ECHO;
}

/// The chip without power, as stock has it in deep sleep; returns whether it was done in time.
pub(super) fn off_for_sleep() -> bool {
    {
        let mut st = fw().state.lock().unwrap();
        st.bluetooth.after_sleep |= st.bluetooth.on == Some(true);
        st.bluetooth.busy = Some(ChipWork { text: messages::SET_BLUETOOTH_BUSY, by: By::Firmware });
    }
    within(8, "bluetooth off", || {
        stop();
        if let Some(Err(e)) = CHIP.lock().unwrap().as_mut().map(Chip::stop) {
            say!("bluetooth: off: {e}");
        }
        let mut st = fw().state.lock().unwrap();
        (st.bluetooth.on, st.bluetooth.busy) = (st.bluetooth.on.map(|_| false), None);
        st.radio_off();
    })
}

/// Over USB the protocol the screen reader uses, as a message. Of a Bluetooth slot the device,
/// and while it is connected also its protocol and signal.
pub(super) fn show_connection() {
    let mut st = fw().state.lock().unwrap();
    let active = st.hosts.active();
    let connected = st.hosts.connected(active);
    let protocol = st.hosts.protocol(active).map(Protocol::name);
    let Some(device) = st.hosts.device_name().map(String::from) else {
        return st.notice(if connected { protocol.unwrap_or(messages::CONN_UNKNOWN) } else { messages::CONN_NO_HOST });
    };
    let address = st.hosts.active_address().filter(|_| connected).map(String::from);
    drop(st);
    let mut facts = vec![device];
    facts.extend(protocol.map(|p| p.text.into()));
    // Not when the chip is being switched on or off.
    let chip = CHIP.try_lock().ok().and_then(|chip| chip.as_ref()?.number());
    if let (Some(address), Some(chip)) = (address, chip) {
        match bluez::signal(chip, &address) {
            Ok(signal) => {
                say!("{}: rssi {}, quality {}, hops on {} of 79 channels", active.name(), signal.strength, signal.quality, signal.channels);
                facts.extend(signal.facts());
            }
            Err(e) => say!("{}: no signal strength: {e}", active.name()),
        }
    }
    fw().state.lock().unwrap().details(&facts);
}

impl Shared {
    /// Runs `work` with the chip. The caller checks that it is not busy; the power test does not.
    pub(super) fn with_chip(&mut self, busy: Text, by: By, work: impl FnOnce() + Send + 'static) {
        self.bluetooth.busy = Some(ChipWork { text: busy, by });
        std::thread::spawn(move || {
            work();
            fw().state.lock().unwrap().bluetooth.busy = None;
            // For the status line, and a deep sleep that waited for it.
            wake_main();
        });
    }

    /// As the user asks, and that is saved. USB is in use when it goes off.
    pub(super) fn set_bluetooth(&mut self, on: bool, by: By) {
        let (busy, done, cue) = if on {
            (messages::SET_BLUETOOTH_STARTING, messages::SET_BLUETOOTH_ON, sound::Cue::BluetoothOn)
        } else {
            (messages::SET_BLUETOOTH_STOPPING, messages::SET_BLUETOOTH_OFF, sound::Cue::BluetoothOff)
        };
        if let Some(text) = self.no_bluetooth() {
            return self.tell(by, text);
        }
        // Off after `bluetooth failed`, with the setting still on: that is saved now.
        let is = self.bluetooth.on == Some(on);
        if is && (on || !self.settings.bluetooth) {
            return self.tell(by, done);
        }
        self.tell(by, busy);
        self.with_chip(busy, by, move || {
            let worked = is || switch(on);
            if on && !worked {
                return notice(messages::SET_BLUETOOTH_FAILED);
            }
            let mut st = fw().state.lock().unwrap();
            st.settings.bluetooth = on;
            if !on {
                st.leave_slot(by == By::Menu);
            }
            if worked {
                st.tell(by, done);
                st.cues.push(cue); // not at the start or around deep sleep
            } else {
                st.notice(messages::SET_BLUETOOTH_FAILED);
            }
            save(settings::BLUETOOTH);
        });
    }

    /// Bluetooth on again if deep sleep turned it off.
    pub(super) fn bluetooth_back(&mut self) {
        if self.bluetooth.busy.is_none() && std::mem::take(&mut self.bluetooth.after_sleep) {
            self.with_chip(messages::SET_BLUETOOTH_STARTING, By::Firmware, || {
                if !switch(true) {
                    notice(messages::SET_BLUETOOTH_FAILED);
                }
            });
        }
    }

    /// Lets the Bluetooth thread call the active slot's device, if it isn't connected.
    pub(super) fn call_host(&mut self) {
        self.bluetooth.presses = self.bluetooth.presses.wrapping_add(1);
    }

    /// For the device that has the keys now, or the one that still thinks a key is down.
    pub(super) fn send_bluetooth_keys(&mut self) {
        let to = if self.pressed == [0; 256] {
            self.bluetooth.holding.take()
        } else {
            self.bluetooth.holding = self.hosts.active_address().map(String::from);
            self.bluetooth.holding.clone()
        };
        if let Some(address) = to {
            let mut reports = vec![(address.clone(), hid::keys_in(self.protocol_of(&address), &self.pressed, cells()))];
            if fw().keyboard.is_some() {
                reports.push((address.clone(), hid::keyboard_report(&self.pressed)));
                reports.push((address, hid::media_report(&self.pressed)));
            }
            // A key that isn't in a report changes nothing for the host: the same report
            // again isn't sent, as a host might take it for a new press.
            for (i, report) in reports.iter().enumerate() {
                if self.bluetooth.last_key_reports.get(i) != Some(report) {
                    self.bluetooth.key_reports.push(report.clone());
                    bthid::wake();
                }
            }
            self.bluetooth.last_key_reports = reports;
        }
    }

    /// The protocol a device's keys go out in: the last it used in this connection,
    /// HumanWare's before that.
    fn protocol_of(&self, address: &str) -> Protocol {
        self.hosts.slot_of(address).and_then(|slot| self.hosts.protocol(slot)).unwrap_or(Protocol::HumanWare)
    }

    /// The settings show it themselves.
    fn tell(&mut self, by: By, text: Text) {
        if by == By::User {
            self.notice(text);
        }
    }

    pub(super) fn toggle_bluetooth(&mut self) {
        self.set_bluetooth(self.bluetooth.on != Some(true), By::Menu);
    }

    pub(super) fn bluetooth_text(&self) -> Text {
        let on = self.bluetooth.on == Some(true);
        self.no_bluetooth().unwrap_or(if on { messages::SET_BLUETOOTH_ON } else { messages::SET_BLUETOOTH_OFF })
    }

    fn no_bluetooth(&self) -> Option<Text> {
        match (self.bluetooth.on, self.bluetooth.busy) {
            (None, _) => Some(messages::SET_NO_BLUETOOTH_YET),
            (_, Some(busy)) => Some(busy.text),
            _ => None,
        }
    }

    /// Returns whether that ended anything.
    pub(super) fn stop_pairing(&mut self) -> bool {
        let stopped = self.hosts.stop_pairing();
        if stopped {
            self.notice(messages::CONN_PAIRING_STOPPED);
            self.cues.push(sound::Cue::PairingEnded);
        }
        stopped
    }

    /// Bluetooth is off, and so is a pairing that was waiting.
    fn radio_off(&mut self) {
        if self.hosts.pairing() {
            self.cues.push(sound::Cue::PairingEnded);
        }
        self.hosts.radio_off();
    }
}

/// What `bthid` asks and tells. It connects to the device in the active slot.
pub(super) struct Bluetooth;

impl bthid::Reader for Bluetooth {
    fn chip(&self, address: &str) {
        fw().state.lock().unwrap().hosts.chip = address.into();
    }

    fn wanted(&self) -> Wanted {
        let st = fw().state.lock().unwrap();
        Wanted {
            pairing: st.hosts.pairing(),
            keys: st.hosts.keys(),
            connect: st.hosts.wanted_address(now()).map(String::from),
            presses: st.bluetooth.presses,
        }
    }

    fn reports(&self) -> Vec<(String, Vec<u8>)> {
        std::mem::take(&mut fw().state.lock().unwrap().bluetooth.key_reports)
    }

    fn report(&self, address: &str, kind: u8, id: u8) -> Option<Vec<u8>> {
        let keys = {
            let st = fw().state.lock().unwrap();
            // Only the device in use knows of keys.
            if st.hosts.active_address() == Some(address) { st.pressed } else { [0; 256] }
        };
        let report = hid::requested(kind, id, &keys, cells(), fw().keyboard.is_some());
        if report.is_none() {
            say_seldom!("bluetooth: report {id} of kind {kind} not supported");
        }
        report
    }

    fn output(&self, address: &str, feature: bool, report: &[u8]) {
        let slot = fw().state.lock().unwrap().hosts.slot_of(address);
        if let Some(slot) = slot {
            handle_output(slot, feature, report);
        }
    }

    fn welcome(&self, address: &str) -> bool {
        fw().state.lock().unwrap().hosts.may_connect(address, now())
    }

    fn keep(&self, address: &str) -> u8 {
        fw().state.lock().unwrap().hosts.keep(address, now())
    }

    fn connected(&self, address: &str, connected: bool) {
        let mut st = fw().state.lock().unwrap();
        st.hosts.set_device_connected(address, connected, now());
        if st.bluetooth.holding.as_deref() == Some(address) {
            st.bluetooth.holding = None;
        }
        // A new link starts with nothing down: the next report goes, whatever the last was.
        st.bluetooth.last_key_reports.retain(|(a, _)| a != address);
        let taken_over = st.hosts.taken_over_by(address, now()).filter(|_| connected);
        if let Some(slot) = taken_over {
            st.hosts.select(slot);
            st.save_hosts();
        }
        if st.hosts.slot_of(address) != Some(st.hosts.active()) || !tells_user(st.bluetooth.busy) {
            return;
        }
        st.cues.push(if connected { sound::Cue::BluetoothConnected } else { sound::Cue::BluetoothDisconnected });
        wake_main();
        st.activity();
        if st.menu.is_none() {
            st.show(false);
            if taken_over.is_some() {
                st.connection_notice();
            }
        }
        st.refresh();
    }

    fn paired(&self, address: &str, name: &str, class: u32, key: LinkKey) -> bool {
        let mut st = fw().state.lock().unwrap();
        let wanted = st.hosts.paired(address, name, class, key);
        if wanted {
            st.save_hosts();
            let device = st.hosts.device_name().unwrap_or_default().to_string();
            st.notice_of(messages::CONN_PAIRED, "", &device);
        }
        wanted
    }

    fn named(&self, address: &str, name: &str) {
        let mut st = fw().state.lock().unwrap();
        if st.hosts.set_name(address, name) {
            st.save_hosts();
        }
    }

    fn unplugged(&self, address: &str) {
        let mut st = fw().state.lock().unwrap();
        st.hosts.remove_device(address);
        st.save_hosts();
        st.refresh();
    }

    fn refused(&self, address: &str, forgotten: bool) {
        let mut st = fw().state.lock().unwrap();
        let Some(slot) = st.hosts.slot_of(address) else { return };
        if forgotten {
            st.hosts.remove_device(address);
            st.save_hosts();
        }
        st.notice_of(if forgotten { messages::CONN_UNPAIRED } else { messages::CONN_KEY_CHECK_FAILED }, slot.name(), "");
    }

    fn failed(&self) {
        // This is the service's own thread, and switching off waits for that to end.
        std::thread::spawn(|| loop {
            let mut st = fw().state.lock().unwrap();
            if st.bluetooth.busy.is_none() {
                // Who stops the service holds this, and may need the state for it.
                match SERVICE.try_lock().map(|s| s.as_ref().is_some_and(Service::gave_up)) {
                    Ok(true) => {
                        return st.with_chip(messages::SET_BLUETOOTH_STOPPING, By::Firmware, || {
                            switch(false);
                            notice(messages::SET_BLUETOOTH_FAILED);
                        })
                    }
                    Ok(false) => return, // stopped or started again meanwhile
                    Err(_) => {}
                }
            }
            drop(st);
            msleep(100);
        });
    }

    fn label(&self, address: &str) -> String {
        let slot = fw().state.lock().unwrap().hosts.slot_of(address);
        slot.map_or("an unknown device".into(), |s| s.name().into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bthid::Reader;
    use sound::Cue;
    use testing::{firmware, now_shown, state, wait_until_not_saved};

    /// Bluetooth is on, with the devices "one" and "two" in bt1 and bt2; bt1 is in use.
    fn with_two_devices() {
        let mut st = state();
        st.bluetooth.on = Some(true);
        testing::pair_two(&mut st);
    }

    fn cues() -> Vec<Cue> {
        std::mem::take(&mut state().cues)
    }

    #[test]
    fn connections_are_told_unless_the_firmware_switches_the_chip() {
        let _firmware = firmware();
        with_two_devices();
        for by in [None, Some(By::User), Some(By::Menu), Some(By::Firmware)] {
            state().bluetooth.busy = by.map(|by| ChipWork { text: messages::SET_BLUETOOTH_BUSY, by });
            state().on_status = true;
            Bluetooth.connected("one", true);
            let quiet = matches!(by, Some(By::Menu | By::Firmware));
            assert_eq!(state().on_status, quiet);
            Bluetooth.connected("one", false);
            assert_eq!(cues(), if quiet { vec![] } else { vec![Cue::BluetoothConnected, Cue::BluetoothDisconnected] });
        }
        state().bluetooth.busy = None;
        state().notice(messages::SAVE_LOG_SAVED);
        Bluetooth.connected("one", true);
        assert_eq!(now_shown(), "log saved");
    }

    #[test]
    fn a_device_that_connects_takes_over_only_from_an_idle_slot() {
        let _firmware = firmware();
        with_two_devices();
        Bluetooth.connected("two", false);
        assert_eq!(state().hosts.active(), Target::Slot(0), "one that leaves doesn't");
        Bluetooth.connected("two", true);
        assert_eq!(state().hosts.active(), Target::Slot(1));
        assert_eq!((now_shown(), cues()), ("bt2: two".into(), vec![Cue::BluetoothConnected]));
        assert!(state().saving.unsaved());
        // Told nothing of a device that stays in the background.
        Bluetooth.connected("one", true);
        assert_eq!(state().hosts.active(), Target::Slot(1));
        assert_eq!(cues(), []);
    }

    #[test]
    fn a_held_key_stays_with_its_own_device() {
        const DOT1: u8 = 2;
        let _firmware = firmware();
        with_two_devices();
        Bluetooth.connected("one", true);
        state().count_key(DOT1, true);
        assert_eq!(Bluetooth.reports().len(), 3);
        // Another comes, uses the other protocol, and goes.
        Bluetooth.connected("two", true);
        Bluetooth.output("two", false, &[hid::REP_STANDARD, 9]);
        Bluetooth.connected("two", false);
        assert_eq!(Bluetooth.reports(), []);
        let released = [("one".to_string(), hid::keys_report(&[0; 256]))];
        state().count_key(DOT1, false);
        assert_eq!(Bluetooth.reports(), released);
        // "two" takes over, as "one" has long sent nothing: the key is let go there, and only there.
        state().count_key(DOT1, true);
        assert_eq!(Bluetooth.reports().len(), 1);
        state().hosts.set_device_connected("one", true, now() - 1000.0);
        Bluetooth.connected("two", true);
        assert_eq!(state().hosts.active(), Target::Slot(1));
        assert_eq!(Bluetooth.reports(), released);
        state().count_key(DOT1, false);
        assert_eq!(Bluetooth.reports(), []);
    }

    #[test]
    fn what_the_connection_key_tells() {
        let _firmware = firmware();
        with_two_devices();
        let shown = |target| {
            state().hosts.select(target);
            show_connection();
            now_shown()
        };
        assert_eq!(shown(Target::Usb), "no host");
        state().hosts.set_connected(Target::Usb, true);
        assert_eq!(shown(Target::Usb), "unknown");
        handle_output(Target::Usb, false, &[hid::REP_STANDARD, 9]);
        assert_eq!(shown(Target::Usb), "standard");
        assert_eq!(shown(Target::Slot(2)), messages::EMPTY);
        for _ in 0..2 {
            assert_eq!(shown(Target::Slot(0)), "one");
            Bluetooth.connected("one", true);
            assert_eq!(shown(Target::Slot(0)), "one");
            Bluetooth.output("one", false, &[hid::REP_CELLS, 0, 0, 1, 9]);
            assert_eq!(shown(Target::Slot(0)), "one, humanware");
            Bluetooth.connected("one", false);
        }
    }

    #[test]
    fn a_device_that_takes_over_meanwhile_keeps_its_slot() {
        use dumbfw::keys::{Keys, COMMAND_KEYS, HOME_CODE};
        const HOME: usize = 1;
        const COMMAND6: usize = 2;
        let _firmware = firmware();
        for meanwhile in [false, true] {
            with_two_devices();
            let mut keys = Keys::default();
            (keys.map[HOME], keys.map[COMMAND6]) = (HOME_CODE, *COMMAND_KEYS.end());
            keys.handle_scan(&mut crate::Real, HOME, true, 1.0);
            keys.handle_scan(&mut crate::Real, COMMAND6, true, 1.1);
            if meanwhile {
                Bluetooth.connected("two", true);
            }
            keys.held(&mut crate::Real, 3.2);
            let st = state();
            assert_eq!(["one", "two"].map(|a| st.hosts.slot_of(a).is_some()), [meanwhile, true]);
        }
    }

    #[test]
    fn a_new_link_starts_with_no_keys_down() {
        const DOT1: u8 = 2;
        let _firmware = firmware();
        with_two_devices();
        Bluetooth.connected("one", true);
        state().count_key(DOT1, true);
        let down = Bluetooth.reports();
        assert_eq!(down.iter().map(|(_, r)| r[0]).collect::<Vec<_>>(), [hid::REP_KEYS, hid::REP_KEYBOARD, hid::REP_MEDIA]);
        assert_eq!(Bluetooth.report("one", 1, hid::REP_KEYS), Some(down[0].1.clone()));
        assert_eq!(Bluetooth.report("two", 1, hid::REP_KEYS), Some(hid::keys_report(&[0; 256])), "not in use");
        Bluetooth.connected("one", false);
        Bluetooth.connected("one", true);
        assert_eq!(Bluetooth.reports(), [], "a view that changes releases them");
        state().count_key(DOT1, true);
        assert_eq!(Bluetooth.reports(), down);
    }

    #[test]
    fn pairing() {
        let _firmware = firmware();
        let key = || LinkKey { value: [0; 16], kind: 0 };
        for (on, busy, text) in [(None, None, messages::SET_NO_BLUETOOTH_YET), (Some(false), None, messages::SET_BLUETOOTH_OFF), (Some(true), Some(messages::SET_BLUETOOTH_BUSY), messages::SET_BLUETOOTH_BUSY)] {
            state().bluetooth.on = on;
            state().bluetooth.busy = busy.map(|text| ChipWork { text, by: By::User });
            pair(2);
            assert_eq!((now_shown(), state().hosts.pairing()), (text.text.into(), false));
        }
        state().bluetooth.busy = None;
        state().message = None;
        pair(2);
        assert_eq!((now_shown(), cues()), ("bt3 pairing".into(), vec![Cue::PairingStarted]));
        assert!(Bluetooth.wanted().pairing);
        assert!(Bluetooth.paired("three", "phone", 0, key()));
        assert_eq!(now_shown(), "paired: phone");
        assert_eq!((Bluetooth.wanted().connect, Bluetooth.label("three")), (Some("three".into()), "bt3".into()));
        assert!(state().saving.unsaved());
        assert!(!Bluetooth.paired("late", "", 0, key()), "nobody waits for it any more");
        state().on_status = true;
        pair(3);
        assert!(!state().on_status && state().bluetooth.pairing_echo > now());
        cues();
        assert!(Real.stop_pairing() && !Real.stop_pairing());
        assert_eq!((now_shown(), cues()), ("pairing stopped".into(), vec![Cue::PairingEnded]));
        // Bluetooth going off ends it too.
        pair(3);
        cues();
        state().radio_off();
        assert_eq!((cues(), state().hosts.pairing()), (vec![Cue::PairingEnded], false));
    }

    #[test]
    fn a_failed_key_check_empties_the_slot_only_when_the_device_forgot_us() {
        let _firmware = firmware();
        with_two_devices();
        for (forgotten, text, label) in [(false, "bt2 key check failed", "bt2"), (true, "bt2 unpaired by host", "an unknown device")] {
            Bluetooth.refused("two", forgotten);
            assert_eq!((now_shown(), Bluetooth.label("two")), (text.into(), label.into()));
            assert_eq!(state().saving.unsaved(), forgotten);
        }
    }

    #[test]
    fn a_device_that_unpairs_or_gets_a_name_is_saved() {
        let _firmware = firmware();
        with_two_devices();
        let saves = || std::mem::take(&mut state().saving).unsaved();
        Bluetooth.named("one", "phone");
        assert!(saves() && state().hosts.device_name() == Some("phone"));
        Bluetooth.named("one", "phone");
        assert!(!saves(), "no news");
        Bluetooth.unplugged("one");
        assert!(saves() && state().hosts.slot_of("one").is_none());
    }

    #[test]
    fn nothing_to_switch() {
        let _firmware = firmware();
        for (is, busy, on, text) in [
            (Some(true), None, true, messages::SET_BLUETOOTH_ON),
            (Some(false), None, false, messages::SET_BLUETOOTH_OFF),
            (None, None, true, messages::SET_NO_BLUETOOTH_YET),
            (Some(false), Some(messages::SET_BLUETOOTH_BUSY), true, messages::SET_BLUETOOTH_BUSY),
        ] {
            state().bluetooth.on = is;
            state().bluetooth.busy = busy.map(|text| ChipWork { text, by: By::Firmware });
            Real.set_bluetooth(on);
            assert_eq!((now_shown(), state().bluetooth_text()), (text.text.into(), text));
            state().message = None;
            state().set_bluetooth(on, By::Menu);
            assert_eq!(now_shown(), "", "the settings show it");
            assert_eq!(state().bluetooth.busy.map(|w| w.text), busy);
        }
    }

    /// Until the thread that has the chip is done.
    fn wait_for_chip() {
        for _ in 0..500 {
            if state().bluetooth.busy.is_none() {
                return;
            }
            msleep(10);
        }
        panic!("the chip stays busy");
    }

    #[test]
    fn says_at_once_what_the_chip_is_doing() {
        let _firmware = firmware();
        for on in [true, false] {
            state().bluetooth.on = Some(!on);
            let chip = CHIP.lock().unwrap(); // so it takes a while
            Real.switch(Switch::Bluetooth);
            assert_eq!(now_shown(), if on { "bluetooth starting" } else { "bluetooth stopping" });
            drop(chip);
            wait_for_chip();
        }
        wait_until_not_saved(); // off
    }

    #[test]
    fn switching_on_fails() {
        let _firmware = firmware();
        state().bluetooth.on = Some(false);
        state().settings.bluetooth = false;
        Real.set_bluetooth(true); // there is no chip
        wait_for_chip();
        assert_eq!((now_shown(), cues()), ("bluetooth failed".into(), vec![]));
        assert!(!state().settings.bluetooth);
        assert_eq!(state().bluetooth.on, Some(false));
    }

    #[test]
    fn switching_off_fails() {
        let _firmware = firmware();
        with_two_devices();
        state().settings.bluetooth = true;
        Real.set_bluetooth(false); // there is no chip
        wait_for_chip();
        wait_until_not_saved();
        let st = state();
        assert_eq!((st.bluetooth.on, st.settings.bluetooth, st.hosts.active()), (Some(false), false, Target::Usb));
        drop(st);
        assert!(cues().is_empty());
    }

    #[test]
    fn switching_off_after_a_failure_is_saved() {
        let _firmware = firmware();
        with_two_devices();
        state().bluetooth.on = Some(false);
        state().settings.bluetooth = true;
        Real.set_bluetooth(false);
        wait_for_chip();
        assert!(matches!(cues()[..], [Cue::BluetoothOff]), "no failure this time");
        wait_until_not_saved();
        Real.press(20); // thumb right
        assert_eq!(now_shown(), "bluetooth off, usb");
        let st = state();
        assert_eq!((st.settings.bluetooth, st.hosts.active()), (false, Target::Usb));
    }

    #[test]
    fn the_settings_stay_open_and_show_what_the_chip_does() {
        let _firmware = firmware();
        with_two_devices();
        Bluetooth.connected("one", true);
        Bluetooth.connected("one", false);
        {
            let mut st = state();
            st.hosts.set_connected(Target::Usb, true);
            st.settings.bluetooth = true;
            assert!(!st.on_status);
            st.menu_key();
        }
        cues();
        let shown = || state().menu_text().unwrap();
        for (is, meanwhile) in [("bluetooth on", "bluetooth stopping"), ("bluetooth off", "bluetooth starting")] {
            assert_eq!(shown(), is);
            let chip = CHIP.lock().unwrap(); // so it takes a while
            for _ in 0..2 {
                state().menu_key(); // the second time does nothing
                assert_eq!((shown(), now_shown()), (meanwhile.into(), String::new()));
            }
            drop(chip);
            wait_for_chip(); // there is none
            if is == "bluetooth on" {
                wait_until_not_saved();
            } else {
                assert_eq!(now_shown(), "bluetooth failed");
            }
            state().message = None;
            assert_eq!(shown(), "bluetooth off");
            assert!(!state().host_view() && state().hosts.active() == Target::Usb);
        }
        assert_eq!(cues(), []);
    }

    #[test]
    fn off_for_deep_sleep() {
        let _firmware = firmware();
        state().bluetooth.on = Some(false);
        assert!(off_for_sleep());
        assert!(!state().bluetooth.after_sleep, "it was off already");
        with_two_devices();
        Bluetooth.connected("one", true);
        for _ in 0..2 {
            // The second time it is off already, and still goes on again afterwards.
            assert!(off_for_sleep());
            let st = state();
            assert_eq!((st.bluetooth.on, st.bluetooth.busy.is_none(), st.bluetooth.after_sleep), (Some(false), true, true));
            assert!(!st.hosts.connected(Target::Slot(0)));
        }
        // Back once, and not while something else has the chip.
        for (busy, still) in [(true, true), (false, false)] {
            state().bluetooth.busy = busy.then_some(ChipWork { text: messages::SET_BLUETOOTH_BUSY, by: By::Firmware });
            state().bluetooth_back();
            assert_eq!(state().bluetooth.after_sleep, still);
        }
        wait_for_chip();
        assert_eq!(now_shown(), "bluetooth failed");
    }

    #[test]
    fn a_stop_that_fails_counts_as_off() {
        let _firmware = firmware();
        with_two_devices();
        Bluetooth.connected("one", true);
        assert!(!switch(false)); // there is no chip
        assert_eq!(state().bluetooth.on, Some(false));
        assert!(!state().hosts.connected(Target::Slot(0)));
    }

    #[test]
    fn keys_go_out_in_the_protocol_the_host_used() {
        const DOT1: u8 = 2;
        let _firmware = firmware();
        with_two_devices();
        Bluetooth.connected("one", true);
        state().count_key(DOT1, true);
        Bluetooth.reports();
        Bluetooth.output("one", true, &[hid::REP_STANDARD]);
        let pressed = state().pressed;
        assert_eq!(Bluetooth.reports(), [("one".into(), hid::keys_in(Protocol::Standard, &pressed, cells()))]);
        // A new link starts again with HumanWare's.
        Bluetooth.connected("one", false);
        Bluetooth.connected("one", true);
        state().count_key(DOT1, true);
        assert_eq!(Bluetooth.reports()[0].1[0], hid::REP_KEYS);
    }
}
