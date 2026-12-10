// SPDX-License-Identifier: MIT
//! What the display can belong to: five Bluetooth slots and USB. Each keeps its own braille,
//! so that switching shows it at once. Times are in seconds, as from `now()`.

use crate::sleep::HostOutput;
use crate::status::Bluetooth;
use crate::{partition, text_cells};

pub const SLOTS: usize = 5;
/// On the cells while connected, until the screen reader sends braille.
pub const FALLBACK: &str = "braille display";
/// Bluetooth devices connected at a time.
pub const CONNECTIONS: usize = 1;
/// A screen reader gets this long to send braille. Until then its connection counts as in use.
const SETTLING: f64 = 30.0;
/// Pairing stops by itself after this.
const PAIRING_TIME: f64 = 180.0;

/// Ours, next to stock's settings. Stock has no slots: its own list of devices keeps only
/// the fields stock knows.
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
    cells: [u8; 40], // its braille, or FALLBACK until it sends any
    wrote: bool,
    output: HostOutput,
}

impl Host {
    fn new() -> Host {
        let cells = text_cells(FALLBACK);
        Host { connected: false, since: 0.0, cells, wrote: false, output: HostOutput::new(cells) }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Device {
    address: String,
    name: String,
}

impl Device {
    /// On one line of the file, whatever the device calls itself.
    fn new(address: &str, name: &str) -> Device {
        let name: String = name.chars().filter(|c| !c.is_control()).take(80).collect();
        Device { address: address.into(), name: name.trim().into() }
    }
}

/// What both sides know after pairing, as the kernel gives it.
#[derive(Clone, Copy, PartialEq)]
pub struct LinkKey {
    pub kind: u8,
    pub value: [u8; 16],
    pub pin_len: u8,
}

impl LinkKey {
    fn to_text(self) -> String {
        let hex: String = self.value.iter().map(|b| format!("{b:02X}")).collect();
        format!("{hex} {} {}", self.kind, self.pin_len)
    }

    fn from_text(text: &str) -> Option<LinkKey> {
        let mut words = text.split(' ');
        let hex = words.next().filter(|h| h.len() == 32 && h.bytes().all(|b| b.is_ascii_hexdigit()))?;
        let mut value = [0; 16];
        for (i, b) in value.iter_mut().enumerate() {
            *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()?;
        }
        Some(LinkKey { value, kind: words.next()?.parse().ok()?, pin_len: words.next()?.parse().ok()? })
    }
}

pub struct Hosts {
    active: Target,
    hosts: [Host; SLOTS + 1],
    /// Paired with each slot. One device can be in several slots.
    devices: [Option<Device>; SLOTS],
    /// Of the devices in the slots, by address.
    keys: Vec<(String, LinkKey)>,
    /// The slot, which is then the active one, and when it ends.
    pairing: Option<(usize, f64)>,
}

impl Default for Hosts {
    fn default() -> Hosts {
        Hosts { active: Target::Usb, hosts: std::array::from_fn(|_| Host::new()), devices: Default::default(), keys: Vec::new(), pairing: None }
    }
}

impl Hosts {
    pub fn active(&self) -> Target {
        self.active
    }

    pub fn select(&mut self, target: Target) {
        self.active = target;
        self.pairing = None;
    }

    /// Name of the device in the active slot; None for USB.
    pub fn device_name(&self) -> Option<&str> {
        let Target::Slot(slot) = self.active else { return None };
        Some(match &self.devices[slot] {
            None => "empty",
            Some(d) if d.name.is_empty() => "unnamed",
            Some(d) => &d.name,
        })
    }

    /// Where a volume key goes: round, past the slots without a device.
    pub fn step(&self, up: bool) -> Target {
        let (n, from) = (Target::ALL.len(), self.active.index());
        (1..=n)
            .map(|i| Target::ALL[if up { from + i } else { from + n - i } % n])
            .find(|t| match t {
                Target::Slot(s) => self.devices[*s].is_some(),
                Target::Usb => true,
            })
            .unwrap_or(Target::Usb)
    }

    pub fn connected(&self, target: Target) -> bool {
        self.hosts[target.index()].connected
    }

    /// A host that leaves takes its braille along.
    pub fn set_connected(&mut self, target: Target, connected: bool) {
        let host = &mut self.hosts[target.index()];
        host.connected = connected;
        if !connected {
            (host.cells, host.wrote) = (text_cells(FALLBACK), false);
        }
    }

    /// In every slot it is in.
    pub fn set_device_connected(&mut self, address: &str, connected: bool, now: f64) {
        for slot in self.slots_of(address) {
            self.set_connected(slot, connected);
            self.hosts[slot.index()].since = now;
        }
    }

    /// Whether a device from a slot may connect by itself: not if a screen reader uses another
    /// one, unless we are looking for this one.
    pub fn may_connect(&self, address: &str, now: f64) -> bool {
        let mut others: Vec<&str> = (0..SLOTS)
            .filter(|&s| self.hosts[s].connected && (self.hosts[s].wrote || now - self.hosts[s].since < SETTLING))
            .filter_map(|s| self.devices[s].as_ref().map(|d| d.address.as_str()))
            .filter(|a| *a != address)
            .collect();
        others.dedup();
        self.active_address() == Some(address) || others.len() < CONNECTIONS
    }

    /// The slot to go to for a device that connected by itself. None if it is the active one,
    /// while a PC is in use on USB, and while pairing.
    pub fn taken_over_by(&self, address: &str) -> Option<Target> {
        let slots = self.slots_of(address);
        let usb = self.active == Target::Usb && self.connected(Target::Usb);
        if usb || self.pairing.is_some() || slots.contains(&self.active) { None } else { slots.first().copied() }
    }

    /// Whether a PC that is plugged in may take over: not from a device that is connected,
    /// and not while pairing.
    pub fn usb_may_take_over(&self) -> bool {
        self.active != Target::Usb && !self.connected(self.active) && self.pairing.is_none()
    }

    /// The active host's braille.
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

    /// The slot becomes the active one, and loses the device it had.
    pub fn start_pairing(&mut self, slot: usize, now: f64) {
        self.select(Target::Slot(slot));
        self.set_connected(self.active, false);
        self.devices[slot] = None;
        self.forget_keys();
        self.pairing = Some((slot, now + PAIRING_TIME));
    }

    pub fn pairing(&self) -> bool {
        self.pairing.is_some()
    }

    pub fn pairing_due(&self, now: f64) -> bool {
        self.pairing.is_some_and(|p| now >= p.1)
    }

    /// Returns whether that ended anything.
    pub fn stop_pairing(&mut self) -> bool {
        self.pairing.take().is_some()
    }

    /// A device has paired; returns whether we were still waiting for one.
    pub fn paired(&mut self, address: &str, name: &str, key: LinkKey) -> bool {
        let Some((slot, _)) = self.pairing.take() else { return false };
        let connected = self.slots_of(address).first().is_some_and(|&s| self.connected(s));
        self.devices[slot] = Some(Device::new(address, name));
        self.set_connected(Target::Slot(slot), connected);
        self.keys.retain(|k| k.0 != address);
        self.keys.push((address.into(), key));
        true
    }

    fn forget_keys(&mut self) {
        let devices = &self.devices;
        self.keys.retain(|k| devices.iter().flatten().any(|d| d.address == k.0));
    }

    /// The device has ended the pairing.
    pub fn remove_device(&mut self, address: &str) {
        for slot in self.slots_of(address) {
            self.set_connected(slot, false);
            self.devices[slot.index()] = None;
        }
        self.forget_keys();
    }

    /// Returns whether that is news.
    pub fn set_name(&mut self, address: &str, name: &str) -> bool {
        let new = Device::new(address, name);
        let mut changed = false;
        for d in self.devices.iter_mut().flatten().filter(|d| d.address == address && **d != new) {
            (*d, changed) = (new.clone(), true);
        }
        changed
    }

    pub fn keys(&self) -> &[(String, LinkKey)] {
        &self.keys
    }

    /// Every slot this device is in.
    pub fn slots_of(&self, address: &str) -> Vec<Target> {
        (0..SLOTS).filter(|&s| self.devices[s].as_ref().is_some_and(|d| d.address == address)).map(Target::Slot).collect()
    }

    /// Of the device in the active slot, if we have its key.
    pub fn active_address(&self) -> Option<&str> {
        let Target::Slot(slot) = self.active else { return None };
        let address = &self.devices[slot].as_ref()?.address;
        self.keys.iter().any(|k| k.0 == *address).then_some(address)
    }

    pub fn radio_off(&mut self) {
        self.pairing = None;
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

    /// Skips what it doesn't understand.
    fn from_text(text: &str) -> Hosts {
        let mut hosts = Hosts::default();
        for line in text.lines() {
            let Some((key, value)) = line.trim().split_once(' ') else { continue };
            let (address, name) = value.split_once(' ').unwrap_or((value, ""));
            match (key, Target::from_name(key)) {
                ("key", _) if is_address(address) => hosts.keys.extend(LinkKey::from_text(name).map(|k| (address.to_string(), k))),
                ("active", _) => hosts.active = Target::from_name(value).unwrap_or(Target::Usb),
                (_, Some(Target::Slot(s))) if is_address(address) => hosts.devices[s] = Some(Device::new(address, name)),
                _ => {}
            }
        }
        hosts.forget_keys();
        hosts
    }

    pub fn to_text(&self) -> String {
        let mut text = format!("# dumbfw: the connection in use and the device in each Bluetooth slot\nactive {}\n", self.active.name());
        for (slot, device) in self.devices.iter().enumerate() {
            if let Some(d) = device {
                text += format!("{} {} {}", Target::Slot(slot).name(), d.address, d.name).trim_end();
                text += "\n";
            }
        }
        for (address, key) in &self.keys {
            text += &format!("key {address} {}\n", key.to_text());
        }
        text
    }

    /// Never fails: without a file it is USB and empty slots.
    pub fn load(part: &str) -> Hosts {
        let text = partition::read(part, |dir| partition::read_text(&format!("{dir}/{FILE}"), FILE_MAX));
        Hosts::from_text(&text.and_then(|t| t).unwrap_or_default())
    }
}

/// `text` is asked for when it is our turn, so the last of two saves writes the newest.
pub fn save(part: &str, text: impl FnOnce() -> String) -> Result<(), String> {
    partition::replace_file(part, FILE, FILE_MAX, |old| {
        let new = text();
        Ok((new != old).then_some(new))
    })
}

fn is_address(s: &str) -> bool {
    s.len() == 17 && s.bytes().enumerate().all(|(i, b)| if i % 3 == 2 { b == b':' } else { b.is_ascii_hexdigit() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use Target::{Slot, Usb};

    const A: &str = "00:00:5E:00:53:01";

    const B: &str = "00:00:5E:00:53:02";
    const KEY: LinkKey = LinkKey { kind: 7, value: [0xab; 16], pin_len: 0 };

    fn with_devices(slots: &[usize]) -> Hosts {
        let mut h = Hosts::default();
        slots.iter().for_each(|&s| h.devices[s] = Some(Device::new(A, "My PC")));
        h
    }

    #[test]
    fn volume_goes_round_past_empty_slots() {
        let mut h = with_devices(&[1, 3]);
        let mut go = |up| {
            h.select(h.step(up));
            h.active()
        };
        assert_eq!([go(true), go(true), go(true), go(true)], [Slot(1), Slot(3), Usb, Slot(1)]);
        assert_eq!([go(false), go(false), go(false)], [Usb, Slot(3), Slot(1)]);
        h.select(Slot(2)); // an empty one
        assert_eq!((h.step(true), h.step(false)), (Slot(3), Slot(1)));
        assert_eq!((Hosts::default().step(true), Hosts::default().step(false)), (Usb, Usb));
    }

    #[test]
    fn each_host_keeps_its_braille() {
        let mut h = with_devices(&[0]);
        h.set_connected(Usb, true);
        h.set_connected(Slot(0), true);
        assert_eq!(h.cells(), text_cells(FALLBACK));
        assert!(h.write(Usb, 0, &[1, 2]) && h.write(Slot(0), 1, &[3]));
        assert!(!h.write(Usb, 0, &[1, 2]));
        assert_eq!(h.cells()[..3], [1, 2, 0]);
        h.select(Slot(0));
        assert_eq!(h.cells()[..3], [0, 3, 0]);
        h.set_connected(Slot(0), false);
        assert_eq!(h.cells(), text_cells(FALLBACK));
        h.select(Usb);
        assert_eq!(h.cells()[..3], [1, 2, 0]);
    }

    #[test]
    fn usb_takes_over_only_from_an_idle_slot() {
        let mut h = with_devices(&[0]);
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
        let mut h = with_devices(&[3, 4]);
        h.set_connected(Slot(3), true);
        h.start_pairing(3, 10.0);
        assert_eq!((h.active(), h.connected(Slot(3)), h.bluetooth(true)), (Slot(3), false, Bluetooth::Pairing));
        assert!(!h.pairing_due(189.0) && h.pairing_due(190.0));
        assert!(h.stop_pairing() && !h.stop_pairing() && !h.pairing_due(190.0));
        assert_eq!(h.bluetooth(true), Bluetooth::On); // the old device is gone
        assert!(h.devices[4].is_some()); // but not from another slot
        assert!(!h.paired(A, "PC", KEY)); // too late
        assert!(h.devices[3].is_none());
        assert_eq!(h.device_name(), Some("empty"));
        h.start_pairing(3, 200.0);
        assert!(h.paired(A, " Zoë's\nphone ", KEY));
        assert_eq!(h.device_name(), Some("Zoë'sphone"));
        assert_eq!((h.pairing(), h.bluetooth(true)), (false, Bluetooth::Paired));
    }

    #[test]
    fn keys_stay_as_long_as_a_slot_has_the_device() {
        let mut h = Hosts::default();
        for (slot, address) in [(0, A), (1, B), (2, A)] {
            h.start_pairing(slot, 0.0);
            assert!(h.paired(address, "PC", KEY));
        }
        let known = |h: &Hosts| h.keys().iter().map(|k| k.0.clone()).collect::<Vec<_>>();
        assert_eq!((known(&h), h.active_address()), (vec![B.into(), A.into()], Some(A)));
        assert_eq!(h.slots_of(A), [Slot(0), Slot(2)]);
        let back = Hosts::from_text(&h.to_text());
        assert!(back.keys == h.keys && back.devices == h.devices);
        h.start_pairing(0, 0.0);
        assert_eq!((known(&h).len(), h.active_address()), (2, None));
        h.set_connected(Slot(2), true);
        assert!(h.paired(A, "PC", KEY) && h.connected(Slot(0))); // it already was
        assert!(h.set_name(A, "laptop") && !h.set_name(A, "laptop") && !h.set_name("", "x"));
        assert_eq!(h.device_name(), Some("laptop"));
        h.remove_device(A);
        assert_eq!((known(&h), h.connected(Slot(0)), h.slots_of(A)), (vec![B.to_string()], false, vec![]));
        h.start_pairing(1, 0.0);
        assert!(h.keys().is_empty());
        // Without a key, or with a damaged one, there is nothing to connect with.
        let odd = Hosts::from_text(&format!("active bt1\nbt1 {A} PC\nkey {A} ABC 7 0\nkey {B} {} 7 0\n", "00".repeat(16)));
        assert_eq!((odd.active_address(), odd.keys().len()), (None, 0));
    }

    #[test]
    fn devices_that_connect_by_themselves() {
        let mut h = Hosts::default();
        for (slot, address) in [(0, A), (1, B), (2, A)] {
            h.start_pairing(slot, 0.0);
            h.paired(address, "PC", KEY);
        }
        h.select(Slot(4));
        assert!(h.may_connect(A, 100.0) && h.may_connect(B, 100.0));
        assert_eq!((h.taken_over_by(A), h.taken_over_by(B)), (Some(Slot(0)), Some(Slot(1))));
        h.set_device_connected(A, true, 100.0);
        assert!(h.connected(Slot(0)) && h.connected(Slot(2)));
        assert!(h.may_connect(A, 110.0)); // again: the old connection may be dead
        // Its screen reader gets some time to start, and then keeps the connection.
        assert!(!h.may_connect(B, 110.0) && h.may_connect(B, 131.0));
        h.write(Slot(0), 0, &[1]);
        assert!(!h.may_connect(B, 131.0));
        h.select(Slot(1)); // now we want it
        assert!(h.may_connect(B, 131.0));
        assert_eq!(h.taken_over_by(B), None);
        h.select(Slot(2));
        assert_eq!(h.taken_over_by(A), None); // also in this slot
        h.select(Usb);
        assert_eq!(h.taken_over_by(B), Some(Slot(1)));
        h.set_connected(Usb, true);
        assert_eq!(h.taken_over_by(B), None);
        h.start_pairing(3, 200.0);
        assert_eq!(h.taken_over_by(B), None);
    }

    #[test]
    fn symbols() {
        let mut h = with_devices(&[0]);
        assert_eq!((h.bluetooth(false), h.bluetooth(true)), (Bluetooth::Off, Bluetooth::On));
        h.select(Slot(0));
        assert_eq!((h.bluetooth(false), h.bluetooth(true)), (Bluetooth::Off, Bluetooth::Paired));
        h.set_connected(Slot(0), true);
        assert_eq!(h.bluetooth(true), Bluetooth::Connected);
        h.radio_off();
        assert_eq!(h.bluetooth(true), Bluetooth::Paired);
    }

    #[test]
    fn file() {
        let mut h = with_devices(&[0, 4]);
        h.devices[4] = Some(Device::new(A, ""));
        h.select(Slot(4));
        assert_eq!(h.device_name(), Some("unnamed"));
        let text = h.to_text();
        assert!(text.ends_with(&format!("\nactive bt5\nbt1 {A} My PC\nbt5 {A}\n")));
        let back = Hosts::from_text(&text);
        assert_eq!((back.active, &back.devices), (h.active, &h.devices));
        let odd = Hosts::from_text("active bt9\nbt1 hello\nusb 00:00:5E:00:53:01\nbt2\n\u{0}");
        assert_eq!((odd.active, odd.devices), (Usb, Default::default()));
        assert_eq!(Hosts::from_text("").active, Usb);
    }
}
