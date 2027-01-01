// SPDX-License-Identifier: MIT
//! What the display can belong to: five Bluetooth slots and USB. Each keeps its own braille,
//! so that switching shows it at once. Times are in seconds, as from `now()`.

use crate::bluez::LinkKey;
use crate::hid::Protocol;
use crate::sleep::HostOutput;
use crate::status::Bluetooth;
use crate::stock_bluez::{self, shown_name, Pairing};
use crate::{messages, partition, text_cells};

pub const SLOTS: usize = 5;
/// Bluetooth devices connected at a time: the active one, and two more that stay connected
/// in the background, their braille kept, so that going back to one is instant.
pub const CONNECTIONS: usize = 3;
/// A screen reader gets this long to send braille. Until then its connection counts as in use.
const SETTLING: f64 = 30.0;
/// Pairing stops by itself after this.
const PAIRING_TIME: f64 = 180.0;

/// Ours, next to stock's settings: stock has no slots. What we know of the devices in them is
/// in stock's own files.
const FILE: &str = "userprofile/dumbfw-slots.txt";
const FILE_MAX: u64 = 4096;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Target {
    /// Counted from 0; `bt1` is slot 0.
    Slot(usize),
    Usb,
}

impl Target {
    /// In the order of the volume keys.
    const ALL: [Target; SLOTS + 1] = [Target::Slot(0), Target::Slot(1), Target::Slot(2), Target::Slot(3), Target::Slot(4), Target::Usb];

    /// Of command keys 1 to 6, counted from 0.
    pub fn nth(n: usize) -> Option<Target> {
        Target::ALL.get(n).copied()
    }

    fn index(self) -> usize {
        match self {
            Target::Slot(n) => n,
            Target::Usb => SLOTS,
        }
    }

    pub fn name(self) -> &'static str {
        ["bt1", "bt2", "bt3", "bt4", "bt5", "usb"][self.index()]
    }

    fn from_name(name: &str) -> Option<Target> {
        Target::ALL.into_iter().find(|t| t.name() == name)
    }
}

struct Host {
    connected: bool,
    since: f64, // when a Bluetooth device connected
    cells: [u8; 40], // its braille, or BRAILLE_DISPLAY until it sends any
    wrote: bool,
    output: HostOutput,
    /// What it used since it connected.
    protocol: Option<Protocol>,
}

impl Host {
    fn new() -> Host {
        let cells = text_cells(messages::BRAILLE_DISPLAY);
        Host { connected: false, since: 0.0, cells, wrote: false, output: HostOutput::new(cells), protocol: None }
    }

    /// A screen reader uses it, or may still start to.
    fn in_use(&self, now: f64) -> bool {
        self.connected && (self.wrote || now - self.since < SETTLING)
    }
}

pub struct Hosts {
    active: Target,
    hosts: [Host; SLOTS + 1],
    /// Paired with each slot.
    devices: [Option<Pairing>; SLOTS],
    /// Addresses of devices that came, went or changed since the last save.
    changed: Vec<String>,
    /// Our own address: stock's folder needs it if nothing was ever paired there.
    pub chip: String,
    /// With the active slot: where to go back to without a device, and when.
    pairing: Option<(Target, f64)>,
    /// When the reader may start looking for the active slot's device.
    look_from: f64,
}

impl Default for Hosts {
    fn default() -> Hosts {
        Hosts { active: Target::Usb, hosts: std::array::from_fn(|_| Host::new()), devices: Default::default(), changed: Vec::new(), chip: String::new(), pairing: None, look_from: 0.0 }
    }
}

impl Hosts {
    pub fn active(&self) -> Target {
        self.active
    }

    pub fn select(&mut self, target: Target) {
        self.select_from(target, 0.0);
    }

    /// The reader looks for the slot's device only from then on: going round with the volume
    /// keys shouldn't wake each device on the way.
    pub fn select_from(&mut self, target: Target, look_from: f64) {
        self.active = target;
        self.pairing = None;
        self.look_from = look_from;
    }

    /// The device to look for now, if any: not while pairing.
    pub fn wanted_address(&self, now: f64) -> Option<&str> {
        self.active_address().filter(|_| now >= self.look_from && self.pairing.is_none())
    }

    /// Name of the device in the active slot; None for USB.
    pub fn device_name(&self) -> Option<&str> {
        let Target::Slot(slot) = self.active else { return None };
        Some(match &self.devices[slot] {
            None => messages::EMPTY,
            Some(d) if d.name.is_empty() => messages::UNNAMED,
            Some(d) => &d.name,
        })
    }

    /// Where a volume key goes: round all slots and USB, empty slots too.
    pub fn step(&self, up: bool) -> Target {
        let (n, from) = (Target::ALL.len(), self.active.index());
        Target::ALL[if up { from + 1 } else { from + n - 1 } % n]
    }

    pub fn connected(&self, target: Target) -> bool {
        self.hosts[target.index()].connected
    }

    /// A host that leaves takes its braille along.
    pub fn set_connected(&mut self, target: Target, connected: bool) {
        let host = &mut self.hosts[target.index()];
        host.connected = connected;
        if !connected {
            *host = Host::new();
        }
    }

    /// The host used this protocol. True when that is news for this connection.
    pub fn heard(&mut self, target: Target, protocol: Protocol) -> bool {
        self.hosts[target.index()].protocol.replace(protocol) != Some(protocol)
    }

    pub fn protocol(&self, target: Target) -> Option<Protocol> {
        self.hosts[target.index()].protocol
    }

    pub fn set_device_connected(&mut self, address: &str, connected: bool, now: f64) {
        if let Some(slot) = self.slot_of(address) {
            self.set_connected(slot, connected);
            self.hosts[slot.index()].since = now;
        }
    }

    /// Whether a device from a slot may connect by itself: not if screen readers use CONNECTIONS
    /// others, unless we are looking for this one.
    pub fn may_connect(&self, address: &str, now: f64) -> bool {
        let own = self.slot_of(address);
        let others = (0..SLOTS).filter(|&s| own != Some(Target::Slot(s)) && self.hosts[s].in_use(now)).count();
        self.active_address() == Some(address) || others < CONNECTIONS
    }

    /// How much a connected device should stay when one too many comes: 2 for the active
    /// slot's, 1 for one a screen reader uses or that just connected, 0 for one that sits idle.
    pub fn keep(&self, address: &str, now: f64) -> u8 {
        match self.slot_of(address) {
            Some(slot) if slot == self.active => 2,
            Some(slot) => u8::from(self.hosts[slot.index()].in_use(now)),
            None => 0,
        }
    }

    /// The slot to go to for a device that connected by itself. None if it is the active one,
    /// while a PC is in use on USB or another device in the active slot, and while pairing.
    pub fn taken_over_by(&self, address: &str, now: f64) -> Option<Target> {
        let slot = self.slot_of(address)?;
        let in_use = match self.active {
            Target::Usb => self.connected(Target::Usb),
            Target::Slot(s) => self.hosts[s].in_use(now),
        };
        if in_use || self.pairing.is_some() || slot == self.active { None } else { Some(slot) }
    }

    /// Whether a PC that is plugged in may take over: not from a device that is connected,
    /// and not while pairing.
    pub fn usb_may_take_over(&self) -> bool {
        self.active != Target::Usb && !self.connected(self.active) && self.pairing.is_none()
    }

    pub fn cells(&self) -> [u8; 40] {
        self.hosts[self.active.index()].cells
    }

    /// Braille from a host; returns whether it is new, not a repeat or a blinking cursor.
    pub fn write(&mut self, target: Target, offset: usize, data: &[u8]) -> bool {
        let host = &mut self.hosts[target.index()];
        if !std::mem::replace(&mut host.wrote, true) {
            host.cells = [0; 40];
        }
        host.cells[offset..offset + data.len()].copy_from_slice(data);
        host.output.is_new(&host.cells)
    }

    /// The slot becomes the active one, and keeps its device until another has paired.
    pub fn start_pairing(&mut self, slot: usize, now: f64) {
        let before = self.active;
        self.select(Target::Slot(slot));
        self.pairing = Some((before, now + PAIRING_TIME));
    }

    /// Returns whether there was a device in it.
    pub fn empty(&mut self, slot: usize) -> bool {
        self.set_connected(Target::Slot(slot), false);
        let device = self.devices[slot].take();
        self.changed.extend(device.iter().map(|d| d.address.clone()));
        device.is_some()
    }

    pub fn pairing(&self) -> bool {
        self.pairing.is_some()
    }

    /// When the active slot's device is to be looked for, if that is still ahead.
    pub fn look_at(&self, now: f64) -> f64 {
        if self.look_from > now { self.look_from } else { f64::INFINITY }
    }

    pub fn pairing_ends(&self) -> f64 {
        self.pairing.map_or(f64::INFINITY, |p| p.1)
    }

    pub fn pairing_due(&self, now: f64) -> bool {
        self.pairing.is_some_and(|p| now >= p.1)
    }

    /// Back to where it started. Returns whether that ended anything.
    pub fn stop_pairing(&mut self) -> bool {
        let Some((before, _)) = self.pairing else { return false };
        self.select(before);
        true
    }

    /// A device has paired; returns whether we were still waiting for one. A device in
    /// another slot moves: one slot per device.
    pub fn paired(&mut self, address: &str, name: &str, class: u32, key: LinkKey) -> bool {
        let (Target::Slot(slot), Some(_)) = (self.active, self.pairing.take()) else { return false };
        match self.slot_of(address) {
            // Its connection and braille move along.
            Some(old) => {
                let host = std::mem::replace(&mut self.hosts[old.index()], Host::new());
                self.devices[old.index()] = None;
                self.hosts[slot] = host;
            }
            None => self.set_connected(Target::Slot(slot), false),
        }
        // Saved before the old one goes: a power cut leaves both paired, not neither.
        self.changed.push(address.into());
        let before = self.devices[slot].replace(Pairing::new(address, name, class, key));
        self.changed.extend(before.map(|d| d.address));
        true
    }

    /// The device has ended the pairing.
    pub fn remove_device(&mut self, address: &str) {
        if let Some(Target::Slot(slot)) = self.slot_of(address) {
            self.empty(slot);
        }
    }

    /// Returns whether that is news.
    pub fn set_name(&mut self, address: &str, name: &str) -> bool {
        let name = shown_name(name);
        match self.devices.iter_mut().flatten().find(|d| d.address == address && d.name != name) {
            Some(d) => {
                d.name = name;
                self.changed.push(address.into());
                true
            }
            None => false,
        }
    }

    pub fn keys(&self) -> Vec<(String, LinkKey)> {
        self.devices.iter().flatten().map(|d| (d.address.clone(), d.key)).collect()
    }

    /// A device is in one slot at most.
    pub fn slot_of(&self, address: &str) -> Option<Target> {
        (0..SLOTS).find(|&s| self.devices[s].as_ref().is_some_and(|d| d.address == address)).map(Target::Slot)
    }

    /// Of the device in the active slot.
    pub fn active_address(&self) -> Option<&str> {
        let Target::Slot(slot) = self.active else { return None };
        self.devices[slot].as_ref().map(|d| &*d.address)
    }

    pub fn radio_off(&mut self) {
        self.stop_pairing();
        (0..SLOTS).for_each(|s| self.set_connected(Target::Slot(s), false));
    }

    /// For the status line. With USB active only whether the radio is on.
    pub fn bluetooth(&self, radio_on: bool) -> Bluetooth {
        match self.active {
            _ if !radio_on => Bluetooth::Off,
            _ if self.pairing.is_some() => Bluetooth::Pairing,
            Target::Slot(_) if self.connected(self.active) => Bluetooth::Connected,
            Target::Slot(s) if self.devices[s].is_some() => Bluetooth::Paired,
            _ => Bluetooth::On,
        }
    }

    // ---- The file ----

    /// The slots as in our file, as far as their devices are still paired. The other hosts of
    /// `paired` fill the empty ones in their order. Skips what it doesn't understand.
    fn new(file: &str, mut paired: Vec<Pairing>) -> Hosts {
        let mut hosts = Hosts::default();
        for line in file.lines() {
            let mut words = line.split_whitespace();
            let (Some(key), Some(value)) = (words.next(), words.next()) else { continue };
            if key == "active" {
                hosts.active = Target::from_name(value).unwrap_or(Target::Usb);
            } else if let Some(Target::Slot(slot)) = Target::from_name(key) {
                hosts.devices[slot] = paired.iter().position(|p| p.address == value).map(|i| paired.remove(i));
            }
        }
        let mut others = paired.into_iter().filter(Pairing::is_host);
        for slot in hosts.devices.iter_mut().filter(|d| d.is_none()) {
            *slot = others.next();
        }
        // A count only: names and addresses stay out of the log.
        crate::say!("slots: {} filled, {} more hosts paired in stock", hosts.devices.iter().flatten().count(), others.count());
        hosts
    }

    pub fn to_text(&self) -> String {
        let active = self.pairing.map_or(self.active, |p| p.0);
        let mut text = format!("# dumbfw: the connection in use and the device in each Bluetooth slot\nactive {}\n", active.name());
        for (slot, device) in self.devices.iter().enumerate() {
            if let Some(d) = device {
                text += &format!("{} {}\n", Target::Slot(slot).name(), d.address);
            }
        }
        text
    }

    /// Whether there is something to save in stock's files.
    pub fn devices_changed(&self) -> bool {
        !self.changed.is_empty()
    }

    pub fn take_unsaved(&mut self) -> Unsaved {
        let device = |address: String| {
            let pairing = self.devices.iter().flatten().find(|d| d.address == address).cloned();
            (address, pairing)
        };
        let devices = std::mem::take(&mut self.changed).into_iter().map(device).collect();
        Unsaved { text: self.to_text(), chip: self.chip.clone(), devices }
    }

    /// Saving failed.
    pub fn put_back(&mut self, unsaved: Unsaved) {
        self.changed.extend(unsaved.devices.into_iter().map(|d| d.0));
    }

    /// Also returns the text of our file. If that or stock's pairings can't be read it is an
    /// error: saving would lose the slots.
    pub fn load(part: &str) -> Result<(Hosts, String), String> {
        partition::read(part, |dir| {
            let file = partition::read_text_if_there(&format!("{dir}/{FILE}"), FILE_MAX)?.unwrap_or_else(|| Hosts::default().to_text());
            Ok((Hosts::new(&file, stock_bluez::pairings(dir)?), file))
        })?
    }
}

/// What a save writes.
#[derive(Clone, Default)]
pub struct Unsaved {
    /// Our own file.
    pub text: String,
    chip: String,
    /// By address, as they are to be in stock; None: not paired any more.
    devices: Vec<(String, Option<Pairing>)>,
}

impl Unsaved {
    /// Stock's files first: without them a slot is empty at the next start. Returns the files
    /// written, with their text.
    fn write(&self, dir: &str) -> Result<Vec<(String, String)>, String> {
        let mut files = Vec::new();
        for (address, device) in &self.devices {
            match device {
                Some(pairing) => files.extend(stock_bluez::store(dir, &self.chip, pairing)?),
                None => stock_bluez::remove(dir, address)?,
            }
        }
        let paired: Vec<_> = self.devices.iter().filter_map(|d| d.1.as_ref()).collect();
        files.extend(stock_bluez::list(dir, &paired));
        let path = format!("{dir}/{FILE}");
        let text = partition::replace(&path, FILE_MAX, |old| Ok((self.text != old).then(|| self.text.clone())))?;
        files.extend(text.map(|t| (path, t)));
        Ok(files)
    }
}

/// `unsaved` is asked for when it is our turn, so the last of two saves writes the newest.
pub fn save(part: &str, unsaved: impl FnOnce() -> Unsaved) -> Result<(), String> {
    partition::change_files(part, |dir| unsaved().write(dir))
}

/// For an uninstall.
pub fn delete(part: &str) -> Result<(), String> {
    partition::change_files(part, |dir| delete_in(dir).map(|_| Vec::new()))
}

fn delete_in(dir: &str) -> Result<(), String> {
    match std::fs::remove_file(format!("{dir}/{FILE}")) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Target::{Slot, Usb};

    const A: &str = "00:00:5E:00:53:01";
    const B: &str = "00:00:5E:00:53:02";
    const LAPTOP: u32 = 0x2e410c;
    const KEY: LinkKey = LinkKey { kind: 7, value: [0xab; 16] };

    fn paired(address: &str, name: &str) -> Pairing {
        Pairing::new(address, name, LAPTOP, KEY)
    }

    #[test]
    fn an_uninstall_deletes_only_our_file() {
        let dir = std::env::temp_dir().join(format!("dumbfw-delete-{}", std::process::id()));
        let (ours, stocks) = (dir.join(FILE), dir.join("userprofile/settings"));
        std::fs::create_dir_all(dir.join("userprofile")).unwrap();
        for file in [&ours, &stocks] {
            std::fs::write(file, "x").unwrap();
        }
        // The second time it isn't there any more.
        for _ in 0..2 {
            assert_eq!(delete_in(dir.to_str().unwrap()), Ok(()));
            assert!(!ours.exists() && stocks.exists());
        }
        std::fs::remove_file(&stocks).unwrap();
        std::fs::create_dir(&ours).unwrap();
        assert!(delete_in(dir.to_str().unwrap()).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn with_device(slot: usize) -> Hosts {
        let mut h = Hosts::default();
        h.devices[slot] = Some(paired(A, "My PC"));
        h
    }

    #[test]
    fn volume_goes_round_all_slots() {
        let mut h = Hosts::default();
        let mut go = |up| {
            h.select(h.step(up));
            h.active()
        };
        assert_eq!([go(true), go(true), go(true)], [Slot(0), Slot(1), Slot(2)]);
        assert_eq!([go(true), go(true), go(true)], [Slot(3), Slot(4), Usb]);
        assert_eq!([go(false), go(false)], [Slot(4), Slot(3)]);
        assert_eq!((Hosts::default().step(true), Hosts::default().step(false)), (Slot(0), Slot(4)));
    }

    #[test]
    fn follows_the_protocol_the_host_uses() {
        let mut h = Hosts::default();
        h.set_connected(Usb, true);
        assert_eq!(h.protocol(Usb), None);
        assert!(h.heard(Usb, Protocol::HumanWare));
        assert!(!h.heard(Usb, Protocol::HumanWare));
        assert!(h.heard(Usb, Protocol::Standard));
        assert_eq!(h.protocol(Usb), Some(Protocol::Standard));
        h.set_connected(Usb, false);
        assert_eq!(h.protocol(Usb), None);
    }

    #[test]
    fn looks_for_the_device_once_settled() {
        let mut h = with_device(1);
        h.select_from(Slot(1), 13.0);
        assert_eq!((h.wanted_address(12.9), h.wanted_address(13.0)), (None, Some(A)));
        assert_eq!((h.look_at(12.9), h.look_at(13.0)), (13.0, f64::INFINITY));
        h.select(Slot(1));
        assert_eq!(h.wanted_address(0.0), Some(A));
    }

    #[test]
    fn each_host_keeps_its_braille() {
        let mut h = with_device(0);
        h.set_connected(Usb, true);
        h.set_connected(Slot(0), true);
        assert_eq!(h.cells(), text_cells(messages::BRAILLE_DISPLAY));
        assert!(h.write(Usb, 0, &[1, 2]) && h.write(Slot(0), 1, &[3]));
        assert!(!h.write(Usb, 0, &[1, 2]));
        assert_eq!(h.cells()[..3], [1, 2, 0]);
        h.select(Slot(0));
        assert_eq!(h.cells()[..3], [0, 3, 0]);
        h.set_connected(Slot(0), false);
        assert_eq!(h.cells(), text_cells(messages::BRAILLE_DISPLAY));
        h.select(Usb);
        assert_eq!(h.cells()[..3], [1, 2, 0]);
        // The same braille on a new connection is news.
        h.set_connected(Usb, false);
        h.set_connected(Usb, true);
        assert!(h.write(Usb, 0, &[1, 2]) && !h.write(Usb, 0, &[1, 2]));
    }

    #[test]
    fn usb_takes_over_only_from_an_idle_slot() {
        let mut h = with_device(0);
        assert!(!h.usb_may_take_over()); // it is USB already
        h.select(Slot(0));
        assert!(h.usb_may_take_over());
        h.set_connected(Slot(0), true);
        assert!(!h.usb_may_take_over());
        h.start_pairing(1, 0.0);
        assert!(!h.usb_may_take_over());
    }

    #[test]
    fn pairing() {
        let mut h = with_device(3);
        h.set_connected(Slot(3), true);
        h.select(Slot(3));
        h.start_pairing(3, 10.0);
        assert_eq!((h.active(), h.connected(Slot(3)), h.bluetooth(true)), (Slot(3), true, Bluetooth::Pairing));
        assert_eq!(h.pairing_ends(), 190.0);
        assert!(!h.pairing_due(189.0) && h.pairing_due(190.0));
        assert!(h.stop_pairing() && !h.stop_pairing() && !h.pairing_due(190.0));
        assert_eq!(h.pairing_ends(), f64::INFINITY);
        assert_eq!(h.bluetooth(true), Bluetooth::Connected); // still the old device
        assert!(!h.paired(B, "PC", LAPTOP, KEY)); // too late
        assert_eq!(h.slot_of(B), None);
        h.start_pairing(3, 200.0);
        assert!(h.paired(B, " Zoë's\nphone ", LAPTOP, KEY));
        assert_eq!(h.device_name(), Some("Zoë's phone"));
        assert_eq!((h.pairing(), h.bluetooth(true)), (false, Bluetooth::Paired));
    }

    #[test]
    fn pairing_that_stops_goes_back() {
        for before in [Usb, Slot(0), Slot(3)] {
            let mut h = with_device(0);
            h.select(before);
            let saved = h.to_text();
            h.start_pairing(3, 0.0);
            assert_eq!((h.active(), h.to_text()), (Slot(3), saved));
            assert!(h.stop_pairing());
            assert_eq!(h.active(), before);
            h.start_pairing(3, 0.0);
            h.radio_off();
            assert_eq!((h.active(), h.pairing()), (before, false));
        }
    }

    #[test]
    fn an_emptied_slot_stays_active_without_its_device_and_key() {
        let mut h = Hosts::default();
        for (slot, address) in [(0, A), (1, B)] {
            h.start_pairing(slot, 0.0);
            assert!(h.paired(address, "PC", LAPTOP, KEY));
        }
        h.set_device_connected(B, true, 1.0);
        assert!(h.empty(1) && !h.empty(1));
        assert_eq!((h.active(), h.connected(Slot(1)), h.device_name()), (Slot(1), false, Some(messages::EMPTY)));
        assert_eq!((h.keys().len(), h.slot_of(A), h.slot_of(B)), (1, Some(Slot(0)), None));
    }

    #[test]
    fn keys_stay_as_long_as_a_slot_has_the_device() {
        let mut h = Hosts::default();
        for (slot, address) in [(0, A), (1, B), (2, A)] {
            h.start_pairing(slot, 0.0);
            assert!(h.paired(address, "PC", LAPTOP, KEY));
        }
        let known = |h: &Hosts| h.keys().iter().map(|k| k.0.clone()).collect::<Vec<_>>();
        assert_eq!((known(&h), h.active_address()), (vec![B.into(), A.into()], Some(A)));
        // Paired again in another slot: it moved.
        assert_eq!((h.slot_of(A), h.devices[0].is_none()), (Some(Slot(2)), true));
        h.start_pairing(0, 0.0);
        assert_eq!((known(&h).len(), h.active_address()), (2, None));
        h.set_device_connected(A, true, 50.0);
        h.write(Slot(2), 0, &[1]);
        assert!(h.paired(A, "PC", LAPTOP, KEY) && h.connected(Slot(0))); // it already was
        assert_eq!((h.slot_of(A), h.connected(Slot(2))), (Some(Slot(0)), false));
        // Its braille and time move along: with another slot active it is in use, not the
        // first to go.
        assert_eq!((h.hosts[0].wrote, h.hosts[0].since, h.hosts[2].wrote), (true, 50.0, false));
        h.select(Slot(1));
        assert_eq!(h.keep(A, 100.0), 1);
        h.select(Slot(0));
        assert!(h.set_name(A, "laptop") && !h.set_name(A, "laptop") && !h.set_name("", "x"));
        assert_eq!(h.device_name(), Some("laptop"));
        h.remove_device(A);
        assert_eq!((known(&h), h.connected(Slot(0)), h.slot_of(A)), (vec![B.to_string()], false, None));
        // The old device goes once another has paired, and isn't looked for meanwhile.
        h.set_device_connected(B, true, 60.0);
        h.select(Slot(1));
        h.start_pairing(1, 0.0);
        assert_eq!((known(&h), h.wanted_address(60.0)), (vec![B.to_string()], None));
        assert!(h.stop_pairing() && h.wanted_address(60.0) == Some(B));
        h.start_pairing(1, 0.0);
        assert!(h.paired(A, "PC", LAPTOP, KEY));
        assert_eq!((known(&h), h.slot_of(B), h.connected(Slot(1))), (vec![A.to_string()], None, false));
    }

    #[test]
    fn pairing_the_same_device_again_replaces_its_key() {
        let mut h = Hosts::default();
        let new = LinkKey { value: [0xcd; 16], ..KEY };
        for key in [KEY, new] {
            h.start_pairing(0, 0.0);
            assert!(h.paired(A, "PC", LAPTOP, key));
            h.set_device_connected(A, true, 50.0);
            h.write(Slot(0), 0, &[1]);
        }
        assert!(h.keys() == [(A.to_string(), new)]);
        // The connection it pairs over stays, with its braille.
        h.start_pairing(0, 60.0);
        assert!(h.paired(A, "PC", LAPTOP, KEY));
        assert_eq!((h.slot_of(A), h.connected(Slot(0)), h.cells()[0]), (Some(Slot(0)), true, 1));
    }

    #[test]
    fn pairing_goes_on_when_the_old_device_leaves_or_unpairs() {
        let mut h = Hosts::default();
        h.start_pairing(3, 0.0);
        assert!(h.paired(A, "PC", LAPTOP, KEY));
        h.select(Usb);
        h.set_device_connected(A, true, 5.0);
        h.start_pairing(3, 10.0);
        h.set_device_connected(A, false, 11.0);
        h.remove_device(A);
        assert_eq!((h.active(), h.pairing_ends()), (Slot(3), 190.0));
        assert!(h.to_text().contains("active usb") && !h.to_text().contains(A));
        assert!(h.paired(A, "PC", LAPTOP, KEY) && h.active_address() == Some(A));
    }

    #[test]
    fn devices_that_connect_by_themselves() {
        let mut h = Hosts::default();
        const C: &str = "00:00:5E:00:53:0C";
        const D: &str = "00:00:5E:00:53:0D";
        for (slot, address) in [(0, A), (1, B), (3, C), (4, D)] {
            h.start_pairing(slot, 0.0);
            h.paired(address, "PC", LAPTOP, KEY);
        }
        h.select(Usb); // not connected: nobody in use
        assert!(h.may_connect(A, 100.0) && h.may_connect(B, 100.0));
        assert_eq!((h.taken_over_by(A, 100.0), h.taken_over_by(B, 100.0)), (Some(Slot(0)), Some(Slot(1))));
        h.set_device_connected(A, true, 100.0);
        assert!(h.connected(Slot(0)));
        assert!(h.may_connect(A, 110.0)); // again: the old connection may be dead
        // Room for two more, in the background.
        assert!(h.may_connect(B, 110.0) && h.may_connect(C, 110.0));
        h.set_device_connected(B, true, 110.0);
        h.set_device_connected(C, true, 110.0);
        // Nor from one that may still start to use it.
        h.select(Slot(1));
        assert_eq!((h.taken_over_by(D, 120.0), h.taken_over_by(D, 141.0)), (None, Some(Slot(4))));
        h.select(Usb);
        // A fourth: their screen readers get some time to start, and then keep the connections.
        assert!(!h.may_connect(D, 120.0) && h.may_connect(D, 141.0));
        h.write(Slot(0), 0, &[1]);
        h.write(Slot(3), 0, &[1]);
        assert!(h.may_connect(D, 141.0));
        // If one has to go for D: B, idle, before A and C, in use.
        assert_eq!((h.keep(A, 141.0), h.keep(B, 141.0), h.keep(C, 141.0), h.keep(D, 141.0)), (1, 0, 1, 0));
        h.write(Slot(1), 0, &[1]);
        assert!(!h.may_connect(D, 141.0));
        h.select(Slot(1)); // now we want it
        assert_eq!((h.keep(A, 141.0), h.keep(B, 141.0)), (1, 2));
        assert!(h.may_connect(B, 131.0));
        assert_eq!(h.taken_over_by(B, 131.0), None);
        // Not from a device in use: let in while the reader was free, it may not take over.
        // Slot 2 is empty, so there it may.
        h.select(Slot(2));
        assert_eq!(h.taken_over_by(B, 131.0), Some(Slot(1)));
        h.select(Slot(0));
        assert_eq!(h.taken_over_by(B, 131.0), None);
        h.select(Usb);
        assert_eq!(h.taken_over_by(B, 131.0), Some(Slot(1)));
        h.set_connected(Usb, true);
        assert_eq!(h.taken_over_by(B, 131.0), None);
        h.start_pairing(2, 200.0); // empty, so only the pairing keeps it out
        assert_eq!(h.taken_over_by(B, 200.0), None);
    }

    #[test]
    fn symbols() {
        let mut h = with_device(0);
        assert_eq!((h.bluetooth(false), h.bluetooth(true)), (Bluetooth::Off, Bluetooth::On));
        h.select(Slot(0));
        assert_eq!((h.bluetooth(false), h.bluetooth(true)), (Bluetooth::Off, Bluetooth::Paired));
        h.set_connected(Slot(0), true);
        assert_eq!(h.bluetooth(true), Bluetooth::Connected);
        h.radio_off();
        assert_eq!(h.bluetooth(true), Bluetooth::Paired);
    }

    fn in_slots(h: &Hosts) -> [&str; SLOTS] {
        std::array::from_fn(|s| h.devices[s].as_ref().map_or("", |d| &d.name))
    }

    #[test]
    fn there_and_back_in_the_file() {
        let mut h = with_device(0);
        h.devices[4] = Some(paired(B, ""));
        h.select(Slot(4));
        assert_eq!(h.device_name(), Some("unnamed"));
        let text = h.to_text();
        assert!(text.ends_with(&format!("\nactive bt5\nbt1 {A}\nbt5 {B}\n")));
        let back = Hosts::new(&text, vec![paired(B, ""), paired(A, " My\nPC")]);
        assert!(back.active == h.active && back.devices == h.devices);
    }

    #[test]
    fn what_is_no_longer_paired_leaves_its_slot() {
        let h = Hosts::new(&format!("active bt2\nbt2 {B}\nbt4 {A}\n"), vec![paired(A, "PC")]);
        assert_eq!((h.active(), h.device_name(), in_slots(&h)), (Slot(1), Some("empty"), ["", "", "", "PC", ""]));
        assert!(!h.devices_changed(), "nothing to remove in stock");
    }

    #[test]
    fn empty_slots_get_the_other_hosts() {
        let host = |i: u8| paired(&format!("00:00:5E:00:53:1{i}"), &format!("host {i}"));
        let headset = |address| Pairing { class: 0x240404, ..paired(address, "headset") };
        let all = || [headset(A)].into_iter().chain((1..=6).map(host)).collect::<Vec<_>>();
        let h = Hosts::new("", all());
        assert_eq!((h.active(), in_slots(&h)), (Usb, ["host 1", "host 2", "host 3", "host 4", "host 5"]));
        // Those in a slot keep it, whatever they are.
        let h = Hosts::new(&format!("bt2 {A}\nbt3 00:00:5E:00:53:16\n"), all());
        assert_eq!(in_slots(&h), ["host 1", "headset", "host 6", "host 2", "host 3"]);
    }

    #[test]
    fn odd_files() {
        let h = Hosts::new(&format!("active bt9\nbt1 hello\nusb {A}\nbt2\n\u{0}"), Vec::new());
        assert_eq!((h.active(), in_slots(&h)), (Usb, [""; SLOTS]));
        // A device is in one slot.
        let twice = Hosts::new(&format!("bt3 {A}\nbt2 {A}"), vec![paired(A, "PC")]);
        assert_eq!(in_slots(&twice), ["", "", "PC", "", ""]);
        // From before, when names and keys were in it too.
        let old = Hosts::new(&format!("active bt1\nbt1 {A} My PC\nkey {A} {} 7 0\n", "00".repeat(16)), vec![paired(A, "PC")]);
        assert!(old.active_address() == Some(A) && old.keys() == [(A.to_string(), KEY)]);
    }

    #[test]
    fn saved_in_stock_too() {
        let dir = &std::env::temp_dir().join(format!("dumbfw-hosts-{}", std::process::id())).to_str().unwrap().to_string();
        std::fs::create_dir_all(format!("{dir}/userprofile")).unwrap();
        let start = || {
            let file = std::fs::read_to_string(format!("{dir}/{FILE}")).unwrap();
            Hosts::new(&file, stock_bluez::pairings(dir).unwrap())
        };
        let mut h = Hosts { chip: "00:00:5E:00:53:FF".into(), ..Hosts::default() };
        let pair = |h: &mut Hosts, slot, address, name| {
            h.start_pairing(slot, 0.0);
            assert!(h.paired(address, name, LAPTOP, KEY) && h.devices_changed());
        };
        pair(&mut h, 1, A, "PC\n");
        pair(&mut h, 3, B, "phone");
        std::fs::create_dir_all(format!("{dir}/wirelessprofile")).unwrap();
        std::fs::write(format!("{dir}/wirelessprofile/known_hid_devices.json"), "{\"devices\":[]}").unwrap();
        // Both devices, stock's list once, and ours.
        assert_eq!(h.take_unsaved().write(dir).unwrap().len(), 4);
        assert!(!h.devices_changed() && start().devices == h.devices && start().active() == Slot(3));
        // Only what changed is written: here not our own file.
        assert!(h.set_name(A, "laptop"));
        assert_eq!(h.take_unsaved().write(dir).unwrap().len(), 1);
        assert_eq!(in_slots(&start()), ["", "laptop", "", "phone", ""]);
        // Moved, over another one: that is gone in stock too. A save that failed comes again.
        pair(&mut h, 3, A, "laptop");
        let failed = h.take_unsaved();
        h.put_back(failed);
        assert!(h.devices_changed());
        h.take_unsaved().write(dir).unwrap();
        assert_eq!((in_slots(&start()), stock_bluez::pairings(dir).unwrap().len()), (["", "", "", "laptop", ""], 1));
        // Paired and gone before it was saved.
        pair(&mut h, 0, B, "phone");
        h.remove_device(B);
        h.empty(3);
        h.take_unsaved().write(dir).unwrap();
        assert!(stock_bluez::pairings(dir).unwrap().is_empty() && in_slots(&start()) == [""; SLOTS]);
        // When stock's files can't be written, ours stays as it was.
        std::fs::write(format!("{dir}/wirelessprofile/lib/bluetooth/{}/{A}", h.chip), "").unwrap();
        pair(&mut h, 2, A, "PC");
        assert!(h.take_unsaved().write(dir).is_err() && start().active() == Slot(0));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
