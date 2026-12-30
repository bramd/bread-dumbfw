// SPDX-License-Identifier: MIT
//! The settings, one at a time on the status line.

use super::*;

struct Entry {
    /// To its next value.
    change: fn(&mut Shared),
    text: fn(&Shared) -> Text,
}

/// Perkins first, as not all models have it.
static ENTRIES: [Entry; 8] = [
    Entry { change: Shared::toggle_perkins, text: |st| st.settings.perkins_text() },
    Entry { change: Shared::toggle_bluetooth, text: Shared::bluetooth_text },
    Entry { change: Shared::next_slot, text: Shared::slot_text },
    Entry { change: Shared::toggle_sound, text: |st| st.settings.sound_text() },
    Entry { change: Shared::toggle_dst, text: |st| st.settings.dst_text() },
    Entry { change: Shared::next_sleep_time, text: |st| st.settings.sleep_text() },
    Entry { change: Shared::next_off_time, text: |st| st.settings.off_text() },
    Entry { change: Shared::toggle_trace, text: |_| if dumbfw::btsnoop::tracing() { messages::SET_TRACE_ON } else { messages::SET_TRACE_OFF } },
];

impl Shared {
    /// Those of this model.
    fn entries(&self) -> &'static [Entry] {
        if self.info.has_perkins { &ENTRIES } else { &ENTRIES[1..] }
    }

    /// Opens the settings, or changes the one that is shown.
    pub(super) fn menu_key(&mut self) {
        match self.menu {
            // On the status, also when a host connects unnoticed.
            None => (self.menu, self.on_status) = (Some(0), true),
            Some(at) => (self.entries()[at].change)(self),
        }
        self.refresh();
    }

    /// The next or previous setting, round at both ends.
    pub(super) fn step_menu(&mut self, forward: bool) {
        self.menu = self.menu.map(|at| step(at, forward, self.entries().len()));
    }

    pub(super) fn menu_text(&self) -> Option<String> {
        self.menu.map(|at| (self.entries()[at].text)(self).plain())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(cell: u8) {
        Real.press(ROUTING_KEYS.start() + cell);
    }

    fn thumb(forward: bool) {
        assert!(matches!(Real.press(if forward { 20 } else { 18 }), Press::Taken(true)));
    }

    fn assert_shown(text: &str) {
        let mut st = testing::state();
        st.refresh();
        assert_eq!(st.shown, Some(dumbfw::text_cells(text)), "{text}");
    }

    /// "open settings" on the cells.
    fn on_the_line(has_perkins: bool) {
        let mut st = testing::state();
        (*st, st.line, st.info.has_perkins) = (testing::fresh(), status::LINES - 1, has_perkins);
        st.sleep.wake(now());
    }

    #[test]
    fn any_routing_key_changes_the_setting_without_a_message() {
        let _firmware = testing::firmware();
        on_the_line(true);
        route(13); // beside the text
        assert_shown("open settings");
        route(0);
        assert_shown("perkins: on");
        // Whether perkins is off, sound on and daylight saving on.
        let settings = [
            [("perkins: off", [true, true, false]), ("perkins: on", [false, true, false])],
            [("sound: off", [false, false, false]), ("sound: on", [false, true, false])],
            [("daylight saving: on", [false, true, true]), ("daylight saving: off", [false, true, false])],
        ];
        for (thumbs, changes) in [0, 3, 1].into_iter().zip(settings) {
            (0..thumbs).for_each(|_| thumb(true)); // past bluetooth and the slot
            for (cell, (text, expected)) in [19, 0].into_iter().zip(changes) {
                route(cell);
                let settings = testing::state().settings;
                assert_eq!([settings.disable_perkins, settings.sound, settings.dst], expected);
                testing::wait_until_not_saved();
                testing::state().message = None;
                assert_shown(text);
            }
        }
        assert!(matches!(testing::state().cues[..], [sound::Cue::SoundOn]));
    }

    #[test]
    fn the_times_go_round_and_hold_at_once() {
        let _firmware = testing::firmware();
        on_the_line(true);
        route(0);
        thumb(false);
        assert_shown("bluetooth trace off");
        for on in [true, false] {
            route(0);
            assert_eq!(dumbfw::btsnoop::tracing(), on);
            assert_shown(if on { "bluetooth trace on" } else { "bluetooth trace off" });
        }
        thumb(false);
        assert_shown("power off: 3 h");
        for hours in [4, 0, 1, 2, 3] {
            route(0);
            testing::wait_until_not_saved();
            testing::state().message = None;
            assert_shown(&if hours == 0 { "power off: never".into() } else { format!("power off: {hours} h") });
            assert_eq!(testing::state().sleep.off_after, sleep::after(60 * hours));
        }
        thumb(false);
        assert_shown("sleep: 5 min");
        for minutes in [10, 15, 30, 45, 60, 0, 1, 2, 3, 5] {
            route(0);
            testing::wait_until_not_saved();
            testing::state().message = None;
            assert_shown(&if minutes == 0 { "sleep: never".into() } else { format!("sleep: {minutes} min") });
            assert_eq!(testing::state().sleep.timeout, sleep::after(minutes));
        }
    }

    #[test]
    fn thumb_keys_go_round_the_settings_of_this_model() {
        let _firmware = testing::firmware();
        let all = ["perkins: on", "no bluetooth yet", "slot: usb", "sound: on", "daylight saving: off", "sleep: 5 min", "power off: 3 h", "bluetooth trace off", "perkins: on"];
        for (has_perkins, mut texts) in [(true, all.to_vec()), (false, [&all[1..8], &all[1..2]].concat())] {
            for forward in [true, false] {
                on_the_line(has_perkins);
                route(0);
                assert_shown(texts[0]);
                for text in &texts[1..] {
                    thumb(forward);
                    assert_shown(text);
                }
                texts.reverse(); // the way back
            }
        }
    }

    #[test]
    fn the_slots_go_round_and_the_settings_stay_open() {
        use bthid::Reader;
        let _firmware = testing::firmware();
        on_the_line(false);
        {
            let mut st = testing::state();
            (st.bluetooth.on, st.sleep.timeout) = (Some(true), Some(60.0));
            testing::pair_two(&mut st);
        }
        route(0);
        thumb(true);
        assert_shown("slot: bt1");
        for name in ["bt2", "bt3", "bt4", "bt5", "usb", "bt1"] {
            route(0);
            assert_shown(&format!("slot: {name}"));
        }
        let look_at = testing::state().hosts.look_at(now());
        assert!(look_at > now() + 1.0 && look_at < testing::state().saving.due_at(), "not while going past slots");
        for (device, connected, text) in [("one", true, "slot: bt1"), ("one", false, "slot: bt1"), ("two", true, "slot: bt2")] {
            assert!(testing::state().sleep.due(now() + 1e6));
            bluetooth::Bluetooth.connected(device, connected);
            assert!(!testing::state().sleep.asleep());
            assert_shown(text);
        }
        assert_eq!(testing::now_shown(), "");
        use sound::Cue::{BluetoothConnected, BluetoothDisconnected};
        assert_eq!(testing::state().cues, [BluetoothConnected, BluetoothDisconnected, BluetoothConnected]);
        Real.home();
        assert!(!testing::state().host_view());
        Real.home();
        assert!(testing::state().host_view());
    }

    #[test]
    fn home_and_another_view_close_the_settings() {
        let _firmware = testing::firmware();
        for close in [|| Real.home(), || testing::state().show(true)] {
            on_the_line(true);
            route(0);
            testing::state().hosts.set_connected(Target::Usb, true);
            assert_shown("perkins: on");
            close();
            assert_shown("---% usb ⣀⣀ ⢾⡱ ⣎⣱ ⣀⣀");
        }
    }
}
