// SPDX-License-Identifier: MIT
//! The reader's keys: chords with Home, the volume keys, the keys that woke the cells, and
//! which keys a host knows are down. What that does to the rest of the firmware goes through
//! `Firmware`, so the tests can follow it without the firmware.

use crate::hosts::Target;
use crate::status::Switch;
use crate::{say, sys};

/// Not a HumanWare key: Home switches to the status and back, or held, is our exit.
pub const HOME_CODE: u8 = 255;
/// Not a HumanWare key either: the BI 40X has volume down on the keypad, not on a GPIO.
pub const VOLUME_DOWN_CODE: u8 = 254;
/// Nor is volume up, a GPIO button: through here, so that it chords with Home like volume down.
pub const VOLUME_UP_CODE: u8 = 253;
/// Nor is power, a GPIO button.
pub const POWER_CODE: u8 = 252;
/// The keypad's scan codes are below this; the GPIO buttons get the ones above.
pub const KEYPAD_SCANS: usize = 128;
const SCANS: usize = KEYPAD_SCANS + 4;
/// HumanWare's Space. Both space bars have it.
pub const SPACE_CODE: u8 = 10;
/// HumanWare codes of dots 1 to 8.
pub const DOTS: std::ops::RangeInclusive<u8> = 2..=9;
/// HumanWare codes of the thumb keys: previous, left, right, next.
pub const THUMB_KEYS: std::ops::RangeInclusive<u8> = 17..=20;
/// HumanWare codes of the routing keys, from the left.
pub const ROUTING_KEYS: std::ops::RangeInclusive<u8> = 80..=119;
/// HumanWare codes of command keys 1 to 6. With Home they choose the slot, or USB.
pub const COMMAND_KEYS: std::ops::RangeInclusive<u8> = 11..=16;
/// Keys that go down within this many seconds before Home belong to its chord.
pub const CHORD: f64 = 1.0;
/// A chord held this long does its other action at once, and power switches off.
pub const HOLD: f64 = 3.0;
/// Home alone, held this long, is the exit, as it returns to the menu in stock.
const EXIT_HOLD: f64 = 2.0;
/// Home alone, Home with space, and power only work when released within this time: longer
/// is a hold that was called off.
const SHORT: f64 = 1.0;

/// What the firmware's own keys do.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Action {
    /// The status line, or back to the braille.
    Status,
    Perkins,
    Airplane,
    Select(Target),
    Pair(usize),
    PairActive,
    Bluetooth,
    /// The next or previous connection.
    Step(bool),
    CellsOff,
    Upgrade,
}

/// What these keys do together, released or held, and the time for that: released within it,
/// or held for it. Their order doesn't matter.
fn action(codes: &[u8], held: bool) -> Option<(Action, f64)> {
    let count = |code| codes.iter().filter(|&&c| c == code).count();
    let commands: Vec<u8> = codes.iter().copied().filter(|c| COMMAND_KEYS.contains(c)).collect();
    let buttons = [VOLUME_DOWN_CODE, VOLUME_UP_CODE, POWER_CODE].map(|c| count(c) > 0);
    const NONE: [bool; 3] = [false; 3];
    const DOWN: [bool; 3] = [true, false, false];
    const UP: [bool; 3] = [false, true, false];
    const POWER: [bool; 3] = [false, false, true];
    Some(match (count(HOME_CODE) > 0, count(SPACE_CODE), &commands[..], buttons, held) {
        (true, 0, [], NONE, false) => (Action::Status, SHORT),
        (true, 1, [], NONE, false) => (Action::Perkins, SHORT),
        (true, 2, [], NONE, false) => (Action::Airplane, SHORT),
        (true, 0, [c], NONE, _) => match (Target::nth((c - COMMAND_KEYS.start()) as usize)?, held) {
            (target, false) => (Action::Select(target), f64::INFINITY),
            (Target::Slot(slot), true) => (Action::Pair(slot), HOLD),
            (Target::Usb, true) => return None,
        },
        (true, 0, [], DOWN, false) => (Action::Bluetooth, f64::INFINITY),
        (true, 0, [], DOWN, true) => (Action::PairActive, HOLD),
        (true, 0, [], UP, true) => (Action::Upgrade, HOLD),
        (false, 0, [], DOWN, false) => (Action::Step(false), f64::INFINITY),
        (false, 0, [], UP, false) => (Action::Step(true), f64::INFINITY),
        (false, 0, [], POWER, false) => (Action::CellsOff, SHORT),
        _ => return None,
    })
}

/// The firmware's own keys that are down together.
struct Gesture {
    scans: Vec<usize>,
    /// When the last of them came.
    since: f64,
    /// Another key went down meanwhile, so it is no exit.
    other: bool,
    /// It only woke the cells or stopped a pairing.
    muted: bool,
    /// It did what it does, or a key was released. A key that joins starts again.
    done: bool,
}

/// What was held long enough, for the main loop to do.
#[derive(Debug, PartialEq)]
pub enum Held {
    Exit,
    PowerOff,
    Upgrade,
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
    /// A key went down, which counts as use: whether the cells were off, and whether the view changed.
    /// `calls`: the active slot's device may be called again for it. `power`: the only key
    /// that wakes cells it has switched off.
    fn key_down(&mut self, calls: bool, power: bool) -> (bool, bool);
    /// Whether a pairing was going on; it isn't any more.
    fn stop_pairing(&mut self) -> bool;
    /// No host has a key down any more. Unless `always`, only if one had.
    fn release_host_keys(&mut self, always: bool);
    fn show(&mut self, on_status: bool);
    fn host_view(&mut self) -> bool;
    /// `settle`: the choice counts once its name has gone, so passing a slot wakes nothing.
    fn select(&mut self, target: Target, settle: bool);
    /// The next or previous connection, for the volume keys.
    fn step(&mut self, up: bool) -> Target;
    fn active(&mut self) -> Target;
    /// A PC came or left: whether USB is the active connection, and whether it takes over.
    fn usb_connected(&mut self, connected: bool, may_take_over: bool) -> (bool, bool);
    fn pair(&mut self, slot: usize);
    fn toggle_bluetooth(&mut self);
    fn toggle_airplane(&mut self);
    fn toggle_perkins(&mut self);
    fn switch(&mut self, switch: Switch);
    fn cells_off(&mut self);
    /// A key that isn't part of a chord went down.
    fn press(&mut self, code: u8) -> Press;
    /// A key the host has seen go down came up.
    fn release(&mut self, code: u8);
}

pub struct Keys {
    pub map: [u8; SCANS],
    scan_down: [bool; SCANS],
    down_since: [f64; SCANS],
    sent: [bool; SCANS],  // the host knows it is down
    muted: [bool; SCANS], // pressed while the cells were off, or along with such a key
    reported: [bool; SCANS],
    gesture: Option<Gesture>,
    pub view_changed: bool, // the main loop updates the cells
}

impl Default for Keys {
    fn default() -> Keys {
        Keys {
            map: [0; SCANS],
            scan_down: [false; SCANS],
            down_since: [0.0; SCANS],
            sent: [false; SCANS],
            muted: [false; SCANS],
            reported: [false; SCANS],
            gesture: None,
            view_changed: false,
        }
    }
}

impl Keys {
    /// The main loop updates the cells, and no host knows of a key that is down: also when the
    /// view didn't change after all, as when a chord was refused.
    fn other_view(&mut self, fw: &mut dyn Firmware) {
        (self.sent, self.view_changed) = ([false; SCANS], true);
        fw.release_host_keys(false);
    }

    fn show(&mut self, fw: &mut dyn Firmware, on_status: bool) {
        fw.show(on_status);
        self.other_view(fw);
    }

    fn select(&mut self, fw: &mut dyn Firmware, target: Target) {
        fw.select(target, false);
        self.other_view(fw);
    }

    /// A PC came or left. It takes over from a slot without a connection.
    pub fn set_usb(&mut self, fw: &mut dyn Firmware, connected: bool, may_take_over: bool) {
        let (active, take_over) = fw.usb_connected(connected, may_take_over);
        if take_over {
            self.select(fw, Target::Usb);
        } else if active {
            self.show(fw, false);
        }
    }

    fn act(&mut self, fw: &mut dyn Firmware, action: Action) {
        match action {
            Action::Status => {
                let host_view = fw.host_view();
                self.show(fw, host_view);
            }
            Action::Perkins => fw.toggle_perkins(),
            Action::Airplane => fw.toggle_airplane(),
            Action::Select(target) => self.select(fw, target),
            Action::Pair(slot) => {
                fw.pair(slot);
                self.other_view(fw);
            }
            // On USB there is nothing to pair.
            Action::PairActive => {
                if let Target::Slot(slot) = fw.active() {
                    self.act(fw, Action::Pair(slot));
                }
            }
            Action::Bluetooth => fw.toggle_bluetooth(),
            Action::Step(up) => {
                let target = fw.step(up);
                // Looks for the device once the slot's name has gone, so passing a slot wakes nothing.
                fw.select(target, true);
                self.other_view(fw);
            }
            Action::CellsOff => fw.cells_off(),
            Action::Upgrade => {} // only held: the main loop does it
        }
    }

    fn codes(&self, gesture: &Gesture) -> Vec<u8> {
        gesture.scans.iter().map(|&s| self.map[s]).collect()
    }

    /// Whether a key with this code is down.
    fn down(&self, code: u8) -> bool {
        self.down_scans(code).next().is_some()
    }

    fn down_scans(&self, code: u8) -> impl Iterator<Item = usize> + '_ {
        (0..SCANS).filter(move |&s| self.map[s] == code && self.scan_down[s])
    }

    /// The main loop asks this while keys are down: what was held long enough is done at
    /// once, and the release then does nothing more.
    pub fn held(&mut self, fw: &mut dyn Firmware, time: f64) -> Option<Held> {
        // Whatever else is down: it must always work.
        if self.down_scans(POWER_CODE).any(|s| time - self.down_since[s] >= HOLD) {
            return Some(Held::PowerOff);
        }
        let gesture = self.gesture.as_ref().filter(|g| !g.done)?;
        let codes = self.codes(gesture);
        if codes == [HOME_CODE] && !gesture.other && time - gesture.since >= EXIT_HOLD {
            return Some(Held::Exit);
        }
        let (action, _) = action(&codes, true).filter(|(_, hold)| !gesture.muted && time - gesture.since >= *hold)?;
        self.gesture.as_mut()?.done = true;
        self.act(fw, action);
        (action == Action::Upgrade).then_some(Held::Upgrade)
    }

    /// Whether a key is down: the main loop then looks often.
    pub fn busy(&self) -> bool {
        self.scan_down.contains(&true)
    }

    /// Keypad events were lost, perhaps releases: from here on all its keys count as up.
    pub fn release_all(&mut self, fw: &mut dyn Firmware) {
        self.scan_down[..KEYPAD_SCANS].fill(false);
        (self.sent, self.muted, self.gesture) = ([false; SCANS], [false; SCANS], None);
        fw.release_host_keys(true);
    }

    /// Button events were lost, or the buttons were opened again: the buttons count as up,
    /// without doing anything, and mute no other key.
    pub fn forget_buttons(&mut self) {
        self.scan_down[KEYPAD_SCANS..].fill(false);
        self.muted[KEYPAD_SCANS..].fill(false);
        if let Some(g) = &mut self.gesture {
            let before = g.scans.len();
            g.scans.retain(|&s| s < KEYPAD_SCANS);
            g.done |= g.scans.len() < before;
        }
        self.gesture.take_if(|g| g.scans.is_empty());
    }

    /// A key of the firmware's went down, or one that chords with Home.
    fn join(&mut self, scan: usize, time: f64, muted: bool) {
        let code = self.map[scan];
        if code == HOME_CODE {
            // Nobody presses two keys at exactly the same time, so another may come first; the
            // host has seen a command key then. Not a key that has been down for long: if it is
            // stuck, there must still be an exit.
            let recent: Vec<usize> = (0..SCANS).filter(|&s| s != scan && self.scan_down[s] && time - self.down_since[s] < CHORD).collect();
            let chords = |&s: &usize| COMMAND_KEYS.contains(&self.map[s]) || matches!(self.map[s], VOLUME_DOWN_CODE | VOLUME_UP_CODE | POWER_CODE);
            let mut scans: Vec<usize> = recent.iter().copied().filter(chords).collect();
            // One space that was down before Home is the host's.
            let spaces: Vec<usize> = self.down_scans(SPACE_CODE).collect();
            if spaces.len() == 2 {
                scans.extend(spaces);
            }
            scans.push(scan);
            self.gesture = Some(Gesture { scans, since: time, other: !recent.is_empty(), muted, done: false });
        } else if let Some(g) = &mut self.gesture {
            g.scans.push(scan);
            // With the other space down, even from before Home, it is both.
            if code == SPACE_CODE {
                let other = (0..SCANS).find(|&s| s != scan && self.map[s] == SPACE_CODE && self.scan_down[s] && !g.scans.contains(&s));
                g.scans.extend(other);
            }
            (g.since, g.done) = (time, false);
            g.muted |= muted;
        } else {
            self.gesture = Some(Gesture { scans: vec![scan], since: time, other: false, muted, done: false });
        }
    }

    /// `time` is when it happened: a busy main loop may see it later.
    pub fn handle_scan(&mut self, fw: &mut dyn Firmware, scan: usize, down: bool, time: f64) {
        let code = self.map[scan];
        let asleep = down && {
            // The firmware's keys may leave the slot: its device must not wake for that.
            let calls = scan < KEYPAD_SCANS && !self.down(HOME_CODE) && !matches!(code, HOME_CODE | VOLUME_DOWN_CODE);
            let (asleep, view_changed) = fw.key_down(calls, code == POWER_CODE);
            self.view_changed |= view_changed;
            asleep
        };
        if self.scan_down[scan] == down {
            return;
        }
        self.scan_down[scan] = down;
        if down {
            self.down_since[scan] = time;
            if let Some(g) = &mut self.gesture {
                g.other = true;
            }
        }
        // With the cells off a key wakes them at most, and while pairing it only stops that: the
        // whole chord, until all its keys are up.
        let stopped = down && fw.stop_pairing();
        let muted = if down { asleep || stopped || self.muted.contains(&true) } else { self.muted[scan] };
        self.muted[scan] = down && muted;
        if code == 0 {
            if !std::mem::replace(&mut self.reported[scan], true) {
                say!("unmapped scan code {scan}");
            }
            return;
        }
        let ours = matches!(code, HOME_CODE | VOLUME_DOWN_CODE | VOLUME_UP_CODE | POWER_CODE);
        if down && (ours || ((code == SPACE_CODE || COMMAND_KEYS.contains(&code)) && self.down(HOME_CODE))) {
            if code == VOLUME_DOWN_CODE && scan < KEYPAD_SCANS {
                say!("button {}", sys::key_name(sys::KEY_VOLUMEDOWN));
            }
            return self.join(scan, time, muted);
        }
        if let Some(mut g) = self.gesture.take_if(|g| !down && g.scans.contains(&scan)) {
            let action = action(&self.codes(&g), false).filter(|(_, within)| !g.done && !g.muted && time - g.since < *within);
            g.scans.retain(|&s| s != scan);
            g.done = true;
            self.gesture = Some(g).filter(|g| !g.scans.is_empty());
            if let Some((action, _)) = action {
                self.act(fw, action);
            }
        }
        if ours {
            return;
        }
        if !down {
            // Otherwise the host never saw the press, or already saw it released.
            if std::mem::take(&mut self.sent[scan]) {
                fw.release(code);
            }
            return;
        }
        if muted {
            return;
        }
        match fw.press(code) {
            Press::ToHost => self.sent[scan] = true,
            Press::Taken(view_changed) => self.view_changed |= view_changed,
            Press::Switch(switch) => fw.switch(switch),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOT1: usize = 1;
    const DOT2: usize = 2;
    const SPACE: usize = 3;
    const COMMAND1: usize = 4;
    const HOME: usize = 5;
    const VOLUME_DOWN: usize = 6;
    const SPACE2: usize = 7;
    const COMMAND6: usize = 8;
    const VOLUME_UP: usize = KEYPAD_SCANS;
    const POWER: usize = KEYPAD_SCANS + 1;

    /// Records what the keys asked for; keys pressed go to the host.
    #[derive(Default)]
    struct Fake {
        calls: u32,
        asleep: bool,
        pairing: bool,
        host: Vec<u8>, // keys the host has down
        did: Vec<String>,
    }

    impl Firmware for Fake {
        fn key_down(&mut self, calls: bool, _: bool) -> (bool, bool) {
            self.calls += calls as u32;
            (std::mem::take(&mut self.asleep), false)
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
        fn show(&mut self, on_status: bool) {
            self.did.push(format!("show {on_status}"));
        }
        fn host_view(&mut self) -> bool {
            true
        }
        fn select(&mut self, target: Target, settle: bool) {
            self.did.push(format!("select {} {settle}", target.name()));
        }
        fn step(&mut self, _: bool) -> Target {
            Target::Usb
        }
        fn active(&mut self) -> Target {
            Target::Slot(0)
        }
        fn usb_connected(&mut self, _: bool, _: bool) -> (bool, bool) {
            (true, false)
        }
        fn pair(&mut self, slot: usize) {
            self.did.push(format!("pair {slot}"));
        }
        fn toggle_bluetooth(&mut self) {
            self.did.push("bluetooth".into());
        }
        fn toggle_airplane(&mut self) {
            self.did.push("airplane".into());
        }
        fn toggle_perkins(&mut self) {
            self.did.push("perkins".into());
        }
        fn switch(&mut self, _: Switch) {}
        fn cells_off(&mut self) {
            self.did.push("cells off".into());
        }
        fn press(&mut self, code: u8) -> Press {
            self.host.push(code);
            Press::ToHost
        }
        fn release(&mut self, code: u8) {
            self.host.retain(|&c| c != code);
        }
    }

    fn keys() -> Keys {
        let mut k = Keys::default();
        (k.map[DOT1], k.map[DOT2], k.map[SPACE]) = (1, 2, SPACE_CODE);
        (k.map[COMMAND1], k.map[HOME], k.map[VOLUME_UP]) = (*COMMAND_KEYS.start(), HOME_CODE, VOLUME_UP_CODE);
        (k.map[VOLUME_DOWN], k.map[SPACE2], k.map[COMMAND6], k.map[POWER]) = (VOLUME_DOWN_CODE, SPACE_CODE, *COMMAND_KEYS.end(), POWER_CODE);
        k
    }

    fn key(k: &mut Keys, fw: &mut Fake, scan: usize, down: bool, time: f64) {
        k.handle_scan(fw, scan, down, time);
    }

    #[test]
    fn a_key_that_wakes_the_cells_takes_its_chord_with_it() {
        let (mut k, mut fw) = (keys(), Fake { asleep: true, ..Fake::default() });
        key(&mut k, &mut fw, DOT1, true, 0.0);
        key(&mut k, &mut fw, DOT2, true, 0.1);
        key(&mut k, &mut fw, DOT1, false, 0.2);
        // Still part of the chord while a muted key is down.
        key(&mut k, &mut fw, DOT1, true, 0.3);
        assert!(fw.host.is_empty());
        key(&mut k, &mut fw, DOT1, false, 0.4);
        key(&mut k, &mut fw, DOT2, false, 0.5);
        key(&mut k, &mut fw, DOT1, true, 0.6);
        assert_eq!(fw.host, [1]);
    }

    #[test]
    fn a_command_key_before_home_chooses_a_slot_and_is_released_at_the_host() {
        let (mut k, mut fw) = (keys(), Fake::default());
        key(&mut k, &mut fw, COMMAND1, true, 0.0);
        assert_eq!(fw.host, [*COMMAND_KEYS.start()]);
        key(&mut k, &mut fw, HOME, true, 0.5);
        key(&mut k, &mut fw, HOME, false, 0.7);
        assert_eq!(fw.did, ["select bt1 false", "release all"]);
        assert!(fw.host.is_empty());
        // Its own release doesn't reach the host a second time, nor choose again.
        key(&mut k, &mut fw, COMMAND1, false, 0.8);
        assert_eq!(fw.did.len(), 2);
    }

    #[test]
    fn busy_while_a_key_is_down_or_a_chord_waits() {
        let (mut k, mut fw) = (keys(), Fake::default());
        assert!(!k.busy());
        key(&mut k, &mut fw, DOT1, true, 0.0);
        assert!(k.busy());
        key(&mut k, &mut fw, DOT1, false, 0.1);
        assert!(!k.busy());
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
        key(&mut k, &mut fw, DOT1, true, 5.0);
        assert_eq!(fw.calls, 1);
    }

    #[test]
    fn chords_held_long_enough_act_before_their_release() {
        for second in [COMMAND1, VOLUME_DOWN] {
            let (mut k, mut fw) = (keys(), Fake::default());
            key(&mut k, &mut fw, HOME, true, 0.0);
            key(&mut k, &mut fw, second, true, 0.1);
            k.held(&mut fw, HOLD);
            assert!(fw.did.is_empty(), "too early: {:?}", fw.did);
            k.held(&mut fw, 0.1 + HOLD);
            k.held(&mut fw, 0.3 + HOLD);
            key(&mut k, &mut fw, second, false, 4.0);
            key(&mut k, &mut fw, HOME, false, 4.1);
            assert_eq!(fw.did, ["pair 0"]);
        }
        let (mut k, mut fw) = (keys(), Fake::default());
        key(&mut k, &mut fw, HOME, true, 0.0);
        key(&mut k, &mut fw, VOLUME_DOWN, true, 0.1);
        k.held(&mut fw, 1.0);
        key(&mut k, &mut fw, VOLUME_DOWN, false, 1.1);
        assert_eq!(fw.did, ["bluetooth"]);
    }

    #[test]
    fn a_short_home_shows_the_status_and_home_with_space_switches_the_keyboard() {
        let (mut k, mut fw) = (keys(), Fake::default());
        key(&mut k, &mut fw, HOME, true, 0.0);
        key(&mut k, &mut fw, HOME, false, 0.3);
        assert_eq!(fw.did, ["show true"]);
        fw.did.clear();
        key(&mut k, &mut fw, HOME, true, 1.0);
        key(&mut k, &mut fw, SPACE, true, 1.1);
        key(&mut k, &mut fw, SPACE, false, 1.2);
        key(&mut k, &mut fw, HOME, false, 1.3);
        assert_eq!(fw.did, ["perkins"]);
        assert!(fw.host.is_empty());
    }

    #[test]
    fn volume_up_steps_when_released_and_with_home_in_either_order_is_the_upgrade_chord() {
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
            assert!(fw.did.is_empty(), "no step, no status: {:?}", fw.did);
        }
        key(&mut k, &mut fw, HOME, true, 2.0);
        key(&mut k, &mut fw, VOLUME_UP, true, 2.1);
        assert_eq!(k.held(&mut fw, 2.2 + HOLD), Some(Held::Upgrade));
        assert_eq!(k.held(&mut fw, 2.5 + HOLD), None, "once");
        key(&mut k, &mut fw, HOME, false, 6.0);
        assert!(fw.did.is_empty());
    }

    #[test]
    fn a_key_that_stops_pairing_does_nothing_else() {
        let (mut k, mut fw) = (keys(), Fake { pairing: true, ..Fake::default() });
        key(&mut k, &mut fw, DOT1, true, 0.0);
        key(&mut k, &mut fw, DOT1, false, 0.1);
        key(&mut k, &mut fw, DOT1, true, 0.2);
        assert_eq!(fw.host, [1]);
    }

    #[test]
    fn after_lost_events_no_key_stays_down_or_muted() {
        let (mut k, mut fw) = (keys(), Fake { asleep: true, ..Fake::default() });
        key(&mut k, &mut fw, DOT1, true, 0.0); // wakes, muted; its release gets lost
        k.release_all(&mut fw);
        key(&mut k, &mut fw, DOT2, true, 0.5);
        assert_eq!(fw.host, [2]);
        assert_eq!(fw.did, ["release all"]);
    }

    #[test]
    fn a_forgotten_button_mutes_nothing_and_ends_its_chord() {
        let (mut k, mut fw) = (keys(), Fake { asleep: true, ..Fake::default() });
        key(&mut k, &mut fw, VOLUME_UP, true, 0.0); // wakes, muted; its release gets lost
        k.forget_buttons();
        fw.asleep = false;
        key(&mut k, &mut fw, DOT2, true, 0.5);
        assert_eq!(fw.host, [2]);
        key(&mut k, &mut fw, DOT2, false, 0.6);
        key(&mut k, &mut fw, HOME, true, 1.0);
        key(&mut k, &mut fw, VOLUME_UP, true, 1.1);
        k.forget_buttons();
        assert_eq!(k.held(&mut fw, 1.1 + HOLD), None);
        assert!(k.down(HOME_CODE), "the keypad's Home is still down");
        assert!(!fw.did.iter().any(|d| d.starts_with("select")), "no step: {:?}", fw.did);
    }

    #[test]
    fn every_chord_works_in_either_order() {
        let chords = [
            (COMMAND1, "select bt1 false", Some("pair 0")),
            (COMMAND6, "select usb false", None),
            (VOLUME_DOWN, "bluetooth", Some("pair 0")),
        ];
        for (other, released, held) in chords {
            for (first, second) in [(HOME, other), (other, HOME)] {
                for (up_first, up_second) in [(HOME, other), (other, HOME)] {
                    let (mut k, mut fw) = (keys(), Fake::default());
                    key(&mut k, &mut fw, first, true, 0.0);
                    key(&mut k, &mut fw, second, true, 0.5);
                    key(&mut k, &mut fw, up_first, false, 0.7);
                    key(&mut k, &mut fw, up_second, false, 0.8);
                    fw.did.retain(|d| d != "release all");
                    assert_eq!(fw.did, [released]);
                    assert!(fw.host.is_empty() && k.gesture.is_none() && !k.busy());

                    fw.did.clear();
                    key(&mut k, &mut fw, first, true, 10.0);
                    key(&mut k, &mut fw, second, true, 10.5);
                    assert_eq!(k.held(&mut fw, 10.5 + HOLD), None);
                    fw.did.retain(|d| d != "release all");
                    assert_eq!(fw.did, held.as_slice());
                }
            }
        }
    }

    #[test]
    fn both_spaces_with_home_switch_airplane_mode_and_one_before_home_is_the_hosts() {
        let (mut k, mut fw) = (keys(), Fake::default());
        for order in [[HOME, SPACE, SPACE2], [SPACE, SPACE2, HOME], [SPACE, HOME, SPACE2]] {
            order.iter().for_each(|&s| key(&mut k, &mut fw, s, true, 0.0));
            order.iter().for_each(|&s| key(&mut k, &mut fw, s, false, 0.5));
            assert_eq!(std::mem::take(&mut fw.did), ["airplane"], "{order:?}");
            assert!(fw.host.is_empty());
        }
        key(&mut k, &mut fw, SPACE, true, 1.0);
        key(&mut k, &mut fw, HOME, true, 1.1);
        assert_eq!(fw.host, [SPACE_CODE]);
        key(&mut k, &mut fw, HOME, false, 1.2);
        assert!(!fw.did.contains(&"perkins".to_string()));
    }

    #[test]
    fn power_is_short_for_the_cells_and_held_always_switches_off() {
        let (mut k, mut fw) = (keys(), Fake::default());
        key(&mut k, &mut fw, POWER, true, 0.0);
        key(&mut k, &mut fw, POWER, false, 0.5);
        assert_eq!(std::mem::take(&mut fw.did), ["cells off"]);
        key(&mut k, &mut fw, POWER, true, 1.0);
        key(&mut k, &mut fw, POWER, false, 2.5);
        assert!(fw.did.is_empty(), "called off");
        // Waking the cells, along with a stuck key, and after keypad events were lost.
        fw.asleep = true;
        key(&mut k, &mut fw, DOT1, true, 3.0);
        key(&mut k, &mut fw, POWER, true, 4.0);
        k.release_all(&mut fw);
        assert_eq!(k.held(&mut fw, 3.9 + HOLD), None);
        assert_eq!(k.held(&mut fw, 4.0 + HOLD), Some(Held::PowerOff));
    }

    #[test]
    fn home_held_alone_is_the_exit() {
        // Also when it woke the cells, and with a key that has been stuck for long.
        for (asleep, stuck) in [(false, None), (true, None), (false, Some(DOT1)), (false, Some(VOLUME_UP))] {
            let (mut k, mut fw) = (keys(), Fake { asleep, ..Fake::default() });
            stuck.iter().for_each(|&s| key(&mut k, &mut fw, s, true, 0.0));
            key(&mut k, &mut fw, HOME, true, 5.0);
            assert_eq!(k.held(&mut fw, 6.9), None);
            assert_eq!(k.held(&mut fw, 7.0), Some(Held::Exit), "{asleep} {stuck:?}");
        }
        // Not with another key, even one that is up again.
        for other in [DOT1, COMMAND1, VOLUME_UP] {
            let (mut k, mut fw) = (keys(), Fake::default());
            key(&mut k, &mut fw, HOME, true, 5.0);
            key(&mut k, &mut fw, other, true, 5.1);
            key(&mut k, &mut fw, other, false, 5.2);
            assert_eq!(k.held(&mut fw, 9.0), None);
        }
    }
}
