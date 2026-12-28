// SPDX-License-Identifier: MIT
//! The reader's keys: chords with Home, the volume keys, the keys that woke the cells, and
//! which keys a host knows are down. What that does to the rest of the firmware goes through
//! `Firmware`, so the tests can follow it without the firmware.

use crate::hosts::Target;
use crate::status::Switch;
use crate::say;

/// Not a HumanWare key: Home switches to the status and back, or held, is our exit.
pub const HOME_CODE: u8 = 255;
/// Not a HumanWare key either: the BI 40X has volume down on the keypad, not on a GPIO.
pub const VOLUME_DOWN_CODE: u8 = 254;
/// Nor is volume up, a GPIO button: through here, so that it chords with Home like volume down.
pub const VOLUME_UP_CODE: u8 = 253;
/// Nor is power, a GPIO button.
pub const POWER_CODE: u8 = 252;
/// Nor is Fn, on the Mantis.
const FN_CODE: u8 = 251;
/// A keyboard key in the key map is its HID usage plus this: after the routing keys.
pub const KEYBOARD: u8 = 120;
/// Except these, which are their usage: left Ctrl, Shift, Alt and Windows, then the right ones.
pub const MODIFIERS: std::ops::RangeInclusive<u8> = 0xe0..=0xe7;
/// F1 to F3 with Fn: the host's mute, volume down and volume up.
pub const MEDIA: std::ops::RangeInclusive<u8> = 248..=250;
const DIGIT1_CODE: u8 = KEYBOARD + 0x1e;
const ENTER_CODE: u8 = KEYBOARD + 0x28;
const BACKSPACE_CODE: u8 = KEYBOARD + 0x2a;
const RIGHT_CTRL_CODE: u8 = 0xe4;
/// The keypad's scan codes are below this; the GPIO buttons get the ones above.
pub const KEYPAD_SCANS: usize = 128;
const SCANS: usize = KEYPAD_SCANS + 4;
/// HumanWare's Space. Both space bars have it.
pub const SPACE_CODE: u8 = 10;
/// HumanWare codes of dots 1 to 8.
pub const DOTS: std::ops::RangeInclusive<u8> = 2..=9;
/// Whether a key for the host types: a dot, Space, or one of the keyboard.
pub fn types(code: u8) -> bool {
    DOTS.contains(&code) || code == SPACE_CODE || code >= KEYBOARD
}
/// HumanWare codes of the thumb keys: previous, left, right, next.
pub const THUMB_KEYS: std::ops::RangeInclusive<u8> = 17..=20;
/// Where a thumb key goes on the status line: right and next forward, left and previous back.
pub fn thumb_forward(code: u8) -> Option<bool> {
    THUMB_KEYS.contains(&code).then(|| code >= THUMB_KEYS.start() + 2)
}
/// HumanWare codes of the routing keys, from the left.
pub const ROUTING_KEYS: std::ops::RangeInclusive<u8> = 80..=119;
/// HumanWare codes of command keys 1 to 6.
pub const COMMAND_KEYS: std::ops::RangeInclusive<u8> = 11..=16;
/// What a key chooses with Fn: 1 to 6. With Home: command 1 to 6, or dots 1 to 6 as not every
/// model has those.
fn target(with: u8, code: u8) -> Option<Target> {
    let first = match with {
        FN_CODE => DIGIT1_CODE,
        _ if COMMAND_KEYS.contains(&code) => *COMMAND_KEYS.start(),
        _ => *DOTS.start(),
    };
    Target::nth(code.checked_sub(first)? as usize)
}
/// What a key is for the host with Fn, as in stock but for F1 to F3.
fn with_fn(code: u8) -> Option<u8> {
    if code == RIGHT_CTRL_CODE {
        return Some(KEYBOARD + 0x65); // Application
    }
    let usage = match code.checked_sub(KEYBOARD)? {
        f @ 0x3a..=0x3c => return Some(MEDIA.start() + (f - 0x3a)),
        0x50 => 0x4a, // left: Home
        0x4f => 0x4d, // right: End
        0x52 => 0x4b, // up: Page Up
        0x51 => 0x4e, // down: Page Down
        0x42 => 0x49, // F9: Insert
        0x43 => 0x46, // F10: Print Screen
        0x44 => 0x47, // F11: Scroll Lock
        0x45 => 0x48, // F12: Pause
        _ => return None,
    };
    Some(KEYBOARD + usage)
}
/// A combination held this long does its other action at once, and power switches off.
const HOLD: f64 = 2.0;
/// Home alone, held this long, is the exit. Longer than the others: coming back from stock
/// takes a minute.
const EXIT_HOLD: f64 = 3.0;

/// What the firmware's own keys do.
#[derive(Clone, Copy)]
enum Action {
    /// The status line, or back to the braille.
    Status,
    Perkins,
    Select(Target),
    Pair(usize),
    /// The active slot.
    Empty,
    Bluetooth(bool),
    Sound(bool),
    /// The next or previous connection.
    Step(bool),
    /// For the main loop.
    Ask(Held),
}

/// A combination that is down.
struct Chord {
    /// What it does when released.
    released: Option<Action>,
    /// What it does instead, held until this time.
    held: Option<(Action, f64)>,
}

/// What these keys do together: released, and held for how long instead. `codes` has the highest
/// first, so Home. Any other combination does nothing.
///
/// Not here: power (`Keys::power`), and dot 8 as the exit without a known Home (`Input::confirmed`).
fn combination(codes: &[u8], since: f64) -> Option<Chord> {
    use Action::*;
    let (released, held) = match *codes {
        [HOME_CODE] => (Some(Status), Some((Ask(Held::Exit), EXIT_HOLD))),
        [HOME_CODE, SPACE_CODE] => (Some(Perkins), None),
        [HOME_CODE, VOLUME_DOWN_CODE] | [FN_CODE, ENTER_CODE] => (Some(Bluetooth(false)), Some((Ask(Held::Stick), HOLD))),
        [HOME_CODE, VOLUME_UP_CODE] | [FN_CODE, BACKSPACE_CODE] => (Some(Bluetooth(true)), Some((Ask(Held::Upgrade), HOLD))),
        [with @ (HOME_CODE | FN_CODE), key] => match target(with, key)? {
            Target::Slot(slot) => (Some(Select(Target::Slot(slot))), Some((Pair(slot), HOLD))),
            Target::Usb => (Some(Select(Target::Usb)), Some((Empty, HOLD))),
        },
        [VOLUME_DOWN_CODE] => (Some(Step(false)), Some((Sound(false), HOLD))),
        [VOLUME_UP_CODE] => (Some(Step(true)), Some((Sound(true), HOLD))),
        _ => return None,
    };
    Some(Chord { released, held: held.map(|(action, hold)| (action, since + hold)) })
}

/// What was held long enough, for the main loop to do.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Held {
    Exit,
    PowerOff,
    Upgrade,
    /// A start from the stick.
    Stick,
}

/// What a pressed key did, once it got past the chords.
pub enum Press {
    /// The host has it.
    ToHost,
    /// The firmware used it; whether the cells need updating.
    Taken(bool),
    /// A switch on the status line: done outside the firmware's lock.
    Switch(Switch),
}

/// What the keys ask of the firmware. Each call is one step it takes at once.
pub trait Firmware {
    /// Whether the braille keyboard is off and this is one of its keys.
    fn keyboard_off(&mut self, code: u8) -> bool;
    /// A key went down, which counts as use: whether the cells were off, and whether the view changed.
    fn key_down(&mut self) -> (bool, bool);
    /// Calls the active slot's device again, if it isn't connected.
    fn call_host(&mut self);
    /// The same for power, pressed at `time`: the only key that wakes cells it has switched off.
    /// And from when it counts as held.
    fn power_key_down(&mut self, time: f64) -> (bool, bool, f64);
    fn cells_off(&mut self);
    /// Whether a pairing was going on; it isn't any more.
    fn stop_pairing(&mut self) -> bool;
    /// No host has a key down any more. Unless `always`, only if one had.
    fn release_host_keys(&mut self, always: bool);
    /// From the braille to the status line or back. Takes any message away.
    fn home(&mut self);
    /// The active host's braille, if it is connected.
    fn show_host(&mut self);
    /// `settle`: the choice counts once its name has gone, so passing a slot wakes nothing.
    fn select(&mut self, target: Target, settle: bool);
    /// The next or previous connection, for the volume keys.
    fn step(&mut self, up: bool) -> Target;
    /// A PC came or left: whether USB is the active connection, and whether it takes over.
    fn usb_connected(&mut self, connected: bool) -> (bool, bool);
    fn pair(&mut self, slot: usize);
    fn empty_slot(&mut self);
    fn set_bluetooth(&mut self, on: bool);
    fn set_sound(&mut self, on: bool);
    fn toggle_perkins(&mut self);
    fn toggle_dst(&mut self);
    fn switch(&mut self, switch: Switch);
    /// A key that isn't part of a chord went down.
    fn press(&mut self, code: u8) -> Press;
    /// A key the host has seen go down came up.
    fn release(&mut self, code: u8);
}

pub struct Keys {
    pub map: [u8; SCANS],
    scan_down: [bool; SCANS],
    sent: [u8; SCANS],    // as what the host knows it is down, or 0
    blocked: bool,        // no key does anything until all are up
    reported: [bool; SCANS],
    power: Option<(f64, bool)>, // down since when, and whether it only woke the cells or stopped a pairing
    chord: Option<Chord>, // exactly the keys that are down
    asked: Option<Held>,
    pub view_changed: bool, // the main loop updates the cells
}

// Not derived: Rust doesn't do that for arrays this long.
impl Default for Keys {
    fn default() -> Keys {
        Keys {
            map: [0; SCANS],
            scan_down: [false; SCANS],
            sent: [0; SCANS],
            blocked: false,
            reported: [false; SCANS],
            power: None,
            chord: None,
            asked: None,
            view_changed: false,
        }
    }
}

/// Whether the host never gets this key.
fn ours(code: u8) -> bool {
    matches!(code, HOME_CODE | VOLUME_UP_CODE | VOLUME_DOWN_CODE | FN_CODE)
}

impl Keys {
    /// The main loop updates the cells, and no host knows of a key that is down: also when the
    /// view didn't change after all, as when a chord was refused.
    fn other_view(&mut self, fw: &mut dyn Firmware) {
        (self.sent, self.view_changed) = ([0; SCANS], true);
        fw.release_host_keys(false);
    }

    fn select(&mut self, fw: &mut dyn Firmware, target: Target) {
        fw.select(target, false);
        self.other_view(fw);
    }

    /// A PC came or left. It takes over from a slot without a connection.
    pub fn set_usb(&mut self, fw: &mut dyn Firmware, connected: bool) {
        let (active, take_over) = fw.usb_connected(connected);
        if take_over {
            self.select(fw, Target::Usb);
        } else if active {
            fw.show_host();
            self.other_view(fw);
        }
    }

    fn act(&mut self, fw: &mut dyn Firmware, action: Action) {
        match action {
            Action::Status => {
                fw.home();
                self.other_view(fw);
            }
            Action::Perkins => fw.toggle_perkins(),
            Action::Select(target) => self.select(fw, target),
            Action::Pair(slot) => {
                fw.pair(slot);
                self.other_view(fw);
            }
            Action::Empty => {
                fw.empty_slot();
                self.other_view(fw);
            }
            Action::Bluetooth(on) => fw.set_bluetooth(on),
            Action::Sound(on) => fw.set_sound(on),
            Action::Step(up) => {
                let target = fw.step(up);
                fw.select(target, true);
                self.other_view(fw);
            }
            Action::Ask(held) => self.asked = Some(held),
        }
    }

    /// A key of the chord was released, or it was held long enough.
    fn chord_done(&mut self, fw: &mut dyn Firmware, time: f64) {
        let Some(chord) = self.chord.take() else { return };
        let held = chord.held.filter(|(_, due)| time >= *due).map(|(action, _)| action);
        if let Some(action) = held.or(chord.released) {
            self.act(fw, action);
        }
    }

    /// The main loop asks this on each pass: what was held long enough is done at once,
    /// and the release then does nothing more.
    pub fn held(&mut self, fw: &mut dyn Firmware, time: f64) -> Option<Held> {
        // Whatever else is down: it must always work.
        if self.power.is_some_and(|(since, _)| time - since >= HOLD) {
            self.power = None;
            return Some(Held::PowerOff);
        }
        if self.chord.as_ref().is_some_and(|c| c.held.is_some_and(|(_, due)| time >= due)) {
            self.chord_done(fw, time);
        }
        self.asked.take()
    }

    /// When something will have been held long enough.
    pub fn due(&self) -> f64 {
        let chord = self.chord.as_ref().and_then(|c| c.held.map(|(_, due)| due));
        let power = self.power.map(|(since, _)| since + HOLD);
        power.or(chord).unwrap_or(f64::INFINITY)
    }

    /// Events were lost, perhaps releases: from here on all keys count as up, except power.
    pub fn release_all(&mut self, fw: &mut dyn Firmware) {
        (self.scan_down, self.sent, self.blocked, self.chord) = ([false; SCANS], [0; SCANS], false, None);
        fw.release_host_keys(true);
    }

    /// Button events were lost, or the buttons themselves: the buttons count as up,
    /// without doing anything, and block no other key.
    pub fn forget_buttons(&mut self) {
        if self.scan_down[KEYPAD_SCANS..].contains(&true) {
            self.chord = None;
        }
        self.scan_down[KEYPAD_SCANS..].fill(false);
        self.blocked &= self.scan_down.contains(&true);
        self.power = None;
    }

    /// Not one of our chords, or power: the host sees all its keys released, and no key does
    /// anything until all are up.
    fn block(&mut self, fw: &mut dyn Firmware) {
        (self.blocked, self.sent, self.chord) = (self.scan_down.contains(&true), [0; SCANS], None);
        fw.release_host_keys(false);
    }

    /// Never combines, and always works.
    fn power(&mut self, fw: &mut dyn Firmware, down: bool, time: f64) {
        if down {
            self.block(fw);
            let stopped = fw.stop_pairing();
            let (asleep, view_changed, since) = fw.power_key_down(time);
            self.view_changed |= view_changed;
            self.power = Some((since, stopped || asleep));
        } else if let Some((since, woke)) = self.power.take() {
            if time - since >= HOLD {
                self.asked = Some(Held::PowerOff); // let go before the main loop asked
            } else if !woke {
                fw.cells_off();
            }
        }
    }

    fn is_down(&self, code: u8) -> bool {
        (0..SCANS).any(|s| self.scan_down[s] && self.map[s] == code)
    }

    /// Whether the keys that are down, `last` the newest, may be so together. Our chords are
    /// recognised only here; they act when released or held.
    fn allowed(&mut self, last: u8, time: f64) -> bool {
        self.chord = None;
        let mut codes: Vec<u8> = (0..SCANS).filter(|&s| self.scan_down[s]).map(|s| self.map[s]).collect();
        // Fn forbids nothing: outside its combinations the host gets the keys.
        let strict = codes.iter().any(|&c| ours(c) && c != FN_CODE);
        // The host already has what came before Home or Fn, except for a volume key.
        if matches!(last, HOME_CODE | FN_CODE) && !codes.iter().all(|&c| ours(c)) {
            return !strict;
        }
        codes.sort_by(|a, b| b.cmp(a));
        self.chord = combination(&codes, time);
        self.chord.is_some() || !strict
    }

    /// `time` is when it happened: a busy main loop may see it later.
    pub fn handle_scan(&mut self, fw: &mut dyn Firmware, scan: usize, down: bool, time: f64) {
        let code = self.map[scan];
        if code == POWER_CODE {
            return self.power(fw, down, time);
        }
        // As if never pressed. With Home it isn't typing but a chord, or a wrong one.
        if down && !self.is_down(HOME_CODE) && fw.keyboard_off(code) {
            return;
        }
        let asleep = down && {
            let (asleep, view_changed) = fw.key_down();
            self.view_changed |= view_changed;
            asleep
        };
        if self.scan_down[scan] == down {
            return;
        }
        self.scan_down[scan] = down;
        if !down {
            self.blocked &= self.scan_down.contains(&true);
            self.chord_done(fw, time);
            if code == HOME_CODE {
                self.block(fw); // the rest of its chord
            }
            // Otherwise the host never saw the press, or already saw it released.
            let sent = std::mem::take(&mut self.sent[scan]);
            if sent != 0 {
                fw.release(sent);
            }
            return;
        }
        // With the cells off a key wakes them at most, and while pairing it only stops that.
        let stopped = fw.stop_pairing();
        if self.power.is_some() || self.blocked || !self.allowed(code, time) {
            self.block(fw);
        } else {
            // Not for our own keys and chords: they may leave the slot.
            if !ours(code) && self.chord.is_none() {
                fw.call_host();
            }
            if asleep || stopped {
                // Home held alone is still the exit.
                let exit = self.chord.take().filter(|c| matches!(c.held, Some((Action::Ask(Held::Exit), _))));
                self.block(fw);
                self.chord = exit.map(|c| Chord { released: None, ..c });
            }
        }
        if code == 0 && !std::mem::replace(&mut self.reported[scan], true) {
            say!("unmapped scan code {scan}");
        }
        if code == VOLUME_DOWN_CODE && scan < KEYPAD_SCANS {
            say!("button volume down"); // the others are logged where they are read
        }
        if code == 0 || ours(code) || self.blocked || self.chord.is_some() {
            return;
        }
        let code = with_fn(code).filter(|_| self.is_down(FN_CODE)).unwrap_or(code);
        match fw.press(code) {
            Press::ToHost => {
                self.sent[scan] = code;
                return;
            }
            Press::Taken(view_changed) => self.view_changed |= view_changed,
            Press::Switch(switch) => fw.switch(switch),
        }
        // The firmware used it: what comes along with it isn't for the host either.
        self.block(fw);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROUTING: usize = 1;
    const DOT1: usize = 2;
    const SPACE: usize = 3;
    const COMMAND1: usize = 4;
    const HOME: usize = 5;
    const VOLUME_DOWN: usize = 6;
    const SPACE2: usize = 7;
    const COMMAND2: usize = 8;
    const COMMAND6: usize = 9;
    const FN: usize = 10;
    const DIGIT1: usize = 11;
    const DIGIT6: usize = 12;
    const BACKSPACE: usize = 13;
    const ENTER: usize = 18;
    const CTRL: usize = 14;
    const LEFT: usize = 15;
    const UP: usize = 16;
    const RIGHT_CTRL: usize = 17;
    const CTRL_CODE: u8 = 0xe0;
    const LEFT_CODE: u8 = KEYBOARD + 0x50;
    const UP_CODE: u8 = KEYBOARD + 0x52;
    const HOME_KEY_CODE: u8 = KEYBOARD + 0x4a;
    const PAGE_UP_CODE: u8 = KEYBOARD + 0x4b;
    const APPLICATION_CODE: u8 = KEYBOARD + 0x65;
    const VOLUME_UP: usize = KEYPAD_SCANS;
    const POWER: usize = KEYPAD_SCANS + 1;

    /// Records what the keys asked for; keys pressed go to the host.
    #[derive(Default)]
    struct Fake {
        calls: u32,
        asleep: bool,
        back_at: f64,  // the end of the last deep sleep
        pairing: bool,
        keyboard_off: bool,
        usb: (bool, bool), // what `usb_connected` says
        takes: bool, // as with a message or the status line on the cells
        host: Vec<u8>, // keys the host has down
        saw: Vec<u8>,  // every key it saw go down
        did: Vec<String>,
    }

    impl Firmware for Fake {
        fn key_down(&mut self) -> (bool, bool) {
            (std::mem::take(&mut self.asleep), false)
        }
        fn call_host(&mut self) {
            self.calls += 1;
        }
        fn power_key_down(&mut self, time: f64) -> (bool, bool, f64) {
            (std::mem::take(&mut self.asleep), false, time.max(self.back_at))
        }
        fn cells_off(&mut self) {
            self.did.push("cells off".into());
        }
        fn stop_pairing(&mut self) -> bool {
            std::mem::take(&mut self.pairing)
        }
        fn release_host_keys(&mut self, always: bool) {
            if always || !self.host.is_empty() {
                self.host.clear();
                self.did.push("release all".into());
            }
        }
        fn home(&mut self) {
            self.did.push("home".into());
        }
        fn show_host(&mut self) {
            self.did.push("show host".into());
        }
        fn select(&mut self, target: Target, settle: bool) {
            self.did.push(format!("select {} {settle}", target.name()));
        }
        fn step(&mut self, up: bool) -> Target {
            if up { Target::Usb } else { Target::Slot(4) }
        }
        fn usb_connected(&mut self, _: bool) -> (bool, bool) {
            self.usb
        }
        fn pair(&mut self, slot: usize) {
            self.did.push(format!("pair {slot}"));
        }
        fn empty_slot(&mut self) {
            self.did.push("empty".into());
        }
        fn set_bluetooth(&mut self, on: bool) {
            self.did.push(format!("bluetooth {on}"));
        }
        fn set_sound(&mut self, on: bool) {
            self.did.push(format!("sound {on}"));
        }
        fn toggle_perkins(&mut self) {
            self.did.push("perkins".into());
        }
        fn toggle_dst(&mut self) {}
        fn switch(&mut self, _: Switch) {}
        fn keyboard_off(&mut self, code: u8) -> bool {
            self.keyboard_off && (DOTS.contains(&code) || code == SPACE_CODE)
        }
        fn press(&mut self, code: u8) -> Press {
            if self.takes {
                return Press::Taken(false);
            }
            self.host.push(code);
            self.saw.push(code);
            Press::ToHost
        }
        fn release(&mut self, code: u8) {
            let at = self.host.iter().position(|&c| c == code).expect("released, but not down");
            self.host.remove(at);
        }
    }

    fn keys() -> Keys {
        let mut k = Keys::default();
        (k.map[ROUTING], k.map[DOT1], k.map[SPACE]) = (*ROUTING_KEYS.start(), *DOTS.start(), SPACE_CODE);
        (k.map[COMMAND1], k.map[HOME], k.map[VOLUME_UP]) = (*COMMAND_KEYS.start(), HOME_CODE, VOLUME_UP_CODE);
        (k.map[VOLUME_DOWN], k.map[SPACE2], k.map[POWER]) = (VOLUME_DOWN_CODE, SPACE_CODE, POWER_CODE);
        (k.map[COMMAND2], k.map[COMMAND6]) = (COMMAND_KEYS.start() + 1, *COMMAND_KEYS.end());
        (k.map[FN], k.map[DIGIT1], k.map[DIGIT6], k.map[BACKSPACE], k.map[ENTER]) = (FN_CODE, DIGIT1_CODE, DIGIT1_CODE + 5, BACKSPACE_CODE, ENTER_CODE);
        (k.map[CTRL], k.map[LEFT], k.map[UP], k.map[RIGHT_CTRL]) = (CTRL_CODE, LEFT_CODE, UP_CODE, RIGHT_CTRL_CODE);
        k
    }

    fn key(k: &mut Keys, fw: &mut Fake, scan: usize, down: bool, time: f64) {
        k.handle_scan(fw, scan, down, time);
    }

    fn any_down(k: &Keys) -> bool {
        k.scan_down.contains(&true) || k.power.is_some()
    }

    #[test]
    fn thumb_keys_go_both_ways() {
        assert_eq!([16, 17, 18, 19, 20, 21].map(thumb_forward), [None, Some(false), Some(false), Some(true), Some(true), None]);
    }

    #[test]
    fn a_key_that_wakes_the_cells_takes_its_chord_with_it() {
        let (mut k, mut fw) = (keys(), Fake { asleep: true, ..Fake::default() });
        key(&mut k, &mut fw, ROUTING, true, 0.0);
        key(&mut k, &mut fw, DOT1, true, 0.1);
        key(&mut k, &mut fw, ROUTING, false, 0.2);
        // Still part of the chord while another of its keys is down.
        key(&mut k, &mut fw, ROUTING, true, 0.3);
        assert!(fw.host.is_empty());
        key(&mut k, &mut fw, ROUTING, false, 0.4);
        key(&mut k, &mut fw, DOT1, false, 0.5);
        key(&mut k, &mut fw, ROUTING, true, 0.6);
        assert_eq!(fw.host, [80]);
    }

    /// All pressed in this order and released in the same: what came of it, and what the host
    /// saw go down.
    fn chord(scans: &[usize]) -> (Vec<String>, Vec<u8>) {
        let (mut k, mut fw) = (keys(), Fake::default());
        for (i, &s) in scans.iter().enumerate() {
            key(&mut k, &mut fw, s, true, 0.1 * i as f64);
        }
        for &s in scans {
            key(&mut k, &mut fw, s, false, 0.6);
        }
        assert!(fw.host.is_empty() && !any_down(&k) && !k.blocked, "{scans:?}");
        (fw.did, fw.saw)
    }

    #[test]
    fn a_chord_is_exactly_its_keys() {
        for (scans, does) in [
            (&[HOME][..], "home"),
            (&[HOME, COMMAND1], "select bt1 false"),
            (&[HOME, SPACE], "perkins"),
            (&[HOME, COMMAND6], "select usb false"),
            (&[HOME, VOLUME_DOWN], "bluetooth false"),
            (&[VOLUME_DOWN, HOME], "bluetooth false"),
            (&[HOME, VOLUME_UP], "bluetooth true"),
            (&[VOLUME_UP, HOME], "bluetooth true"),
            (&[VOLUME_UP], "select usb true"),
        ] {
            assert_eq!(chord(scans), (vec![does.into()], vec![]), "{scans:?}");
            // Any other key makes it nothing. Only one that comes first reaches the host.
            for at in 0..=scans.len() {
                let mut more = scans.to_vec();
                more.insert(at, ROUTING);
                let expected = if at == 0 { (vec!["release all".into()], vec![80]) } else { (vec![], vec![]) };
                assert_eq!(chord(&more), expected, "{more:?}");
            }
        }
        for scans in [&[HOME, COMMAND1, COMMAND2][..], &[HOME, VOLUME_UP, VOLUME_DOWN], &[HOME, COMMAND1, SPACE], &[HOME, SPACE, SPACE2], &[VOLUME_UP, VOLUME_DOWN], &[FN], &[HOME, DIGIT1], &[HOME, FN]] {
            assert_eq!(chord(scans), (vec![], vec![]), "{scans:?}");
        }
        assert_eq!(chord(&[COMMAND1, HOME]), (vec!["release all".into()], vec![*COMMAND_KEYS.start()]));
        assert_eq!(chord(&[ROUTING, DOT1]), (vec![], vec![80, 2]));
    }

    #[test]
    fn dots_with_home_choose_like_the_command_keys_also_with_the_keyboard_off() {
        for (dot, does) in [(1, "select bt1 false"), (5, "select bt5 false"), (6, "select usb false"), (7, ""), (8, "")] {
            let (mut k, mut fw) = (keys(), Fake { keyboard_off: true, ..Fake::default() });
            k.map[DOT1] = DOTS.start() + dot - 1;
            for (scan, down) in [(HOME, true), (DOT1, true), (DOT1, false), (HOME, false)] {
                key(&mut k, &mut fw, scan, down, 0.0);
            }
            assert_eq!((fw.did.concat().as_str(), fw.saw.len()), (does, 0), "dot {dot}");
        }
    }

    #[test]
    fn fn_with_a_key_pressed_or_held() {
        assert_eq!(chord(&[FN, DIGIT1]), (vec!["select bt1 false".into()], vec![]));
        assert_eq!(chord(&[FN, DIGIT6]), (vec!["select usb false".into()], vec![]));
        assert_eq!(chord(&[FN, BACKSPACE]), (vec!["bluetooth true".into()], vec![]));
        assert_eq!(chord(&[FN, ENTER]), (vec!["bluetooth false".into()], vec![]));
        for (scan, asked, does) in [(BACKSPACE, Some(Held::Upgrade), ""), (ENTER, Some(Held::Stick), ""), (DIGIT1, None, "pair 0"), (DIGIT6, None, "empty")] {
            let (mut k, mut fw) = (keys(), Fake::default());
            key(&mut k, &mut fw, FN, true, 0.0);
            key(&mut k, &mut fw, scan, true, 1.0);
            assert_eq!(k.held(&mut fw, 2.9), None);
            assert_eq!(k.held(&mut fw, 3.0), asked);
            key(&mut k, &mut fw, scan, false, 3.1);
            key(&mut k, &mut fw, FN, false, 3.2);
            assert_eq!((fw.did.concat().as_str(), k.held(&mut fw, 9.0), fw.saw.len()), (does, None, 0));
        }
    }

    #[test]
    fn keys_that_change_with_fn() {
        // Left, right, up, down: Home, End, Page Up, Page Down. F9 to F12: Insert, Print Screen,
        // Scroll Lock, Pause. Right Ctrl: Application. F1 to F3: mute, volume down and up.
        let pairs = [(0x50, 0x4a), (0x4f, 0x4d), (0x52, 0x4b), (0x51, 0x4e), (0x42, 0x49), (0x43, 0x46), (0x44, 0x47), (0x45, 0x48)]
            .map(|(key, other)| (KEYBOARD + key, KEYBOARD + other));
        let others = [(0xe4, KEYBOARD + 0x65), (KEYBOARD + 0x3a, 248), (KEYBOARD + 0x3b, 249), (KEYBOARD + 0x3c, 250)];
        for code in 0..=255 {
            let expected = pairs.iter().chain(&others).find(|(key, _)| code == *key).map(|(_, other)| *other);
            assert_eq!(with_fn(code), expected, "{code}");
        }
        for (scans, saw) in [
            (&[LEFT][..], &[LEFT_CODE][..]),
            (&[FN, LEFT], &[HOME_KEY_CODE]),
            (&[LEFT, FN], &[LEFT_CODE]),
            (&[FN, CTRL, LEFT], &[CTRL_CODE, HOME_KEY_CODE]),
            (&[CTRL, FN, LEFT], &[CTRL_CODE, HOME_KEY_CODE]),
            (&[RIGHT_CTRL], &[RIGHT_CTRL_CODE]),
            (&[FN, RIGHT_CTRL], &[APPLICATION_CODE]),
            (&[RIGHT_CTRL, FN, LEFT], &[RIGHT_CTRL_CODE, HOME_KEY_CODE]),
            (&[FN, LEFT, UP], &[HOME_KEY_CODE, PAGE_UP_CODE]),
            (&[FN, DOT1, LEFT], &[2, HOME_KEY_CODE]),
            (&[FN, LEFT, DIGIT1], &[HOME_KEY_CODE, DIGIT1_CODE]),
            (&[CTRL, FN, DIGIT1], &[CTRL_CODE, DIGIT1_CODE]),
            (&[DIGIT1, FN], &[DIGIT1_CODE]),
            (&[FN, DIGIT1, LEFT], &[HOME_KEY_CODE]), // no longer a slot, but the 1 had not been sent
            (&[HOME, FN, LEFT], &[]),
        ] {
            assert_eq!(chord(scans), (vec![], saw.to_vec()), "{scans:?}");
        }
    }

    /// The scan codes are those of the table in hardware.md.
    #[test]
    fn the_mantis_key_map_has_what_goes_with_fn() {
        let (map, n) = crate::hid::parse_keymap(include_str!("../device/keymap-qt40.txt"));
        // Each scan code once, and no two keys the same.
        assert_eq!((n, map[1..=122].contains(&0)), (122, false));
        assert_eq!(map[1..=122].iter().collect::<std::collections::BTreeSet<_>>().len(), 122);
        let keyboard = KEYBOARD + 0x04..=KEYBOARD + 0x65; // what the descriptor allows
        assert!(map[41..=118].iter().all(|c| keyboard.contains(c) || MODIFIERS.contains(c) || *c == FN_CODE));
        // Q, A, Z, Enter, Space, left and right Shift, left Ctrl.
        assert_eq!([70, 84, 97, 95, 112].map(|s| map[s] - KEYBOARD), [0x14, 0x04, 0x1d, 0x28, 0x2c]);
        assert_eq!([96, 107, 108].map(|s| map[s]), [0xe1, 0xe5, 0xe0]);
        assert_eq!((map[109], map[68], map[95]), (FN_CODE, BACKSPACE_CODE, ENTER_CODE));
        assert_eq!([56, 57, 58, 59, 60, 61].map(|s| target(FN_CODE, map[s])), [0, 1, 2, 3, 4, 5].map(Target::nth));
        // Left, up, down, right.
        assert_eq!([115, 116, 117, 118].map(|s| with_fn(map[s])), [0x4a, 0x4b, 0x4e, 0x4d].map(|usage| Some(KEYBOARD + usage)));
        // F1 to F3.
        assert!([42, 43, 44].into_iter().filter_map(|s| with_fn(map[s])).eq(MEDIA));
        // F9 to F12, right Ctrl.
        assert_eq!([50, 51, 52, 53, 114].map(|s| with_fn(map[s])), [0x49, 0x46, 0x47, 0x48, 0x65].map(|usage| Some(KEYBOARD + usage)));
    }

    #[test]
    fn an_arrow_stays_what_it_was_when_fn_comes_or_goes() {
        let (mut k, mut fw) = (keys(), Fake::default());
        for (scan, down, host) in [
            (CTRL, true, &[CTRL_CODE][..]),
            (FN, true, &[CTRL_CODE]),
            (LEFT, true, &[CTRL_CODE, HOME_KEY_CODE]),
            (FN, false, &[CTRL_CODE, HOME_KEY_CODE]),
            (LEFT, false, &[CTRL_CODE]),
            (LEFT, true, &[CTRL_CODE, LEFT_CODE]),
            (FN, true, &[CTRL_CODE, LEFT_CODE]),
            (LEFT, false, &[CTRL_CODE]),
            (LEFT, true, &[CTRL_CODE, HOME_KEY_CODE]),
            (CTRL, false, &[HOME_KEY_CODE]),
            (LEFT, false, &[]),
            (FN, false, &[]),
        ] {
            key(&mut k, &mut fw, scan, down, 0.0);
            assert_eq!(fw.host, host, "{scan} {down}");
        }
        assert!(fw.did.is_empty() && !any_down(&k));
    }

    /// Every order of six presses and releases: the host has exactly the keys that are down, an
    /// arrow that came with Fn as its other key. All but the 1 of Fn+1.
    #[test]
    fn fn_changes_nothing_else() {
        const ALL: [usize; 6] = [FN, CTRL, LEFT, UP, DIGIT1, DOT1];
        for n in 0..ALL.len().pow(6) {
            let (mut k, mut fw) = (keys(), Fake::default());
            let (mut held, mut host) = (Vec::<usize>::new(), Vec::<(usize, u8)>::new());
            let steps = (0..6).map(|i| ALL[n / ALL.len().pow(i) % ALL.len()]);
            for scan in steps {
                let down = !held.contains(&scan);
                if down {
                    match scan {
                        FN => {}
                        DIGIT1 if held == [FN] => {}
                        LEFT if held.contains(&FN) => host.push((scan, HOME_KEY_CODE)),
                        UP if held.contains(&FN) => host.push((scan, PAGE_UP_CODE)),
                        _ => host.push((scan, k.map[scan])),
                    }
                    held.push(scan);
                } else {
                    held.retain(|&h| h != scan);
                    host.retain(|&(h, _)| h != scan);
                }
                key(&mut k, &mut fw, scan, down, 0.0);
                assert_eq!(fw.host, host.iter().map(|&(_, code)| code).collect::<Vec<_>>(), "{n}");
            }
        }
    }

    #[test]
    fn a_firmware_key_releases_the_hosts_keys_and_nothing_works_until_all_are_up() {
        for ours in [HOME, POWER] {
            let (mut k, mut fw) = (keys(), Fake::default());
            key(&mut k, &mut fw, ROUTING, true, 0.0);
            key(&mut k, &mut fw, DOT1, true, 0.1);
            assert_eq!(fw.host, [80, 2]);
            key(&mut k, &mut fw, ours, true, 0.2);
            assert!(fw.host.is_empty());
            key(&mut k, &mut fw, ours, false, 0.3);
            fw.did.retain(|d| d != "cells off"); // what power does
            key(&mut k, &mut fw, ROUTING, false, 0.4);
            key(&mut k, &mut fw, ROUTING, true, 0.5);
            key(&mut k, &mut fw, HOME, true, 0.6);
            key(&mut k, &mut fw, HOME, false, 0.7);
            key(&mut k, &mut fw, DOT1, false, 0.8);
            key(&mut k, &mut fw, ROUTING, false, 0.9);
            assert_eq!((&fw.did[..], &fw.saw[..]), (&["release all".to_string()][..], &[80, 2][..]));
            key(&mut k, &mut fw, ROUTING, true, 1.0);
            assert_eq!(fw.host, [80]);
        }
        // Keys pressed while power is down are nothing either.
        let (mut k, mut fw) = (keys(), Fake::default());
        key(&mut k, &mut fw, POWER, true, 0.0);
        key(&mut k, &mut fw, HOME, true, 0.1);
        key(&mut k, &mut fw, POWER, false, 0.2);
        key(&mut k, &mut fw, HOME, false, 0.3);
        assert_eq!(fw.did, ["cells off"]);
    }

    /// Every order of five presses and releases, power among them, against the rules: the host
    /// has exactly the keys that are down, none once a key of ours is. The first release after
    /// exactly a chord does what that is for, once. After a wrong combination, a chord with a
    /// key left down, or a key that woke the cells or stopped a pairing, nothing happens until
    /// all are up.
    #[test]
    fn every_order_keeps_to_the_rules() {
        const ALL: [usize; 10] = [ROUTING, DOT1, SPACE, SPACE2, COMMAND1, COMMAND2, HOME, VOLUME_UP, VOLUME_DOWN, POWER];
        let ours = |s: &usize| matches!(*s, HOME | VOLUME_UP | VOLUME_DOWN | POWER);
        let volume = |s: usize| matches!(s, VOLUME_UP | VOLUME_DOWN);
        let does = |held: &[usize]| match held {
            [HOME] => Some("home"),
            [VOLUME_UP] => Some("select usb true"),
            [VOLUME_DOWN] => Some("select bt5 true"),
            [HOME, COMMAND1 | DOT1] => Some("select bt1 false"),
            [HOME, COMMAND2] => Some("select bt2 false"),
            [HOME, SPACE | SPACE2] => Some("perkins"),
            [HOME, VOLUME_UP] | [VOLUME_UP, HOME] => Some("bluetooth true"),
            [HOME, VOLUME_DOWN] | [VOLUME_DOWN, HOME] => Some("bluetooth false"),
            _ => None,
        };
        let orders = [(5, false, false), (4, true, false), (4, false, true)];
        for (count, asleep, pairing, n) in orders.into_iter().flat_map(|(c, a, p)| (0..ALL.len().pow(c)).map(move |n| (c, a, p, n))) {
            let (mut k, mut fw) = (keys(), Fake { asleep, pairing, ..Fake::default() });
            let mut steps: Vec<usize> = (0..count).map(|i| ALL[n / ALL.len().pow(i) % ALL.len()]).collect();
            let (mut held, mut blocked, mut pressed, mut at) = (Vec::<usize>::new(), false, false, 0);
            while at < steps.len() {
                let s = steps[at];
                let down = !held.contains(&s);
                let expected = if !down && pressed && !blocked { does(&held) } else { None };
                pressed = down;
                if down {
                    held.push(s);
                    blocked |= held.iter().any(ours)
                        && !match held[..] {
                            [one] => one != POWER,
                            [HOME, two] => two != ROUTING && two != POWER,
                            [one, HOME] => volume(one),
                            _ => false,
                        };
                    blocked |= at == 0 && (asleep || pairing);
                } else {
                    held.retain(|&h| h != s);
                    blocked |= s == HOME;
                }
                key(&mut k, &mut fw, s, down, 0.01 * at as f64);
                let host: Vec<u8> = if blocked || held.iter().any(ours) { vec![] } else { held.iter().map(|&h| k.map[h]).collect() };
                let sorted = |mut v: Vec<u8>| { v.sort(); v };
                assert_eq!(sorted(fw.host.clone()), sorted(host), "{:?}", &steps[..=at]);
                fw.did.retain(|d| d != "release all" && d != "cells off");
                assert_eq!(std::mem::take(&mut fw.did), Vec::from_iter(expected), "{:?}", &steps[..=at]);
                blocked &= !held.is_empty();
                at += 1;
                if at == steps.len() {
                    steps.extend(held.first()); // until all are up
                }
            }
            assert!(!any_down(&k) && k.chord.is_none() && !k.blocked, "{steps:?}");
        }
    }

    #[test]
    fn a_key_the_host_does_not_get_calls_no_device() {
        for first in [HOME, VOLUME_UP, VOLUME_DOWN] {
            let (mut k, mut fw) = (keys(), Fake::default());
            key(&mut k, &mut fw, first, true, 0.0);
            key(&mut k, &mut fw, ROUTING, true, 0.1);
            key(&mut k, &mut fw, first, false, 0.2);
            key(&mut k, &mut fw, DOT1, true, 0.3);
            assert_eq!(fw.calls, 0);
            key(&mut k, &mut fw, ROUTING, false, 0.4);
            key(&mut k, &mut fw, DOT1, false, 0.5);
            key(&mut k, &mut fw, ROUTING, true, 0.6);
            assert_eq!(fw.calls, 1);
        }
    }

    #[test]
    fn with_fn_only_our_own_chords_call_no_device() {
        for (scan, calls) in [(LEFT, 1), (DOT1, 1), (DIGIT1, 0), (DIGIT6, 0), (BACKSPACE, 0)] {
            let (mut k, mut fw) = (keys(), Fake::default());
            key(&mut k, &mut fw, FN, true, 0.0);
            key(&mut k, &mut fw, scan, true, 0.1);
            assert_eq!(fw.calls, calls, "{scan}");
        }
    }

    #[test]
    fn a_key_that_wakes_the_cells_calls_the_device() {
        let (mut k, mut fw) = (keys(), Fake { asleep: true, ..Fake::default() });
        key(&mut k, &mut fw, ROUTING, true, 0.0);
        assert_eq!((fw.calls, fw.host.len()), (1, 0));
    }

    #[test]
    fn with_the_keyboard_off_its_keys_are_as_if_never_pressed() {
        let (mut k, mut fw) = (keys(), Fake { keyboard_off: true, ..Fake::default() });
        key(&mut k, &mut fw, DOT1, true, 0.0);
        fw.pairing = true;
        key(&mut k, &mut fw, SPACE, true, 0.1);
        assert!(!any_down(&k) && fw.calls == 0 && std::mem::take(&mut fw.pairing));
        key(&mut k, &mut fw, COMMAND1, true, 0.2);
        assert_eq!(fw.host, [*COMMAND_KEYS.start()]);
        key(&mut k, &mut fw, COMMAND1, false, 0.3);
        key(&mut k, &mut fw, HOME, true, 0.4);
        key(&mut k, &mut fw, HOME, false, 0.5);
        assert_eq!(fw.did, ["home"]);
        key(&mut k, &mut fw, SPACE, false, 0.6);
        key(&mut k, &mut fw, HOME, true, 1.0);
        key(&mut k, &mut fw, SPACE, true, 1.1);
        key(&mut k, &mut fw, SPACE, false, 1.2);
        key(&mut k, &mut fw, HOME, false, 1.3);
        assert_eq!(fw.did, ["home", "perkins"]);
        // After Home they all count, so this is no chord.
        key(&mut k, &mut fw, HOME, true, 1.4);
        key(&mut k, &mut fw, COMMAND1, true, 1.5);
        key(&mut k, &mut fw, DOT1, true, 1.6);
        for scan in [HOME, COMMAND1, DOT1] {
            key(&mut k, &mut fw, scan, false, 1.7);
        }
        assert_eq!(fw.did.len(), 2);
        // One that was down when the keyboard went off still comes up.
        (k, fw) = (keys(), Fake::default());
        key(&mut k, &mut fw, DOT1, true, 2.0);
        fw.keyboard_off = true;
        key(&mut k, &mut fw, DOT1, false, 2.1);
        assert!(fw.host.is_empty() && !any_down(&k));
    }

    #[test]
    fn keys_along_with_one_the_firmware_used_are_not_for_the_host() {
        let (mut k, mut fw) = (keys(), Fake { takes: true, ..Fake::default() });
        key(&mut k, &mut fw, ROUTING, true, 0.0);
        fw.takes = false; // the message goes
        key(&mut k, &mut fw, DOT1, true, 0.1);
        key(&mut k, &mut fw, ROUTING, false, 0.2);
        key(&mut k, &mut fw, ROUTING, true, 0.3);
        assert!(fw.saw.is_empty());
        key(&mut k, &mut fw, ROUTING, false, 0.4);
        key(&mut k, &mut fw, DOT1, false, 0.5);
        key(&mut k, &mut fw, ROUTING, true, 0.6);
        assert_eq!(fw.host, [80]);
        fw.takes = true; // one comes
        key(&mut k, &mut fw, DOT1, true, 0.7);
        assert!(fw.host.is_empty());
    }

    #[test]
    fn another_key_ends_a_held_chord() {
        for second in [COMMAND1, VOLUME_DOWN, VOLUME_UP] {
            let (mut k, mut fw) = (keys(), Fake::default());
            key(&mut k, &mut fw, HOME, true, 0.0);
            key(&mut k, &mut fw, second, true, 0.1);
            key(&mut k, &mut fw, ROUTING, true, 1.0);
            assert_eq!(k.held(&mut fw, 10.0), None);
            assert!(fw.did.is_empty());
        }
    }

    #[test]
    fn home_held_alone_is_the_exit() {
        // Also when it wakes the cells or stops a pairing.
        for (asleep, pairing) in [(false, false), (true, false), (false, true)] {
            let (mut k, mut fw) = (keys(), Fake { asleep, pairing, ..Fake::default() });
            key(&mut k, &mut fw, HOME, true, 5.0);
            assert_eq!(k.held(&mut fw, 4.9 + EXIT_HOLD), None);
            assert_eq!(k.held(&mut fw, 5.0 + EXIT_HOLD), Some(Held::Exit));
            assert_eq!(k.held(&mut fw, 5.1 + EXIT_HOLD), None, "once");
            key(&mut k, &mut fw, HOME, false, 9.0);
            assert!(fw.did.is_empty(), "{:?}", fw.did);
        }
        // Not with another key, whichever came first, nor once that is up again.
        for other in [ROUTING, COMMAND1, VOLUME_UP, POWER] {
            for (first, second) in [(HOME, other), (other, HOME)] {
                let (mut k, mut fw) = (keys(), Fake::default());
                key(&mut k, &mut fw, first, true, 5.0);
                key(&mut k, &mut fw, second, true, 5.1);
                key(&mut k, &mut fw, other, false, 5.2);
                assert_eq!(k.held(&mut fw, 10.0), None);
            }
        }
    }

    #[test]
    fn power_is_short_for_the_cells_and_held_always_switches_off() {
        let (mut k, mut fw) = (keys(), Fake::default());
        key(&mut k, &mut fw, POWER, true, 0.0);
        key(&mut k, &mut fw, POWER, false, HOLD - 0.1);
        assert_eq!(std::mem::take(&mut fw.did), ["cells off"]);
        // One that wakes the cells or stops a pairing does only that.
        (fw.asleep, fw.pairing) = (true, true);
        for _ in 0..2 {
            key(&mut k, &mut fw, POWER, true, 2.0);
            key(&mut k, &mut fw, POWER, false, 2.1);
            fw.pairing = true;
        }
        assert!(fw.did.is_empty());
        // Held, and let go before the main loop asked.
        key(&mut k, &mut fw, POWER, true, 2.5);
        key(&mut k, &mut fw, POWER, false, 2.5 + HOLD);
        assert_eq!(k.held(&mut fw, 2.6 + HOLD), Some(Held::PowerOff));
        assert!(fw.did.is_empty());
        // Also when it wakes the cells, along with a stuck key, and after keypad events were lost.
        fw.asleep = true;
        key(&mut k, &mut fw, ROUTING, true, 3.0);
        key(&mut k, &mut fw, POWER, true, 4.0);
        key(&mut k, &mut fw, HOME, true, 4.1);
        k.release_all(&mut fw);
        assert_eq!(k.held(&mut fw, 3.9 + HOLD), None);
        assert_eq!(k.held(&mut fw, 4.0 + HOLD), Some(Held::PowerOff));
    }

    #[test]
    fn a_short_press_that_ends_deep_sleep_does_not_switch_off() {
        // Slept from 480 to 1000: the press has the time from before, its release the new one.
        let (mut k, mut fw) = (keys(), Fake { back_at: 1000.0, asleep: true, ..Fake::default() });
        key(&mut k, &mut fw, POWER, true, 480.0);
        assert_eq!(k.held(&mut fw, 1000.1), None);
        key(&mut k, &mut fw, POWER, false, 1000.2);
        assert_eq!(k.held(&mut fw, 1000.3), None);
        // Held on, it still does.
        fw.asleep = true;
        key(&mut k, &mut fw, POWER, true, 480.0);
        assert_eq!(k.held(&mut fw, 1000.0 + HOLD), Some(Held::PowerOff));
        assert!(fw.did.is_empty());
    }

    #[test]
    fn released_before_its_hold_is_short_and_without_one_always() {
        for (scans, time, does) in [
            (&[HOME][..], EXIT_HOLD - 0.1, "home"),
            (&[HOME, COMMAND1], HOLD - 0.1, "select bt1 false"),
            (&[HOME, VOLUME_DOWN], HOLD - 0.1, "bluetooth false"),
            (&[HOME, VOLUME_UP], HOLD - 0.1, "bluetooth true"),
            (&[HOME, COMMAND6], HOLD - 0.1, "select usb false"),
            (&[HOME, SPACE], 9.0, "perkins"),
            (&[VOLUME_UP], HOLD - 0.1, "select usb true"),
        ] {
            let (mut k, mut fw) = (keys(), Fake::default());
            scans.iter().for_each(|&s| key(&mut k, &mut fw, s, true, 0.0));
            assert_eq!(k.held(&mut fw, time), None);
            assert!(fw.did.is_empty(), "{scans:?}");
            scans.iter().for_each(|&s| key(&mut k, &mut fw, s, false, time));
            assert_eq!(fw.did, [does], "{scans:?}");
        }
    }

    #[test]
    fn a_hold_let_go_before_the_main_loop_looked_still_counts() {
        for (scans, hold, does, asks) in [
            (&[HOME, COMMAND1][..], HOLD, "pair 0", None),
            (&[HOME, COMMAND6], HOLD, "empty", None),
            (&[VOLUME_UP], HOLD, "sound true", None),
            (&[HOME, VOLUME_UP], HOLD, "", Some(Held::Upgrade)),
            (&[HOME, VOLUME_DOWN], HOLD, "", Some(Held::Stick)),
            (&[HOME], EXIT_HOLD, "", Some(Held::Exit)),
        ] {
            let (mut k, mut fw) = (keys(), Fake::default());
            scans.iter().for_each(|&s| key(&mut k, &mut fw, s, true, 1.0));
            scans.iter().for_each(|&s| key(&mut k, &mut fw, s, false, 1.0 + hold));
            assert_eq!((fw.did.concat().as_str(), k.held(&mut fw, 9.0), k.held(&mut fw, 9.0)), (does, asks, None), "{scans:?}");
        }
    }

    #[test]
    fn keys_that_wake_or_stop_pairing_start_no_hold_but_the_exit() {
        for (asleep, pairing) in [(true, false), (false, true)] {
            for scans in [&[VOLUME_UP][..], &[VOLUME_DOWN], &[HOME, COMMAND1], &[HOME, COMMAND6], &[HOME, VOLUME_UP], &[HOME, VOLUME_DOWN], &[FN, DIGIT1], &[FN, BACKSPACE], &[FN, ENTER]] {
                let (mut k, mut fw) = (keys(), Fake { asleep, pairing, ..Fake::default() });
                scans.iter().for_each(|&s| key(&mut k, &mut fw, s, true, 1.0));
                assert_eq!(k.held(&mut fw, 60.0), None, "{scans:?}");
                scans.iter().for_each(|&s| key(&mut k, &mut fw, s, false, 61.0));
                assert!(fw.did.is_empty() && fw.saw.is_empty(), "{scans:?}");
            }
        }
    }

    #[test]
    fn lost_buttons_leave_the_keypads_keys_alone() {
        let (mut k, mut fw) = (keys(), Fake::default());
        key(&mut k, &mut fw, DOT1, true, 0.0);
        k.forget_buttons();
        assert_eq!((&fw.host[..], fw.did.len()), (&[2][..], 0));
        key(&mut k, &mut fw, DOT1, false, 0.1);
        assert!(fw.host.is_empty());
        // Volume took the dot from the host: it stays blocked until it is up.
        key(&mut k, &mut fw, DOT1, true, 1.0);
        key(&mut k, &mut fw, VOLUME_UP, true, 1.1);
        k.forget_buttons();
        key(&mut k, &mut fw, ROUTING, true, 1.2);
        assert!(fw.host.is_empty());
        key(&mut k, &mut fw, ROUTING, false, 1.3);
        key(&mut k, &mut fw, DOT1, false, 1.4);
        key(&mut k, &mut fw, DOT1, true, 1.5);
        assert_eq!(fw.host, [2]);
        key(&mut k, &mut fw, DOT1, false, 1.6);
        // Nor does it end a chord of the keypad.
        key(&mut k, &mut fw, HOME, true, 2.0);
        key(&mut k, &mut fw, COMMAND1, true, 2.0);
        fw.did.clear();
        k.forget_buttons();
        k.held(&mut fw, 2.0 + HOLD);
        assert_eq!(fw.did, ["pair 0"]);
    }

    #[test]
    fn a_key_whose_release_got_lost_comes_loose_when_pressed_again() {
        let (mut k, mut fw) = (keys(), Fake::default());
        key(&mut k, &mut fw, ROUTING, true, 0.0);
        key(&mut k, &mut fw, HOME, true, 5.0);
        key(&mut k, &mut fw, HOME, false, 5.1);
        assert_eq!(fw.did, ["release all"]);
        key(&mut k, &mut fw, ROUTING, true, 6.0);
        key(&mut k, &mut fw, ROUTING, false, 6.1);
        key(&mut k, &mut fw, HOME, true, 7.0);
        key(&mut k, &mut fw, HOME, false, 7.1);
        assert_eq!(fw.did, ["release all", "home"]);
    }

    #[test]
    fn due_when_a_hold_is_long_enough() {
        for (scans, hold) in [(&[HOME][..], EXIT_HOLD), (&[HOME, COMMAND1], HOLD), (&[POWER], HOLD)] {
            let (mut k, mut fw) = (keys(), Fake::default());
            assert_eq!(k.due(), f64::INFINITY);
            scans.iter().for_each(|&s| key(&mut k, &mut fw, s, true, 1.0));
            assert_eq!(k.due(), 1.0 + hold, "{scans:?}");
            k.held(&mut fw, 1.0 + hold);
            assert_eq!(k.due(), f64::INFINITY, "{scans:?}: once");
        }
        // Nothing to wait for, so a stuck key keeps nothing awake.
        for scans in [&[ROUTING][..], &[HOME, SPACE], &[HOME, COMMAND1, ROUTING]] {
            let (mut k, mut fw) = (keys(), Fake::default());
            scans.iter().for_each(|&s| key(&mut k, &mut fw, s, true, 1.0));
            assert_eq!(k.due(), f64::INFINITY, "{scans:?}");
        }
    }

    #[test]
    fn home_with_a_command_key_held_pairs() {
        let (mut k, mut fw) = (keys(), Fake::default());
        key(&mut k, &mut fw, HOME, true, 0.0);
        key(&mut k, &mut fw, COMMAND1, true, 0.1);
        assert!(fw.host.is_empty());
        k.held(&mut fw, 0.1 + HOLD);
        assert_eq!(fw.did, ["pair 0"]);
        assert_eq!(fw.calls, 0, "the slot left behind is not called");
        key(&mut k, &mut fw, COMMAND1, false, 4.0);
        key(&mut k, &mut fw, HOME, false, 4.1);
        key(&mut k, &mut fw, ROUTING, true, 5.0);
        assert_eq!(fw.calls, 1);
    }

    #[test]
    fn chords_held_long_enough_act_before_their_release() {
        for (scans, does, asks) in [
            (&[HOME, COMMAND1][..], &["pair 0"][..], None),
            (&[HOME, COMMAND6], &["empty"], None),
            (&[HOME, VOLUME_UP], &[], Some(Held::Upgrade)),
            (&[VOLUME_UP, HOME], &[], Some(Held::Upgrade)),
            (&[HOME, VOLUME_DOWN], &[], Some(Held::Stick)),
            (&[VOLUME_DOWN], &["sound false"], None),
            (&[VOLUME_UP], &["sound true"], None),
        ] {
            let (mut k, mut fw) = (keys(), Fake::default());
            scans.iter().for_each(|&s| key(&mut k, &mut fw, s, true, 0.1));
            assert_eq!(k.held(&mut fw, HOLD), None);
            assert!(fw.did.is_empty(), "too early: {:?}", fw.did);
            assert_eq!(k.held(&mut fw, 0.1 + HOLD), asks);
            assert_eq!(k.held(&mut fw, 0.3 + HOLD), None, "once");
            scans.iter().for_each(|&s| key(&mut k, &mut fw, s, false, 4.0));
            assert_eq!(fw.did, does);
        }
    }

    #[test]
    fn volume_steps_when_released_but_not_with_home() {
        let (mut k, mut fw) = (keys(), Fake::default());
        key(&mut k, &mut fw, VOLUME_UP, true, 0.0);
        assert!(fw.did.is_empty());
        key(&mut k, &mut fw, VOLUME_UP, false, 0.1);
        assert_eq!(fw.did, ["select usb true"]);
        assert_eq!(fw.calls, 0, "the slot left behind is not called");
        fw.did.clear();
        for (first, second) in [(HOME, VOLUME_UP), (VOLUME_UP, HOME)] {
            key(&mut k, &mut fw, first, true, 1.0);
            key(&mut k, &mut fw, second, true, 1.3);
            assert_eq!(k.held(&mut fw, 1.2 + HOLD), None);
            key(&mut k, &mut fw, VOLUME_UP, false, 1.5);
            assert_eq!(k.held(&mut fw, 1.5 + HOLD), None);
            key(&mut k, &mut fw, HOME, false, 1.6);
            assert_eq!(std::mem::take(&mut fw.did), ["bluetooth true"], "no step, no status");
        }
    }

    #[test]
    fn a_key_that_stops_pairing_does_nothing_else() {
        let (mut k, mut fw) = (keys(), Fake { pairing: true, ..Fake::default() });
        key(&mut k, &mut fw, ROUTING, true, 0.0);
        key(&mut k, &mut fw, ROUTING, false, 0.1);
        key(&mut k, &mut fw, ROUTING, true, 0.2);
        assert_eq!(fw.saw, [80]);
    }

    #[test]
    fn after_lost_events_no_key_stays_down_or_blocked() {
        let (mut k, mut fw) = (keys(), Fake { asleep: true, ..Fake::default() });
        key(&mut k, &mut fw, ROUTING, true, 0.0); // wakes, blocked; its release gets lost
        k.release_all(&mut fw);
        key(&mut k, &mut fw, DOT1, true, 0.5);
        assert_eq!(fw.host, [2]);
        assert_eq!(fw.did, ["release all"]);
    }

    #[test]
    fn a_forgotten_button_blocks_nothing_and_ends_its_chord() {
        let (mut k, mut fw) = (keys(), Fake { asleep: true, ..Fake::default() });
        key(&mut k, &mut fw, VOLUME_UP, true, 0.0); // wakes, blocked; its release gets lost
        k.forget_buttons();
        fw.asleep = false;
        key(&mut k, &mut fw, DOT1, true, 0.5);
        assert_eq!(fw.host, [2]);
        key(&mut k, &mut fw, DOT1, false, 0.6);
        key(&mut k, &mut fw, HOME, true, 1.0);
        key(&mut k, &mut fw, VOLUME_UP, true, 1.1);
        k.forget_buttons();
        assert_eq!(k.held(&mut fw, 1.1 + HOLD), None);
        assert!(k.scan_down[HOME], "the keypad's Home is still down");
        assert!(!fw.did.iter().any(|d| d.starts_with("select")), "no step: {:?}", fw.did);
    }

    #[test]
    fn a_short_key_of_ours_that_wakes_or_stops_pairing_does_nothing_else() {
        for (asleep, pairing) in [(true, false), (false, true)] {
            for (scan, does) in [(HOME, "home"), (VOLUME_UP, "select usb true")] {
                let (mut k, mut fw) = (keys(), Fake { asleep, pairing, ..Fake::default() });
                for expected in [&[][..], &[does]] {
                    key(&mut k, &mut fw, scan, true, 0.0);
                    key(&mut k, &mut fw, scan, false, 0.1);
                    assert_eq!(fw.did, expected);
                }
            }
        }
    }

    #[test]
    fn a_pc_that_comes_or_leaves() {
        for (usb, does) in [((true, false), "show host"), ((false, true), "select usb false"), ((false, false), "")] {
            let (mut k, mut fw) = (keys(), Fake { usb, ..Fake::default() });
            key(&mut k, &mut fw, COMMAND1, true, 0.0);
            k.set_usb(&mut fw, true);
            let changed = !does.is_empty();
            assert_eq!((k.view_changed, fw.host.is_empty()), (changed, changed));
            assert_eq!(fw.did, if changed { vec![does, "release all"] } else { vec![] });
            // The host gets no second release.
            key(&mut k, &mut fw, COMMAND1, false, 0.1);
            assert!(fw.host.is_empty());
        }
    }
}
