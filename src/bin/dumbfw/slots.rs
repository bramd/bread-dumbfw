// SPDX-License-Identifier: MIT
//! The connection in use: choosing a Bluetooth slot or USB, and keeping the slots and that
//! choice over a restart. What each of them has is in `Hosts`.

use super::*;

/// This long after starting, a PC that was there all along doesn't take over from the
/// remembered slot.
const STARTING: f64 = 10.0;

impl Shared {
    /// Soon, so that going past a few slots writes once.
    pub(super) fn save_hosts(&mut self) {
        self.save_hosts_after(2.0);
    }

    /// Without Bluetooth there is no choice to save.
    fn save_hosts_after(&mut self, wait: f64) {
        if self.bluetooth.on.is_some() {
            self.saving.after(now(), wait);
        }
    }

    /// The connection in use and its device.
    pub(super) fn connection_notice(&mut self) {
        let target = self.hosts.active().name();
        let text = self.hosts.device_name().map_or(target.into(), |device| messages::slot_device(target, device));
        self.put_message(Message::notice(&text, now()));
        say!("shown: {target} and its device");
    }
}

/// When the slots are to be written, and what is known of the file.
pub(super) struct Saving {
    due: Option<f64>,
    /// As read at boot or last saved: the same again isn't written. None when unknown, also
    /// while it is being written.
    on_disk: Option<String>,
    /// Until the file has it.
    unsaved: bool,
    /// Saves that failed in a row: only the first one shows.
    failures: u32,
    /// The file was there at boot but couldn't be read: never saved over.
    unreadable: bool,
}

impl Default for Saving {
    fn default() -> Saving {
        Saving { due: None, on_disk: Some(Hosts::default().to_text()), unsaved: false, failures: 0, unreadable: false }
    }
}

impl Saving {
    fn after(&mut self, now: f64, wait: f64) {
        if !self.unreadable {
            (self.due, self.unsaved) = (Some(now + wait), true);
        }
    }

    pub(super) fn due_at(&self) -> f64 {
        self.due.unwrap_or(f64::INFINITY)
    }

    /// Whether to save now: true once.
    pub(super) fn take_due(&mut self, now: f64) -> bool {
        self.due.take_if(|t| now >= *t).is_some()
    }

    pub(super) fn unsaved(&self) -> bool {
        self.unsaved
    }

    /// Whether the file has this already: then nothing is left to save.
    fn unchanged(&mut self, text: &str) -> bool {
        let same = self.on_disk.as_deref() == Some(text);
        self.unsaved &= !same;
        same
    }

    /// `now`: what it is by now, when that changed meanwhile.
    fn saved(&mut self, text: String, now: &str) {
        self.unsaved = text != now;
        (self.on_disk, self.failures) = (Some(text), 0);
    }

    /// Returns the seconds until the next try: less and less often.
    fn failed(&mut self, now: f64) -> f64 {
        // The new file may already be in place: the read-back or a sync failed after the rename.
        self.on_disk = None;
        self.failures += 1;
        self.unsaved = true;
        let wait = 30.0 * f64::from(1u32 << (self.failures.min(5) - 1));
        self.due.get_or_insert(now + wait);
        wait
    }
}

/// At boot.
pub(super) fn load() {
    let mut st = fw().state.lock().unwrap();
    match Hosts::load(settings::PART) {
        Ok(mut hosts) => {
            st.saving.on_disk = Some(hosts.to_text());
            // A slot can't be used with Bluetooth off: USB, as when it goes off later.
            if !st.settings.bluetooth {
                hosts.select(Target::Usb);
            }
            say!("slots: {} active", hosts.active().name());
            st.hosts = hosts;
        }
        Err(e) => {
            say!("slots: not read: {e}; nothing is saved over them until a restart");
            st.saving.unreadable = true;
        }
    }
}

pub(super) fn save() {
    let name = {
        let mut st = fw().state.lock().unwrap();
        // Back where it was, as after going round with the volume keys: no write at all,
        // which would also replay the journal of a partition stock left unclean.
        let text = st.hosts.to_text();
        if st.saving.unchanged(&text) {
            return say("slots: unchanged");
        }
        st.hosts.active().name()
    };
    let mut written = String::new();
    let saved = hosts::save(settings::PART, || {
        let mut st = fw().state.lock().unwrap();
        st.saving.on_disk = None;
        written = st.hosts.to_text();
        written.clone()
    });
    let mut st = fw().state.lock().unwrap();
    match saved {
        Ok(()) => {
            say!("slots: saved, {name} active");
            let text = st.hosts.to_text();
            st.saving.saved(written, &text);
        }
        Err(e) => {
            // Again later, and at the latest before a reboot or power-off. Shown once: a
            // message every time would cover the braille and keep the cells awake.
            let wait = st.saving.failed(now());
            say!("slots: not saved: {e}; again in {wait} s");
            if st.saving.failures == 1 {
                st.notice(messages::SLOTS_NOT_SAVED);
            }
        }
    }
}

/// Goes to a slot or USB: its braille if it is connected, otherwise the status line. Only the
/// user switches Bluetooth on. `look_after`: seconds before looking for the slot's device.
pub(super) fn select(target: Target, look_after: f64) {
    let mut st = fw().state.lock().unwrap();
    let slot = target != Target::Usb;
    if slot && st.bluetooth.on.is_none() {
        return st.notice(messages::NO_BLUETOOTH_YET);
    }
    if st.hosts.active() != target {
        // Once settled: going past slots and back writes nothing.
        st.save_hosts_after(look_after + 2.0);
    } else {
        // Chosen again: its device is called again, as after a key.
        st.bluetooth.presses = st.bluetooth.presses.wrapping_add(1);
    }
    st.hosts.select_from(target, now() + look_after);
    st.show(false);
    st.connection_notice();
}

/// With Bluetooth gone, a slot can't be in use: USB is. The caller's message comes after.
pub(super) fn to_usb() {
    if fw().state.lock().unwrap().hosts.active() != Target::Usb {
        select(Target::Usb, 0.0);
    }
}

/// Whether a PC that connects takes over from a Bluetooth slot that isn't connected. With
/// Bluetooth on, one plugged in at the start first gives the slot's device 10 s.
/// `cable_at_start` is unknown while the cable can't be read.
pub(super) fn usb_may_take_over(since_ready: f64, cable_at_start: Option<bool>, bluetooth: bool) -> bool {
    !bluetooth || cable_at_start == Some(false) || since_ready >= STARTING
}

#[cfg(test)]
mod tests {
    use super::*;
    use testing::{now_shown, state};

    #[test]
    fn saved_once_after_the_last_change() {
        let mut saving = Saving::default();
        assert!(!saving.take_due(100.0) && !saving.unsaved());
        saving.after(10.0, 2.0);
        saving.after(11.0, 2.0);
        assert!(!saving.take_due(12.0) && saving.unsaved());
        assert_eq!(saving.due_at(), 13.0);
        assert!(saving.take_due(13.0) && !saving.take_due(14.0));
        // Until it is written: a reboot meanwhile still saves.
        assert!(saving.unsaved());
        saving.saved("new".into(), "newer");
        assert!(saving.unsaved());
        saving.saved("new".into(), "new");
        assert!(!saving.unsaved() && !saving.unchanged("other"));
        saving.after(20.0, 2.0);
        assert!(saving.unchanged("new") && !saving.unsaved());
    }

    #[test]
    fn a_failed_save_comes_again_later() {
        let mut saving = Saving::default();
        saving.saved("old".into(), "old");
        let mut waits = Vec::new();
        for _ in 0..6 {
            waits.push(saving.failed(100.0));
            assert_eq!(saving.due_at(), 100.0 + waits.last().unwrap());
            assert!(saving.take_due(1000.0) && saving.unsaved());
        }
        assert_eq!(waits, [30.0, 60.0, 120.0, 240.0, 480.0, 480.0]);
        // What the file has is unknown by now, so the old choice is written too.
        assert!(!saving.unchanged("old"));
        // A change meanwhile goes first.
        saving.after(200.0, 2.0);
        saving.failed(200.0);
        assert_eq!(saving.due_at(), 202.0);
        saving.saved("new".into(), "new");
        assert_eq!(saving.failed(300.0), 30.0);
    }

    #[test]
    fn an_unreadable_file_is_left_alone() {
        let mut saving = Saving { unreadable: true, ..Saving::default() };
        saving.after(10.0, 2.0);
        assert!(!saving.take_due(100.0) && !saving.unsaved());
    }

    #[test]
    fn choosing_a_connection() {
        let _firmware = testing::firmware();
        let active = || state().hosts.active();
        // Without a chip only USB is there, and nothing to save.
        select(Target::Slot(0), 0.0);
        assert_eq!((active(), now_shown()), (Target::Usb, messages::NO_BLUETOOTH_YET.into()));
        state().save_hosts();
        assert!(!state().saving.unsaved());
        state().bluetooth.on = Some(true);
        let began = now();
        select(Target::Slot(1), 3.0);
        let due = state().saving.due_at();
        assert!((began + 5.0..began + 60.0).contains(&due), "not while going past slots");
        assert_eq!((active(), now_shown()), (Target::Slot(1), "bt2: empty".into()));
        assert!(state().saving.unsaved());
        // Again: its device is called again, and there is nothing new to save.
        state().saving = Saving::default();
        let presses = state().bluetooth.presses;
        select(Target::Slot(1), 0.0);
        assert_eq!(state().bluetooth.presses, presses + 1);
        assert!(!state().saving.unsaved());
        to_usb();
        assert_eq!(active(), Target::Usb);
    }

    #[test]
    fn usb_take_over() {
        // Bluetooth on: a PC there from the start waits for the slot's device.
        assert!(!usb_may_take_over(3.0, Some(true), true));
        assert!(!usb_may_take_over(3.0, None, true));
        assert!(usb_may_take_over(11.0, Some(true), true));
        // Plugged in later, or with Bluetooth off: at once.
        assert!(usb_may_take_over(3.0, Some(false), true));
        assert!(usb_may_take_over(3.0, Some(true), false));
    }
}
