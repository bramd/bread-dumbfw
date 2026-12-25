// SPDX-License-Identifier: MIT
//! The keypad and the buttons: which key is which, and reading them.

use super::*;

const KEYMAP_BI40: &str = "/etc/dumbfw/keymap-bi40.txt";
const KEYMAP_BI20: &str = "/etc/dumbfw/keymap-bi20.txt";
const KEYMAP_QT40: &str = "/etc/dumbfw/keymap-qt40.txt";
/// The buttons as scan codes, so that they go through the same chords as the keypad's keys.
const BUTTONS: [(u16, usize); 4] = [(KEY_OK, KEYPAD_SCANS), (KEY_VOLUMEUP, KEYPAD_SCANS + 1), (KEY_VOLUMEDOWN, KEYPAD_SCANS + 2), (KEY_POWER, KEYPAD_SCANS + 3)];
/// Seconds to hold dot 8 or Enter to leave, without a known Home.
const CONFIRM: f64 = 5.0;

fn built_in(model: &Model) -> &'static str {
    match model.eeprom {
        "_HWBI20" => KEYMAP_BI20,
        "_APHQT40" | "_HWQT40" => KEYMAP_QT40,
        _ => KEYMAP_BI40,
    }
}

/// The keys as in the key map `path`, or in the model's own; and whether one is known as Home.
pub(super) fn load_keys(model: &Model, path: Option<String>) -> (Keys, bool) {
    let path = path.unwrap_or_else(|| built_in(model).into());
    let text = fs::read_to_string(&path);
    if text.is_err() {
        say!("no keymap at {path}: keys are not reported");
    }
    let (map, n) = hid::parse_keymap(text.as_deref().unwrap_or_default());
    if text.is_ok() {
        say!("keymap {path}: {n} keys");
    }
    let (keys, home_known) = keys(model, &map, &path);
    if !home_known {
        say("no key map with Home for this model: hold dot 8 or Enter for 5 s to leave");
    }
    (keys, home_known)
}

fn keys(model: &Model, map: &[u8; KEYPAD_SCANS], path: &str) -> (Keys, bool) {
    let mut keys = Keys::default();
    keys.map[..KEYPAD_SCANS].copy_from_slice(map);
    // The Mantis Q40's Home is the OK button (PE24), not a keypad key.
    let ok_is_home = model.product == "APH Mantis Q40";
    // Without a known Home key, leaven's own mapping of dot 8 (Enter on QWERTY models) is the way
    // back to stock. The built-in key maps are only right for the BI 40X and the BI 20X.
    let home_known = ok_is_home || map.contains(&HOME_CODE) && (path != built_in(model) || ["_HWBI40", "_HWBI20"].contains(&model.eeprom));
    // shortcut: OK does nothing, unless it is Home.
    let ok = if ok_is_home { HOME_CODE } else { 0 };
    for ((_, scan), code) in BUTTONS.into_iter().zip([ok, VOLUME_UP_CODE, VOLUME_DOWN_CODE, POWER_CODE]) {
        keys.map[scan] = code;
    }
    (keys, home_known)
}

/// Each None until the kernel has it, and again when it is lost.
pub(super) struct Input {
    pub(super) keypad: Option<File>,
    pub(super) buttons: Option<File>,
    home_known: bool,
    /// Since when dot 8 or Enter is down.
    confirm: Option<f64>,
}

fn queued(device: &mut Option<File>) -> Vec<sys::InputEvent> {
    device.as_mut().and_then(|d| dumbfw::read_events(d).ok()).unwrap_or_default()
}

fn lost(revents: i16) -> bool {
    revents & (libc::POLLERR | libc::POLLHUP) != 0
}

impl Input {
    /// The keypad comes later, with `open_missing`.
    pub(super) fn open(home_known: bool) -> Input {
        let buttons = dumbfw::open_input(dumbfw::BUTTONS_NAME);
        say(if buttons.is_some() { "buttons opened" } else { "no buttons device yet" });
        Input { keypad: None, buttons, home_known, confirm: None }
    }

    pub(super) fn open_missing(&mut self) {
        if self.keypad.is_none() {
            self.keypad = dumbfw::open_input(dumbfw::KEYPAD_NAME);
            if self.keypad.is_some() {
                say("keypad opened");
            }
        }
        if self.buttons.is_none() {
            self.buttons = dumbfw::open_input(dumbfw::BUTTONS_NAME);
            if self.buttons.is_some() {
                say("buttons opened");
            }
        }
    }

    pub(super) fn none(&self) -> bool {
        self.keypad.is_none() && self.buttons.is_none()
    }

    pub(super) fn read_buttons(&mut self, keys: &mut Keys, fw: &mut dyn Firmware, revents: i16) {
        if lost(revents) {
            self.buttons = None;
            keys.forget_buttons();
        }
        if revents & libc::POLLIN != 0 {
            button_events(keys, fw, queued(&mut self.buttons));
        }
    }

    /// Lost, or closed for deep sleep: releases go unseen.
    pub(super) fn close_keypad(&mut self, keys: &mut Keys, fw: &mut dyn Firmware) {
        (self.keypad, self.confirm) = (None, None);
        keys.release_all(fw);
    }

    pub(super) fn read_keypad(&mut self, keys: &mut Keys, fw: &mut dyn Firmware, revents: i16) {
        if lost(revents) {
            self.close_keypad(keys, fw);
        }
        if revents & libc::POLLIN != 0 {
            let events = queued(&mut self.keypad);
            self.keypad_events(keys, fw, events);
        }
    }

    fn keypad_events(&mut self, keys: &mut Keys, fw: &mut dyn Firmware, events: Vec<sys::InputEvent>) {
        for ev in events {
            match (ev.kind, ev.code) {
                (EV_MSC, MSC_SCAN) => keys.handle_scan(fw, (ev.value & 0x7f) as usize, ev.value & 0x80 != 0, ev.time),
                (EV_KEY, KEY_BRL_DOT8 | KEY_ENTER) => self.confirm = (ev.value != 0).then_some(ev.time),
                (EV_SYN, SYN_DROPPED) => {
                    say("keypad events lost");
                    keys.release_all(fw);
                    self.confirm = None;
                }
                _ => {}
            }
        }
    }

    pub(super) fn confirming(&self) -> bool {
        self.confirm.is_some()
    }

    /// Whether to leave, without a known Home.
    pub(super) fn confirmed(&self, now: f64) -> bool {
        !self.home_known && self.confirm.is_some_and(|since| now - since >= CONFIRM)
    }
}

fn button_events(keys: &mut Keys, fw: &mut dyn Firmware, events: Vec<sys::InputEvent>) {
    for ev in events {
        if ev.kind == EV_SYN && ev.code == SYN_DROPPED {
            keys.forget_buttons();
        }
        let scan = BUTTONS.iter().find(|b| b.0 == ev.code && keys.map[b.1] != 0).map(|b| b.1);
        if let Some(scan) = scan.filter(|_| ev.kind == EV_KEY && ev.value != 2) {
            if ev.value == 1 {
                say!("button {}", sys::key_name(ev.code));
            }
            keys.handle_scan(fw, scan, ev.value != 0, ev.time);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{firmware, state};
    use super::*;

    const BI40: &str = include_str!("../../../device/keymap-bi40.txt");
    const BI20: &str = include_str!("../../../device/keymap-bi20.txt");
    const QT40: &str = include_str!("../../../device/keymap-qt40.txt");

    const STICKS: &str = "/mnt/dumbfw-keymap.txt";

    fn event(kind: u16, code: u16, value: i32) -> sys::InputEvent {
        sys::InputEvent { time: now(), kind, code, value }
    }

    fn no_devices(home_known: bool) -> Input {
        Input { keypad: None, buttons: None, home_known, confirm: None }
    }

    #[test]
    fn home_and_ok_of_each_model() {
        for model in MODELS {
            let (path, own) = match model.eeprom {
                "_HWBI20" => ("/etc/dumbfw/keymap-bi20.txt", BI20),
                "_APHQT40" | "_HWQT40" => ("/etc/dumbfw/keymap-qt40.txt", QT40),
                _ => ("/etc/dumbfw/keymap-bi40.txt", BI40),
            };
            let (map, _) = hid::parse_keymap(own);
            assert_eq!(built_in(model), path);
            let (keys, home_known) = keys(model, &map, path);
            let mantis = model.product == "APH Mantis Q40";
            assert_eq!(home_known, mantis || ["_HWBI40", "_HWBI20"].contains(&model.eeprom), "{}", model.eeprom);
            assert_eq!(keys.map[KEYPAD_SCANS..], [if mantis { HOME_CODE } else { 0 }, VOLUME_UP_CODE, VOLUME_DOWN_CODE, POWER_CODE]);
            assert_eq!(keys.map[..KEYPAD_SCANS], map);
        }
    }

    #[test]
    fn a_key_map_from_the_stick_can_tell_home_on_any_model() {
        let other = MODELS.iter().find(|m| m.eeprom == "_APHBT20").unwrap();
        let (with_home, _) = hid::parse_keymap("5 255 home");
        assert!(keys(other, &with_home, STICKS).1 && !keys(other, &with_home, built_in(other)).1);
        assert!(!keys(other, &[0; KEYPAD_SCANS], STICKS).1);
    }

    #[test]
    fn a_missing_key_map_leaves_the_buttons() {
        let (keys, home_known) = load_keys(&MODELS[0], Some("/nowhere/keymap.txt".into()));
        assert!(!home_known && keys.map[..KEYPAD_SCANS] == [0; KEYPAD_SCANS] && keys.map.contains(&POWER_CODE));
    }

    #[test]
    fn dot_8_held_leaves_only_without_home() {
        let _firmware = firmware();
        let (mut keys, mut input) = (Keys::default(), no_devices(false));
        let start = now();
        input.keypad_events(&mut keys, &mut Real, vec![event(EV_KEY, KEY_BRL_DOT8, 1)]);
        assert!(input.confirming() && !input.confirmed(start + 4.9) && input.confirmed(now() + 5.0));
        input.home_known = true;
        assert!(!input.confirmed(now() + 5.0));
        input.home_known = false;
        // Let go, events lost, or the keypad gone.
        input.keypad_events(&mut keys, &mut Real, vec![event(EV_KEY, KEY_BRL_DOT8, 0)]);
        assert!(!input.confirming());
        input.keypad_events(&mut keys, &mut Real, vec![event(EV_KEY, KEY_ENTER, 1), event(EV_SYN, SYN_DROPPED, 0)]);
        assert!(!input.confirming());
        input.keypad_events(&mut keys, &mut Real, vec![event(EV_KEY, KEY_ENTER, 1)]);
        input.read_keypad(&mut keys, &mut Real, libc::POLLHUP);
        assert!(!input.confirming() && input.none());
    }

    #[test]
    fn keys_go_to_the_host_by_scan_code() {
        const DOT1: u8 = 2;
        let _firmware = firmware();
        let mut map = [0; KEYPAD_SCANS];
        map[5] = DOT1;
        let (mut keys, _) = keys(&MODELS[0], &map, STICKS);
        testing::pair_two(&mut state());
        state().hosts.set_connected(Target::Slot(0), true);
        let mut input = no_devices(true);
        input.keypad_events(&mut keys, &mut Real, vec![event(EV_MSC, MSC_SCAN, 0x85)]);
        assert_eq!(state().pressed[DOT1 as usize], 1);
        input.keypad_events(&mut keys, &mut Real, vec![event(EV_MSC, MSC_SCAN, 5)]);
        assert_eq!(state().pressed[DOT1 as usize], 0);
        input.keypad_events(&mut keys, &mut Real, vec![event(EV_MSC, MSC_SCAN, 0x85), event(EV_SYN, SYN_DROPPED, 0)]);
        assert_eq!(state().pressed[DOT1 as usize], 0);
        input.keypad_events(&mut keys, &mut Real, vec![event(EV_MSC, MSC_SCAN, 0x85)]);
        input.read_keypad(&mut keys, &mut Real, libc::POLLHUP);
        assert_eq!(state().pressed[DOT1 as usize], 0);
    }

    #[test]
    fn power_held_and_buttons_lost() {
        let _firmware = firmware();
        let (mut keys, _) = keys(&MODELS[0], &[0; KEYPAD_SCANS], STICKS);
        let down = || vec![event(EV_KEY, KEY_POWER, 1), event(EV_KEY, KEY_POWER, 2)];
        button_events(&mut keys, &mut Real, down());
        assert_eq!(keys.held(&mut Real, now() + 60.0), Some(Held::PowerOff));
        button_events(&mut keys, &mut Real, vec![event(EV_KEY, KEY_POWER, 0)]);
        button_events(&mut keys, &mut Real, down());
        button_events(&mut keys, &mut Real, vec![event(EV_SYN, SYN_DROPPED, 0)]);
        assert_eq!(keys.held(&mut Real, now() + 60.0), None);
        button_events(&mut keys, &mut Real, down());
        no_devices(true).read_buttons(&mut keys, &mut Real, libc::POLLHUP);
        assert_eq!(keys.held(&mut Real, now() + 60.0), None);
    }
}
