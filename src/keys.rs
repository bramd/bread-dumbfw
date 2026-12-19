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
/// HumanWare's Space. Both space bars have it.
pub const SPACE_CODE: u8 = 10;
/// HumanWare codes of dots 1 to 8.
pub const DOTS: std::ops::RangeInclusive<u8> = 2..=9;
/// HumanWare codes of the thumb keys: previous, left, right, next.
pub const THUMB_KEYS: std::ops::RangeInclusive<u8> = 17..=20;
/// Where a thumb key goes on the status line: right and next forward, left and previous back.
pub fn thumb_forward(code: u8) -> Option<bool> {
    THUMB_KEYS.contains(&code).then(|| code >= THUMB_KEYS.start() + 2)
}
/// HumanWare codes of the routing keys, from the left.
pub const ROUTING_KEYS: std::ops::RangeInclusive<u8> = 80..=119;
/// HumanWare codes of command keys 1 to 6. With Home they choose the slot, or USB.
pub const COMMAND_KEYS: std::ops::RangeInclusive<u8> = 11..=16;
/// Home with a command key, held this long, pairs instead.
pub const PAIRING_HOLD: f64 = 3.0;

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
    /// `calls`: the active slot's device may be called again for it.
    fn key_down(&mut self, calls: bool) -> (bool, bool);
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
    /// A key that isn't part of a chord went down.
    fn press(&mut self, code: u8) -> Press;
    /// A key the host has seen go down came up.
    fn release(&mut self, code: u8);
}

pub struct Keys {
    pub map: [u8; 128],
    scan_down: [bool; 128],
    sent: [bool; 128],  // the host knows it is down
    muted: [bool; 128], // pressed while the cells were off, in a wrong chord, or along with such a key
    reported: [bool; 128],
    power_down: bool,   // which makes every other key do nothing
    pub home_down: bool,
    pub home_since: f64,
    pub home_alone: bool, // no other key since its last press: held, it is the exit
    space_chord: Option<(bool, f64)>, // Home with a space bar: whether with both, and since when
    volume_down: bool,  // held, and not with Home: it works when released
    volume_up: bool,    // the same
    bluetooth_chord: Option<f64>, // Home with volume down, since when: briefly switches, held pairs
    pub upgrade_chord: Option<f64>, // Home with volume up, since when: held, upgrades from the stick
    pub slot_key: Option<(Target, f64)>, // the command key held along with Home, and since when
    pub view_changed: bool, // the main loop updates the cells
}

impl Default for Keys {
    fn default() -> Keys {
        Keys {
            map: [0; 128],
            scan_down: [false; 128],
            sent: [false; 128],
            muted: [false; 128],
            reported: [false; 128],
            power_down: false,
            home_down: false,
            home_since: 0.0,
            home_alone: false,
            space_chord: None,
            volume_down: false,
            volume_up: false,
            bluetooth_chord: None,
            upgrade_chord: None,
            slot_key: None,
            view_changed: false,
        }
    }
}

impl Keys {
    /// The main loop updates the cells, and no host knows of a key that is down: also when the
    /// view didn't change after all, as when a chord was refused.
    fn other_view(&mut self, fw: &mut dyn Firmware) {
        (self.sent, self.view_changed) = ([false; 128], true);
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

    /// Looks for the device once the slot's name has gone, so passing a slot wakes nothing.
    fn volume(&mut self, fw: &mut dyn Firmware, up: bool) {
        let target = fw.step(up);
        fw.select(target, true);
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

    /// A key of the chord was released, or it was held long enough to pair.
    pub fn slot_chord(&mut self, fw: &mut dyn Firmware, time: f64) {
        match self.slot_key.take() {
            Some((Target::Slot(slot), since)) if time - since >= PAIRING_HOLD => {
                fw.pair(slot);
                self.other_view(fw);
            }
            Some((target, _)) => self.select(fw, target),
            None => {}
        }
    }

    /// The main loop asks this while keys are down: chords that were held long enough act at
    /// once, and their release then does nothing more.
    pub fn held(&mut self, fw: &mut dyn Firmware, time: f64) {
        if self.slot_key.is_some_and(|(t, since)| t != Target::Usb && time - since >= PAIRING_HOLD) {
            self.slot_chord(fw, time);
        }
        if self.bluetooth_chord.is_some_and(|since| time - since >= PAIRING_HOLD) {
            self.bluetooth_chord_done(fw, time);
        }
    }

    /// Whether a key is down or a chord waits for its time: the main loop then looks often.
    pub fn busy(&self) -> bool {
        self.scan_down.contains(&true) || self.slot_key.is_some() || self.upgrade_chord.is_some() || self.bluetooth_chord.is_some()
    }

    /// Home or volume down was released, or held long enough: briefly together they switch
    /// Bluetooth, held they pair the active slot. On USB there is nothing to pair.
    fn bluetooth_chord_done(&mut self, fw: &mut dyn Firmware, time: f64) {
        match self.bluetooth_chord.take() {
            Some(since) if time - since >= PAIRING_HOLD => {
                if let Target::Slot(slot) = fw.active() {
                    fw.pair(slot);
                    self.other_view(fw);
                }
            }
            Some(_) => fw.toggle_bluetooth(),
            None => {}
        }
    }

    /// Events were lost, perhaps releases: from here on all keys count as up.
    pub fn release_all(&mut self, fw: &mut dyn Firmware) {
        (self.scan_down, self.sent, self.muted, self.home_down) = ([false; 128], [false; 128], [false; 128], false);
        self.forget_chord();
        fw.release_host_keys(true);
    }

    /// Button events were lost, or the buttons were opened again: the buttons routed as these
    /// scan codes count as up, without doing anything, and mute no other key.
    pub fn forget_scans(&mut self, scans: &[usize]) {
        for &scan in scans {
            (self.scan_down[scan], self.muted[scan]) = (false, false);
            match self.map[scan] {
                VOLUME_UP_CODE => (self.volume_up, self.upgrade_chord) = (false, None),
                VOLUME_DOWN_CODE => (self.volume_down, self.bluetooth_chord) = (false, None),
                // Unless the keypad's Home is still down.
                HOME_CODE if !(0..128).any(|s| self.map[s] == HOME_CODE && self.scan_down[s]) => {
                    (self.home_down, self.upgrade_chord, self.bluetooth_chord) = (false, None, None)
                }
                _ => {}
            }
        }
    }

    /// Not one of our chords, or power: the host sees all its keys released, and no key does
    /// anything until all are up.
    fn block(&mut self, fw: &mut dyn Firmware) {
        for s in 0..128 {
            self.muted[s] |= self.scan_down[s];
        }
        self.forget_chord();
        self.sent = [false; 128];
        fw.release_host_keys(false);
    }

    /// The power button, which the main loop handles. It never combines.
    pub fn power(&mut self, fw: &mut dyn Firmware, down: bool) {
        self.power_down = down;
        if down {
            self.home_alone = false;
            self.block(fw);
        }
    }

    /// Now that `last` came: whether the keys that are down may be so together. Our chords are
    /// recognised here and only here; they act when released or held.
    fn allowed(&mut self, last: u8, time: f64) -> bool {
        let mut others: Vec<u8> = (0..128).filter(|&s| self.scan_down[s]).map(|s| self.map[s]).collect();
        let keys = others.len();
        others.retain(|&c| c != HOME_CODE);
        let volume = |c: &u8| matches!(*c, VOLUME_UP_CODE | VOLUME_DOWN_CODE);
        if others.len() == keys {
            // Without Home: a volume key alone, or only keys for the host.
            (self.volume_up, self.volume_down) = (others == [VOLUME_UP_CODE], others == [VOLUME_DOWN_CODE]);
            return keys == 1 || !others.iter().any(volume);
        }
        // The host already has what came before Home, except for a volume key.
        if last == HOME_CODE && !others.iter().all(volume) {
            return false;
        }
        self.forget_chord();
        match others[..] {
            [] => {}
            [VOLUME_UP_CODE] => self.upgrade_chord = Some(time),
            [VOLUME_DOWN_CODE] => self.bluetooth_chord = Some(time),
            [SPACE_CODE] => self.space_chord = Some((false, time)),
            [SPACE_CODE, SPACE_CODE] => self.space_chord = Some((true, time)),
            [c] if COMMAND_KEYS.contains(&c) => self.slot_key = Target::nth((c - COMMAND_KEYS.start()) as usize).map(|t| (t, time)),
            _ => return false,
        }
        true
    }

    fn forget_chord(&mut self) {
        (self.space_chord, self.slot_key, self.bluetooth_chord, self.upgrade_chord) = (None, None, None, None);
        (self.volume_down, self.volume_up) = (false, false);
    }

    /// `time` is when it happened: a busy main loop may see it later.
    pub fn handle_scan(&mut self, fw: &mut dyn Firmware, raw: i32, time: f64) {
        let scan = (raw & 0x7f) as usize;
        let down = raw & 0x80 != 0;
        let code = self.map[scan];
        // As if never pressed. With Home it isn't typing but a chord, or a wrong one.
        if down && !self.home_down && fw.keyboard_off(code) {
            return;
        }
        let asleep = down && {
            // Only for a key it gets: volume and Home's chords may leave the slot.
            let ours = self.home_down || self.volume_up || self.volume_down || self.power_down || self.muted.contains(&true);
            let calls = !ours && !matches!(code, HOME_CODE | VOLUME_UP_CODE | VOLUME_DOWN_CODE);
            let (asleep, view_changed) = fw.key_down(calls);
            self.view_changed |= view_changed;
            asleep
        };
        if self.scan_down[scan] == down {
            return;
        }
        self.scan_down[scan] = down;
        // With the cells off a key wakes them at most, and while pairing it only stops that.
        let stopped = down && fw.stop_pairing();
        if down {
            self.home_alone = code == HOME_CODE && !self.power_down && self.scan_down.iter().filter(|&&d| d).count() == 1;
            if asleep || stopped || self.power_down || self.muted.contains(&true) || !self.allowed(code, time) {
                self.block(fw);
            }
        }
        let muted = self.muted[scan];
        self.muted[scan] &= down;
        if code == 0 {
            if !std::mem::replace(&mut self.reported[scan], true) {
                say!("unmapped scan code {scan}");
            }
            return;
        }
        // Home with one space bar, pressed shortly, switches the braille keyboard, with both
        // airplane mode.
        if !down && (code == HOME_CODE || code == SPACE_CODE) {
            match self.space_chord.take() {
                Some((both, since)) if time - since < 1.0 => if both { fw.toggle_airplane() } else { fw.toggle_perkins() },
                _ => {}
            }
        }
        if !down && (code == HOME_CODE || COMMAND_KEYS.contains(&code)) {
            self.slot_chord(fw, time);
        }
        if !down && (code == HOME_CODE || code == VOLUME_DOWN_CODE) {
            self.bluetooth_chord_done(fw, time);
        }
        if code == HOME_CODE {
            // Longer is an exit that was called off.
            if !down && !muted && self.home_alone && time - self.home_since < 1.0 {
                let host_view = fw.host_view();
                self.show(fw, host_view);
            }
            if !down {
                self.block(fw); // the rest of its chord
            }
            self.home_down = down;
            self.home_since = time;
            return;
        }
        if code == VOLUME_DOWN_CODE {
            if down {
                say!("button {}", sys::key_name(sys::KEY_VOLUMEDOWN));
            } else if std::mem::take(&mut self.volume_down) {
                self.volume(fw, false);
            }
            return;
        }
        if code == VOLUME_UP_CODE {
            if down {
                say!("button {}", sys::key_name(sys::KEY_VOLUMEUP));
            } else {
                self.upgrade_chord = None;
                if std::mem::take(&mut self.volume_up) {
                    self.volume(fw, true);
                }
            }
            return;
        }
        if !down {
            // Otherwise the host never saw the press, or already saw it released.
            if std::mem::take(&mut self.sent[scan]) {
                fw.release(code);
            }
            return;
        }
        if muted || self.home_down {
            return;
        }
        match fw.press(code) {
            Press::ToHost => {
                self.sent[scan] = true;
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

    const DOT1: usize = 1;
    const DOT2: usize = 2;
    const SPACE: usize = 3;
    const COMMAND1: usize = 4;
    const HOME: usize = 5;
    const VOLUME_UP: usize = 6;
    const VOLUME_DOWN: usize = 7;
    const SPACE2: usize = 8;
    const COMMAND2: usize = 9;

    /// Records what the keys asked for; keys pressed go to the host.
    #[derive(Default)]
    struct Fake {
        calls: u32,
        asleep: bool,
        pairing: bool,
        keyboard_off: bool,
        takes: bool, // as with a message or the status line on the cells
        host: Vec<u8>, // keys the host has down
        saw: Vec<u8>,  // every key it saw go down
        did: Vec<String>,
    }

    impl Firmware for Fake {
        fn key_down(&mut self, calls: bool) -> (bool, bool) {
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
        fn keyboard_off(&mut self, code: u8) -> bool {
            self.keyboard_off && matches!(code, 1 | 2 | SPACE_CODE)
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
        (k.map[DOT1], k.map[DOT2], k.map[SPACE]) = (1, 2, SPACE_CODE);
        (k.map[COMMAND1], k.map[HOME], k.map[VOLUME_UP]) = (*COMMAND_KEYS.start(), HOME_CODE, VOLUME_UP_CODE);
        (k.map[VOLUME_DOWN], k.map[SPACE2], k.map[COMMAND2]) = (VOLUME_DOWN_CODE, SPACE_CODE, COMMAND_KEYS.start() + 1);
        k
    }

    fn key(k: &mut Keys, fw: &mut Fake, scan: usize, down: bool, time: f64) {
        k.handle_scan(fw, scan as i32 | if down { 0x80 } else { 0 }, time);
    }

    #[test]
    fn thumb_keys_go_both_ways() {
        assert_eq!([16, 17, 18, 19, 20, 21].map(thumb_forward), [None, Some(false), Some(false), Some(true), Some(true), None]);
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
        assert!(fw.host.is_empty() && !k.busy() && !k.muted.contains(&true), "{scans:?}");
        (fw.did, fw.saw)
    }

    #[test]
    fn a_chord_is_exactly_its_keys() {
        for (scans, does) in [
            (&[HOME][..], "show true"),
            (&[HOME, COMMAND1], "select bt1 false"),
            (&[HOME, SPACE], "perkins"),
            (&[HOME, SPACE, SPACE2], "airplane"),
            (&[HOME, VOLUME_DOWN], "bluetooth"),
            (&[VOLUME_DOWN, HOME], "bluetooth"),
            (&[VOLUME_UP], "select usb true"),
        ] {
            assert_eq!(chord(scans), (vec![does.into()], vec![]), "{scans:?}");
            // Any other key makes it nothing. Only one that comes first reaches the host.
            for at in 0..=scans.len() {
                let mut more = scans.to_vec();
                more.insert(at, DOT1);
                let expected = if at == 0 { (vec!["release all".into()], vec![1]) } else { (vec![], vec![]) };
                assert_eq!(chord(&more), expected, "{more:?}");
            }
        }
        for scans in [&[HOME, COMMAND1, COMMAND2][..], &[HOME, VOLUME_UP, VOLUME_DOWN], &[HOME, COMMAND1, SPACE], &[VOLUME_UP, VOLUME_DOWN]] {
            assert_eq!(chord(scans), (vec![], vec![]), "{scans:?}");
        }
        assert_eq!(chord(&[COMMAND1, HOME]), (vec!["release all".into()], vec![*COMMAND_KEYS.start()]));
        assert_eq!(chord(&[DOT1, DOT2]), (vec![], vec![1, 2]));
    }

    #[test]
    fn a_firmware_key_releases_the_hosts_keys_and_nothing_works_until_all_are_up() {
        for power in [false, true] {
            let (mut k, mut fw) = (keys(), Fake::default());
            let ours = |k: &mut Keys, fw: &mut Fake, down, time| if power { k.power(fw, down) } else { key(k, fw, HOME, down, time) };
            key(&mut k, &mut fw, DOT1, true, 0.0);
            key(&mut k, &mut fw, DOT2, true, 0.1);
            assert_eq!(fw.host, [1, 2]);
            ours(&mut k, &mut fw, true, 0.2);
            assert!(fw.host.is_empty());
            ours(&mut k, &mut fw, false, 0.3);
            key(&mut k, &mut fw, DOT1, false, 0.4);
            key(&mut k, &mut fw, DOT1, true, 0.5);
            key(&mut k, &mut fw, HOME, true, 0.6);
            key(&mut k, &mut fw, HOME, false, 0.7);
            key(&mut k, &mut fw, DOT2, false, 0.8);
            key(&mut k, &mut fw, DOT1, false, 0.9);
            assert_eq!((&fw.did[..], &fw.saw[..]), (&["release all".to_string()][..], &[1, 2][..]));
            key(&mut k, &mut fw, DOT1, true, 1.0);
            assert_eq!(fw.host, [1]);
        }
        // Keys pressed while power is down are nothing either.
        let (mut k, mut fw) = (keys(), Fake::default());
        k.power(&mut fw, true);
        key(&mut k, &mut fw, HOME, true, 0.1);
        k.power(&mut fw, false);
        key(&mut k, &mut fw, HOME, false, 0.2);
        assert!(fw.did.is_empty());
    }

    /// Every order of five presses and releases, power among them, against the rules: the host
    /// has exactly the keys that are down, none once a key of ours is, and after a wrong
    /// combination, or a chord with a key left down, nothing happens until all are up.
    #[test]
    fn every_order_keeps_to_the_rules() {
        const POWER: usize = 10;
        const ALL: [usize; 10] = [DOT1, DOT2, SPACE, SPACE2, COMMAND1, COMMAND2, HOME, VOLUME_UP, VOLUME_DOWN, POWER];
        let ours = |s: &usize| matches!(*s, HOME | VOLUME_UP | VOLUME_DOWN | POWER);
        let volume = |s: usize| matches!(s, VOLUME_UP | VOLUME_DOWN);
        for n in 0..ALL.len().pow(5) {
            let (mut k, mut fw) = (keys(), Fake::default());
            let mut steps: Vec<usize> = (0..5).map(|i| ALL[n / ALL.len().pow(i) % ALL.len()]).collect();
            let (mut held, mut blocked, mut at) = (Vec::<usize>::new(), false, 0);
            while at < steps.len() {
                let s = steps[at];
                let down = !held.contains(&s);
                let done = fw.did.iter().filter(|d| *d != "release all").count();
                let was_blocked = blocked;
                if down {
                    held.push(s);
                    blocked |= held.iter().any(ours)
                        && !match held[..] {
                            [one] => one != POWER,
                            [HOME, two] => two != DOT1 && two != DOT2 && two != POWER,
                            [one, HOME] => volume(one),
                            [HOME, SPACE, SPACE2] | [HOME, SPACE2, SPACE] => true,
                            _ => false,
                        };
                } else {
                    held.retain(|&h| h != s);
                    blocked |= s == HOME;
                }
                if s == POWER { k.power(&mut fw, down) } else { key(&mut k, &mut fw, s, down, 0.01 * at as f64) }
                let host: Vec<u8> = if blocked || held.iter().any(ours) { vec![] } else { held.iter().map(|&h| k.map[h]).collect() };
                let sorted = |mut v: Vec<u8>| { v.sort(); v };
                assert_eq!(sorted(fw.host.clone()), sorted(host), "{:?}", &steps[..=at]);
                if was_blocked {
                    assert_eq!(fw.did.iter().filter(|d| *d != "release all").count(), done, "{:?}", &steps[..=at]);
                }
                blocked &= !held.is_empty();
                at += 1;
                if at == steps.len() {
                    steps.extend(held.first()); // until all are up
                }
            }
            assert!(!k.busy() && !k.power_down && !k.muted.contains(&true), "{steps:?}");
        }
    }

    #[test]
    fn a_key_the_host_does_not_get_calls_no_device() {
        for first in [HOME, VOLUME_UP, VOLUME_DOWN] {
            let (mut k, mut fw) = (keys(), Fake::default());
            key(&mut k, &mut fw, first, true, 0.0);
            key(&mut k, &mut fw, DOT1, true, 0.1);
            key(&mut k, &mut fw, first, false, 0.2);
            key(&mut k, &mut fw, DOT2, true, 0.3);
            assert_eq!(fw.calls, 0);
            key(&mut k, &mut fw, DOT1, false, 0.4);
            key(&mut k, &mut fw, DOT2, false, 0.5);
            key(&mut k, &mut fw, DOT1, true, 0.6);
            assert_eq!(fw.calls, 1);
        }
    }

    #[test]
    fn with_the_keyboard_off_its_keys_are_as_if_never_pressed() {
        let (mut k, mut fw) = (keys(), Fake { keyboard_off: true, ..Fake::default() });
        key(&mut k, &mut fw, DOT1, true, 0.0);
        fw.pairing = true;
        key(&mut k, &mut fw, SPACE, true, 0.1);
        assert!(!k.busy() && fw.calls == 0 && std::mem::take(&mut fw.pairing));
        key(&mut k, &mut fw, COMMAND1, true, 0.2);
        assert_eq!(fw.host, [*COMMAND_KEYS.start()]);
        key(&mut k, &mut fw, COMMAND1, false, 0.3);
        key(&mut k, &mut fw, HOME, true, 0.4);
        key(&mut k, &mut fw, HOME, false, 0.5);
        assert_eq!(fw.did, ["show true"]);
        key(&mut k, &mut fw, SPACE, false, 0.6);
        key(&mut k, &mut fw, HOME, true, 1.0);
        key(&mut k, &mut fw, SPACE, true, 1.1);
        key(&mut k, &mut fw, SPACE, false, 1.2);
        key(&mut k, &mut fw, HOME, false, 1.3);
        assert_eq!(fw.did, ["show true", "perkins"]);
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
        assert!(fw.host.is_empty() && !k.busy());
    }

    #[test]
    fn keys_along_with_one_the_firmware_used_are_not_for_the_host() {
        let (mut k, mut fw) = (keys(), Fake { takes: true, ..Fake::default() });
        key(&mut k, &mut fw, DOT1, true, 0.0);
        fw.takes = false; // the message goes
        key(&mut k, &mut fw, DOT2, true, 0.1);
        key(&mut k, &mut fw, DOT1, false, 0.2);
        key(&mut k, &mut fw, DOT1, true, 0.3);
        assert!(fw.saw.is_empty());
        key(&mut k, &mut fw, DOT1, false, 0.4);
        key(&mut k, &mut fw, DOT2, false, 0.5);
        key(&mut k, &mut fw, DOT1, true, 0.6);
        assert_eq!(fw.host, [1]);
        fw.takes = true; // one comes
        key(&mut k, &mut fw, DOT2, true, 0.7);
        assert!(fw.host.is_empty());
    }

    #[test]
    fn another_key_ends_a_held_chord() {
        for second in [COMMAND1, VOLUME_DOWN, VOLUME_UP] {
            let (mut k, mut fw) = (keys(), Fake::default());
            key(&mut k, &mut fw, HOME, true, 0.0);
            assert!(k.home_alone);
            key(&mut k, &mut fw, second, true, 0.1);
            key(&mut k, &mut fw, DOT1, true, 1.0);
            k.held(&mut fw, 10.0);
            assert!(fw.did.is_empty() && k.upgrade_chord.is_none() && !k.home_alone);
        }
        let (mut k, mut fw) = (keys(), Fake::default());
        key(&mut k, &mut fw, HOME, true, 0.0);
        k.power(&mut fw, true);
        assert!(!k.home_alone, "power held along with home is no exit");
        key(&mut k, &mut fw, HOME, false, 0.1);
        key(&mut k, &mut fw, HOME, true, 0.2);
        assert!(!k.home_alone, "in either order");
    }

    #[test]
    fn a_key_whose_release_got_lost_comes_loose_when_pressed_again() {
        let (mut k, mut fw) = (keys(), Fake::default());
        key(&mut k, &mut fw, DOT1, true, 0.0);
        key(&mut k, &mut fw, HOME, true, 5.0);
        key(&mut k, &mut fw, HOME, false, 5.1);
        assert_eq!(fw.did, ["release all"]);
        key(&mut k, &mut fw, DOT1, true, 6.0);
        key(&mut k, &mut fw, DOT1, false, 6.1);
        key(&mut k, &mut fw, HOME, true, 7.0);
        key(&mut k, &mut fw, HOME, false, 7.1);
        assert_eq!(fw.did, ["release all", "show true"]);
    }

    #[test]
    fn busy_while_a_key_is_down_or_a_chord_waits() {
        let (mut k, mut fw) = (keys(), Fake::default());
        assert!(!k.busy());
        key(&mut k, &mut fw, DOT1, true, 0.0);
        assert!(k.busy());
        key(&mut k, &mut fw, DOT1, false, 0.1);
        assert!(!k.busy());
        // A slot chord stays busy while it waits for its time, even if a scan is forgotten.
        key(&mut k, &mut fw, HOME, true, 1.0);
        key(&mut k, &mut fw, COMMAND1, true, 1.1);
        k.forget_scans(&[HOME, COMMAND1]);
        assert!(k.slot_key.is_some() && k.busy());
        k.slot_chord(&mut fw, 1.1 + PAIRING_HOLD);
        assert!(!k.busy());
    }

    #[test]
    fn home_with_a_command_key_held_pairs() {
        let (mut k, mut fw) = (keys(), Fake::default());
        key(&mut k, &mut fw, HOME, true, 0.0);
        key(&mut k, &mut fw, COMMAND1, true, 0.1);
        assert!(fw.host.is_empty());
        assert!(k.slot_key.is_some_and(|(_, since)| since == 0.1));
        k.slot_chord(&mut fw, 0.1 + PAIRING_HOLD);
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
            k.held(&mut fw, PAIRING_HOLD);
            assert!(fw.did.is_empty(), "too early: {:?}", fw.did);
            k.held(&mut fw, 0.1 + PAIRING_HOLD);
            k.held(&mut fw, 0.3 + PAIRING_HOLD);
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
            assert_eq!(k.upgrade_chord, Some(1.3));
            key(&mut k, &mut fw, VOLUME_UP, false, 1.5);
            assert_eq!(k.upgrade_chord, None);
            key(&mut k, &mut fw, HOME, false, 1.6);
            assert!(fw.did.is_empty(), "no step, no status: {:?}", fw.did);
        }
        key(&mut k, &mut fw, HOME, true, 2.0);
        key(&mut k, &mut fw, VOLUME_UP, true, 2.1);
        key(&mut k, &mut fw, HOME, false, 2.2);
        assert_eq!(k.upgrade_chord, None);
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
        k.forget_scans(&[VOLUME_UP]);
        fw.asleep = false;
        key(&mut k, &mut fw, DOT2, true, 0.5);
        assert_eq!(fw.host, [2]);
        key(&mut k, &mut fw, DOT2, false, 0.6);
        key(&mut k, &mut fw, HOME, true, 1.0);
        key(&mut k, &mut fw, VOLUME_UP, true, 1.1);
        assert_eq!(k.upgrade_chord, Some(1.1));
        k.forget_scans(&[VOLUME_UP]);
        assert_eq!(k.upgrade_chord, None);
        assert!(k.home_down, "the keypad's Home is still down");
        assert!(!fw.did.iter().any(|d| d.starts_with("select")), "no step: {:?}", fw.did);
    }
}
