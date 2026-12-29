// SPDX-License-Identifier: MIT
//! The connection in use: choosing a Bluetooth slot or USB, and keeping the slots and that
//! choice over a restart. What each of them has is in `Hosts`.

use super::*;

/// Seconds before saving, so that going past a few slots writes once.
const SAVE_WAIT: f64 = 2.0;

impl Shared {
    /// Soon.
    pub(super) fn save_hosts(&mut self) {
        self.save_hosts_after(SAVE_WAIT);
    }

    /// Without Bluetooth there is no choice to save.
    fn save_hosts_after(&mut self, wait: f64) {
        if self.bluetooth.on.is_some() {
            self.saving.after(now(), wait);
        }
    }

    /// Goes to a slot or USB: its braille if it is connected, otherwise the status line. Only the
    /// user switches Bluetooth on. `look_after`: seconds before looking for the slot's device.
    pub(super) fn select(&mut self, target: Target, look_after: f64) {
        if target != Target::Usb && self.bluetooth.on.is_none() {
            return self.notice(messages::SET_NO_BLUETOOTH_YET);
        }
        self.go_to(target, look_after);
        self.show(false);
        self.connection_notice();
    }

    fn go_to(&mut self, target: Target, look_after: f64) {
        if self.hosts.active() != target {
            // Once settled: going past slots and back writes nothing.
            self.save_hosts_after(look_after + SAVE_WAIT);
        } else {
            // Chosen again: its device is called again, as after a key.
            self.call_host();
        }
        self.hosts.select_from(target, now() + look_after);
    }

    /// In the settings: as volume up.
    pub(super) fn next_slot(&mut self) {
        self.go_to(self.hosts.step(true), messages::NOTICE);
    }

    pub(super) fn slot_text(&self) -> Text {
        match self.hosts.active() {
            Target::Slot(slot) => messages::SET_SLOT.with(slot as u32 + 1),
            Target::Usb => messages::SET_SLOT_USB,
        }
    }

    /// With Bluetooth gone, a slot can't be in use: USB is. The caller's message goes before its
    /// name. In the settings nothing is told, and they stay open.
    pub(super) fn leave_slot(&mut self, in_menu: bool) {
        if self.hosts.active() == Target::Usb {
            return;
        }
        if in_menu {
            self.go_to(Target::Usb, 0.0);
        } else {
            self.select(Target::Usb, 0.0);
        }
    }

    pub(super) fn connection_notice(&mut self) {
        let target = self.hosts.active().name();
        match self.hosts.device_name().map(String::from) {
            Some(device) => self.notice_of(messages::CONN_DEVICE, target, &device),
            None => self.notice(messages::CONN_USB),
        }
    }
}

/// When the slots are to be written, and what is known of the file.
#[derive(Default)]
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

    /// Whether the file has this already.
    fn unchanged(&self, text: &str) -> bool {
        self.on_disk.as_deref() == Some(text)
    }

    /// `unsaved`: more changed meanwhile.
    fn saved(&mut self, text: String, unsaved: bool) {
        self.unsaved = unsaved;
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
        Ok((mut hosts, file)) => {
            // Devices came or went in stock.
            if hosts.to_text() != file {
                st.saving.after(now(), SAVE_WAIT);
            }
            st.saving.on_disk = Some(file);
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
    {
        let mut st = fw().state.lock().unwrap();
        // Back where it was, as after going round with the volume keys: no write at all,
        // which would also replay the journal of a partition stock left unclean.
        if !st.hosts.devices_changed() && st.saving.unchanged(&st.hosts.to_text()) {
            st.saving.unsaved = false;
            return say("slots: unchanged");
        }
    }
    let mut written = hosts::Unsaved::default();
    let saved = hosts::save(settings::PART, || {
        let mut st = fw().state.lock().unwrap();
        st.saving.on_disk = None;
        written = st.hosts.take_unsaved();
        written.clone()
    });
    let mut st = fw().state.lock().unwrap();
    match saved {
        Ok(()) => {
            say!("slots: saved, {}", written.text.lines().nth(1).unwrap_or_default());
            let unsaved = st.hosts.devices_changed() || st.hosts.to_text() != written.text;
            st.saving.saved(written.text, unsaved);
        }
        Err(e) => {
            st.hosts.put_back(written);
            // Again later, and at the latest before a reboot or power-off. Shown once: a
            // message every time would cover the braille and keep the cells awake.
            let wait = st.saving.failed(now());
            say!("slots: not saved: {e}; again in {wait} s");
            if st.saving.failures == 1 {
                st.notice(messages::SAVE_SLOTS_FAILED);
            }
        }
    }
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
        saving.saved("new".into(), true);
        assert!(saving.unsaved());
        saving.saved("new".into(), false);
        assert!(!saving.unsaved() && !saving.unchanged("other"));
        assert!(saving.unchanged("new"));
    }

    #[test]
    fn a_failed_save_comes_again_later() {
        let mut saving = Saving::default();
        saving.saved("old".into(), false);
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
        saving.saved("new".into(), false);
        assert_eq!(saving.failed(300.0), 30.0);
    }

    /// Here there is no partition to read or write.
    #[test]
    fn a_file_that_cannot_be_read_is_never_saved_over_and_a_failing_save_shows_once() {
        let _firmware = testing::firmware();
        load();
        state().bluetooth.on = Some(true);
        state().select(Target::Slot(1), 0.0);
        assert!(!state().saving.unsaved() && state().saving.due_at() == f64::INFINITY);
        // Read well, but then writing fails.
        state().saving = Saving::default();
        state().select(Target::Slot(2), 0.0);
        for shown in ["slots not saved", ""] {
            state().message = None;
            state().saving.take_due(f64::INFINITY);
            save();
            assert_eq!(now_shown(), shown);
            assert!(state().saving.unsaved() && state().saving.due_at() < f64::INFINITY);
        }
        // The file has it already: nothing to write.
        let text = state().hosts.to_text();
        state().saving.on_disk = Some(text);
        save();
        assert!(!state().saving.unsaved());
        // Not when only stock's files are to change.
        state().hosts.start_pairing(2, 0.0);
        assert!(state().hosts.paired("00:00:5E:00:53:01", "PC", 0, dumbfw::bluez::LinkKey { kind: 7, value: [0; 16] }));
        let text = state().hosts.to_text();
        state().saving.on_disk = Some(text);
        save();
        assert!(state().saving.unsaved() && state().hosts.devices_changed());
    }

    #[test]
    fn choosing_a_connection() {
        let _firmware = testing::firmware();
        let active = || state().hosts.active();
        // Without a chip only USB is there, and nothing to save.
        state().select(Target::Slot(0), 0.0);
        assert_eq!((active(), now_shown()), (Target::Usb, "no bluetooth yet".into()));
        state().save_hosts();
        assert!(!state().saving.unsaved());
        state().bluetooth.on = Some(true);
        state().message = None;
        state().on_status = true;
        let began = now();
        state().select(Target::Slot(1), 3.0);
        let due = state().saving.due_at();
        assert!((began + 5.0..began + 60.0).contains(&due), "not while going past slots");
        assert!((began + 3.0..began + 60.0).contains(&state().hosts.look_at(began)));
        assert_eq!((active(), now_shown()), (Target::Slot(1), "bt2: empty".into()));
        assert!(state().saving.unsaved() && !state().on_status);
        // Again: its device is called again, and there is nothing new to save.
        state().saving = Saving::default();
        let presses = state().bluetooth.presses;
        state().select(Target::Slot(1), 0.0);
        assert_eq!(state().bluetooth.presses, presses + 1);
        assert!(!state().saving.unsaved());
        state().leave_slot(false);
        assert_eq!(active(), Target::Usb);
    }
}
