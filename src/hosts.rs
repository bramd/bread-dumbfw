// SPDX-License-Identifier: MIT
//! What the display can belong to: five Bluetooth slots and USB. Each keeps its own braille,
//! so that switching shows it at once. Times are in seconds, as from `now()`.

use crate::hid::Protocol;
use crate::sleep::HostOutput;
use crate::status::Bluetooth;
use crate::{messages, partition, text_cells};

pub const SLOTS: usize = 5;
/// Bluetooth devices connected at a time: the active one, and two more that stay connected
/// in the background, their braille kept, so that going back to one is instant.
pub const CONNECTIONS: usize = 3;
/// A screen reader gets this long to send braille. Until then its connection counts as in use.
const SETTLING: f64 = 30.0;
/// Pairing stops by itself after this.
const PAIRING_TIME: f64 = 180.0;

/// Ours, next to stock's settings. Stock has no slots: its own list of devices keeps only
/// the fields stock knows.
const FILE: &str = "userprofile/dumbfw-slots.txt";
const FILE_MAX: u64 = 4096;
/// Stock's BlueZ storage, one folder per adapter, in it one per device with an `info` file.
const STOCK_BLUEZ: &str = "wirelessprofile/lib/bluetooth";
/// Stock's list of hosts, with when each last connected.
const STOCK_HOSTS: &str = "wirelessprofile/known_hid_devices.json";
const STOCK_MAX: u64 = 64 * 1024;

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

#[derive(Debug, PartialEq)]
struct Device {
    address: String,
    name: String,
}

impl Device {
    fn new(address: &str, name: &str) -> Device {
        Device { address: address.into(), name: shown_name(name) }
    }
}

/// A name the device chose, made safe to show and to keep on one line of the file. After RFC
/// 8266 (PRECIS, nicknames): no control or format characters (direction changes, zero width),
/// line and paragraph separators, private use or noncharacters; any space is one plain space.
/// Not done, as it needs Unicode's tables: normalization, and refusing unassigned characters.
fn shown_name(name: &str) -> String {
    let hidden = |c: char| {
        c.is_control()
            || matches!(c,
                '\u{ad}' | '\u{600}'..='\u{605}' | '\u{61c}' | '\u{6dd}' | '\u{70f}' | '\u{8e2}' | '\u{180e}'
                | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
                | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}' // format and separators
                | '\u{e000}'..='\u{f8ff}' | '\u{f0000}'..='\u{10ffff}' // private use
                | '\u{fdd0}'..='\u{fdef}') // noncharacters, with those ending in fffe and ffff:
            || (c as u32) & 0xfffe == 0xfffe
    };
    let plain: String = name.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).filter(|&c| !hidden(c)).collect();
    let joined = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    joined.chars().take(80).collect::<String>().trim_end().into()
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
    /// Paired with each slot.
    devices: [Option<Device>; SLOTS],
    /// Of the devices in the slots, by address.
    keys: Vec<(String, LinkKey)>,
    /// With the active slot: where to go back to without a device, and when.
    pairing: Option<(Target, f64)>,
    /// When the reader may start looking for the active slot's device.
    look_from: f64,
}

impl Default for Hosts {
    fn default() -> Hosts {
        Hosts { active: Target::Usb, hosts: std::array::from_fn(|_| Host::new()), devices: Default::default(), keys: Vec::new(), pairing: None, look_from: 0.0 }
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
        self.forget_keys();
        device.is_some()
    }

    pub fn pairing(&self) -> bool {
        self.pairing.is_some()
    }

    /// When the active slot's device is to be looked for, if that is still ahead.
    pub fn look_at(&self, now: f64) -> f64 {
        if self.look_from > now { self.look_from } else { f64::INFINITY }
    }

    /// When pairing stops by itself.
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
    pub fn paired(&mut self, address: &str, name: &str, key: LinkKey) -> bool {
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
        self.devices[slot] = Some(Device::new(address, name));
        self.keys.retain(|k| k.0 != address);
        self.keys.push((address.into(), key));
        self.forget_keys();
        true
    }

    fn forget_keys(&mut self) {
        let devices = &self.devices;
        self.keys.retain(|k| devices.iter().flatten().any(|d| d.address == k.0));
    }

    /// The device has ended the pairing.
    pub fn remove_device(&mut self, address: &str) {
        if let Some(Target::Slot(slot)) = self.slot_of(address) {
            self.empty(slot);
        }
    }

    /// Returns whether that is news.
    pub fn set_name(&mut self, address: &str, name: &str) -> bool {
        let new = Device::new(address, name);
        match self.devices.iter_mut().flatten().find(|d| d.address == address && **d != new) {
            Some(d) => {
                *d = new;
                true
            }
            None => false,
        }
    }

    pub fn keys(&self) -> &[(String, LinkKey)] {
        &self.keys
    }

    /// A device is in one slot at most.
    pub fn slot_of(&self, address: &str) -> Option<Target> {
        (0..SLOTS).find(|&s| self.devices[s].as_ref().is_some_and(|d| d.address == address)).map(Target::Slot)
    }

    /// Of the device in the active slot, if we have its key.
    pub fn active_address(&self) -> Option<&str> {
        let Target::Slot(slot) = self.active else { return None };
        let address = &self.devices[slot].as_ref()?.address;
        self.keys.iter().any(|k| k.0 == *address).then_some(address)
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

    /// Skips what it doesn't understand.
    fn from_text(text: &str) -> Hosts {
        let mut hosts = Hosts::default();
        for line in text.lines() {
            let Some((key, value)) = line.trim().split_once(' ') else { continue };
            let (address, name) = value.split_once(' ').unwrap_or((value, ""));
            match (key, Target::from_name(key)) {
                ("key", _) if is_address(address) => hosts.keys.extend(LinkKey::from_text(name).map(|k| (address.to_string(), k))),
                ("active", _) => hosts.active = Target::from_name(value).unwrap_or(Target::Usb),
                (_, Some(Target::Slot(s))) if is_address(address) && hosts.slot_of(address).is_none() => hosts.devices[s] = Some(Device::new(address, name)),
                _ => {}
            }
        }
        hosts.forget_keys();
        hosts
    }

    pub fn to_text(&self) -> String {
        let active = self.pairing.map_or(self.active, |p| p.0);
        let mut text = format!("# dumbfw: the connection in use and the device in each Bluetooth slot\nactive {}\n", active.name());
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

    /// A file that is there but can't be read is an error: saving over it would lose every
    /// pairing. Without a file the devices paired in stock fill the slots; a file without
    /// devices means the user emptied them.
    pub fn load(part: &str) -> Result<Hosts, String> {
        partition::read(part, |dir| match partition::read_text_if_there(&format!("{dir}/{FILE}"), FILE_MAX)? {
            Some(text) => Ok(Hosts::from_text(&text)),
            None => Ok(Hosts::from_stock(dir)),
        })?
    }

    /// The devices paired in stock, the most recently connected in bt1. USB stays the active
    /// target, as nothing has been chosen here yet. Stock's files are only read.
    fn from_stock(dir: &str) -> Hosts {
        let mut hosts = Hosts::default();
        let devices = match stock_devices(dir) {
            Ok(d) => d,
            Err(e) => {
                crate::say!("slots: stock's pairings not read: {e}");
                return hosts;
            }
        };
        for (slot, (address, name, key)) in devices.iter().take(SLOTS).enumerate() {
            hosts.devices[slot] = Some(Device::new(address, name));
            hosts.keys.push((address.clone(), *key));
        }
        // A count only: names and addresses stay out of the log.
        crate::say!("slots: {} of stock's pairings taken over, {} left out", devices.len().min(SLOTS), devices.len().saturating_sub(SLOTS));
        hosts
    }
}

/// `text` is asked for when it is our turn, so the last of two saves writes the newest.
pub fn save(part: &str, text: impl FnOnce() -> String) -> Result<(), String> {
    partition::replace_file(part, FILE, FILE_MAX, |old| {
        let new = text();
        Ok((new != old).then_some(new))
    })
}

/// Stock's paired devices with a key: address, name and key, most recently connected first.
fn stock_devices(dir: &str) -> Result<Vec<(String, String, LinkKey)>, String> {
    let list = |path: &str| -> Result<Vec<String>, String> {
        let mut names: Vec<String> = std::fs::read_dir(path)
            .map_err(|e| e.to_string())?
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|n| is_address(n))
            .collect();
        names.sort();
        Ok(names)
    };
    let bluez = format!("{dir}/{STOCK_BLUEZ}");
    let adapters = match list(&bluez) {
        Err(_) if !std::path::Path::new(&bluez).exists() => return Ok(Vec::new()),
        a => a?,
    };
    // The chip's own address, the same in stock and here. Which one it is isn't known yet.
    let [adapter] = &adapters[..] else {
        return if adapters.is_empty() { Ok(Vec::new()) } else { Err(format!("{} adapters", adapters.len())) };
    };
    let mut devices = Vec::new();
    for address in list(&format!("{bluez}/{adapter}"))? {
        let Ok(Some(info)) = partition::read_text_if_there(&format!("{bluez}/{adapter}/{address}/info"), STOCK_MAX) else { continue };
        if let Some(key) = bluez_key(&info) {
            devices.push((address.to_ascii_uppercase(), ini_value(&info, "General", "Name").unwrap_or("").to_string(), key));
        }
    }
    let hosts = partition::read_text_if_there(&format!("{dir}/{STOCK_HOSTS}"), STOCK_MAX).ok().flatten().unwrap_or_default();
    let last = last_connections(&hosts);
    // Never connected ones last; numbers and texts alike sort by length first.
    devices.sort_by_key(|d| std::cmp::Reverse(last.iter().find(|l| l.0.eq_ignore_ascii_case(&d.0)).map(|l| (l.1.len(), l.1.clone()))));
    Ok(devices)
}

/// `name=value` in `[section]` of a BlueZ info file.
fn ini_value<'a>(ini: &'a str, section: &str, name: &str) -> Option<&'a str> {
    let mut inside = false;
    for line in ini.lines().map(str::trim) {
        if line.starts_with('[') {
            inside = line == format!("[{section}]");
        } else if inside {
            if let Some((n, v)) = line.split_once('=') {
                if n.trim() == name {
                    return Some(v.trim());
                }
            }
        }
    }
    None
}

/// BlueZ writes the key's bytes in the order the kernel gives them, as `LinkKey` has them.
fn bluez_key(info: &str) -> Option<LinkKey> {
    let hex = ini_value(info, "LinkKey", "Key")?;
    let kind = ini_value(info, "LinkKey", "Type")?;
    let pin_len = ini_value(info, "LinkKey", "PINLength").unwrap_or("0");
    LinkKey::from_text(&format!("{hex} {kind} {pin_len}"))
}

/// `macAddress` and `lastConnection` of each entry in stock's list, as text.
fn last_connections(json: &str) -> Vec<(String, String)> {
    let field = |entry: &str, name: &str| -> Option<String> {
        let rest = entry.split_once(&format!("\"{name}\""))?.1.trim_start().strip_prefix(':')?.trim_start();
        Some(match rest.strip_prefix('"') {
            Some(text) => text.split_once('"')?.0.to_string(),
            None => rest.split([',', '}', '\n']).next()?.trim().to_string(),
        })
    };
    json.split('{').filter_map(|entry| Some((field(entry, "macAddress")?, field(entry, "lastConnection")?))).collect()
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

    #[test]
    fn names_as_shown() {
        assert_eq!(shown_name("Davy\u{2019}s iPhone"), "Davy\u{2019}s iPhone");
        assert_eq!(shown_name(" a\u{3000}\tb\n\u{a0}c "), "a b c");
        assert_eq!(shown_name("pa\u{200b}ired:\u{202e} x\u{e000}\u{feff}\u{1b}"), "paired: x");
        assert_eq!(shown_name("\u{2801}\u{fffe}\u{10ffff}"), "\u{2801}");
        assert_eq!(shown_name(&"abc ".repeat(30)).len(), 80 - 1); // no space at the end
    }
    fn with_device(slot: usize) -> Hosts {
        let mut h = Hosts::default();
        h.devices[slot] = Some(Device::new(A, "My PC"));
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
        h.keys.push((A.into(), LinkKey { kind: 7, value: [0; 16], pin_len: 0 }));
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
        assert!(!h.paired(B, "PC", KEY)); // too late
        assert_eq!(h.slot_of(B), None);
        h.start_pairing(3, 200.0);
        assert!(h.paired(B, " Zoë's\nphone ", KEY));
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
            assert!(h.paired(address, "PC", KEY));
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
            assert!(h.paired(address, "PC", KEY));
        }
        let known = |h: &Hosts| h.keys().iter().map(|k| k.0.clone()).collect::<Vec<_>>();
        assert_eq!((known(&h), h.active_address()), (vec![B.into(), A.into()], Some(A)));
        // Paired again in another slot: it moved.
        assert_eq!((h.slot_of(A), h.devices[0].is_none()), (Some(Slot(2)), true));
        let back = Hosts::from_text(&h.to_text());
        assert!(back.keys == h.keys && back.devices == h.devices);
        h.start_pairing(0, 0.0);
        assert_eq!((known(&h).len(), h.active_address()), (2, None));
        h.set_device_connected(A, true, 50.0);
        h.write(Slot(2), 0, &[1]);
        assert!(h.paired(A, "PC", KEY) && h.connected(Slot(0))); // it already was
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
        assert!(h.paired(A, "PC", KEY));
        assert_eq!((known(&h), h.slot_of(B), h.connected(Slot(1))), (vec![A.to_string()], None, false));
        // Without a key, or with a damaged one, there is nothing to connect with.
        let odd = Hosts::from_text(&format!("active bt1\nbt1 {A} PC\nkey {A} ABC 7 0\nkey {B} {} 7 0\n", "00".repeat(16)));
        assert_eq!((odd.active_address(), odd.keys().len()), (None, 0));
    }

    #[test]
    fn pairing_the_same_device_again_replaces_its_key() {
        let mut h = Hosts::default();
        let new = LinkKey { value: [0xcd; 16], ..KEY };
        for key in [KEY, new] {
            h.start_pairing(0, 0.0);
            assert!(h.paired(A, "PC", key));
            h.set_device_connected(A, true, 50.0);
            h.write(Slot(0), 0, &[1]);
        }
        assert!(h.keys == [(A.to_string(), new)] && Hosts::from_text(&h.to_text()).keys == h.keys);
        // The connection it pairs over stays, with its braille.
        h.start_pairing(0, 60.0);
        assert!(h.paired(A, "PC", KEY));
        assert_eq!((h.slot_of(A), h.connected(Slot(0)), h.cells()[0]), (Some(Slot(0)), true, 1));
    }

    #[test]
    fn pairing_goes_on_when_the_old_device_leaves_or_unpairs() {
        let mut h = Hosts::default();
        h.start_pairing(3, 0.0);
        assert!(h.paired(A, "PC", KEY));
        h.select(Usb);
        h.set_device_connected(A, true, 5.0);
        h.start_pairing(3, 10.0);
        h.set_device_connected(A, false, 11.0);
        h.remove_device(A);
        assert_eq!((h.active(), h.pairing_ends()), (Slot(3), 190.0));
        assert!(h.to_text().contains("active usb") && !h.to_text().contains(A));
        assert!(h.paired(A, "PC", KEY) && h.active_address() == Some(A));
    }

    #[test]
    fn damaged_keys_are_skipped() {
        let hex = "ab".repeat(16);
        // The first two are 32 bytes too; `+1` is a number to Rust.
        for key in ["+1".repeat(16) + " 7 0", "a\u{20ac}".repeat(8) + " 7 0", format!("{hex} 256 0"), format!("{hex} 7"), hex.clone(), String::new()] {
            let h = Hosts::from_text(&format!("active bt1\nbt1 {A} PC\nkey {A} {key}\n"));
            assert_eq!((h.active_address(), h.keys().len(), h.slot_of(A)), (None, 0, Some(Slot(0))), "{key}");
        }
        let odd = Hosts::from_text(&format!("bt1 {} PC\n", "\u{e9}:".repeat(5) + "\u{e9}"));
        assert!(odd.devices[0].is_none());
    }

    #[test]
    fn the_fullest_file_fits() {
        let mut h = Hosts::default();
        for slot in 0..SLOTS {
            h.start_pairing(slot, 0.0);
            assert!(h.paired(&format!("00:00:5E:00:53:0{slot}"), &"\u{1f600}".repeat(100), LinkKey { kind: 255, pin_len: 255, ..KEY }));
        }
        let text = h.to_text();
        assert!(text.len() as u64 <= FILE_MAX, "{}", text.len());
        let back = Hosts::from_text(&text);
        assert!(back.devices == h.devices && back.keys == h.keys && back.keys.len() == SLOTS);
    }

    #[test]
    fn the_link_key_among_the_other_keys_of_stock() {
        let other = |name: &str| format!("[{name}]\nKey={}\nType=9\n\n", "11".repeat(16));
        let info = format!("[General]\nName=A=B\n\n{}[LinkKey]\nKey={}\nType=4\n\n[DeviceID]\nSource=1\n", other("IdentityResolvingKey") + &other("LongTermKey"), "AB".repeat(16));
        assert!(bluez_key(&info) == Some(LinkKey { kind: 4, ..KEY }));
        assert_eq!(ini_value(&info, "General", "Name"), Some("A=B"));
        assert!(bluez_key(&other("LongTermKey")).is_none());
    }

    #[test]
    fn devices_that_connect_by_themselves() {
        let mut h = Hosts::default();
        const C: &str = "00:00:5E:00:53:0C";
        const D: &str = "00:00:5E:00:53:0D";
        for (slot, address) in [(0, A), (1, B), (3, C), (4, D)] {
            h.start_pairing(slot, 0.0);
            h.paired(address, "PC", KEY);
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
        h.start_pairing(3, 200.0);
        assert_eq!(h.taken_over_by(B, 200.0), None);
    }

    #[test]
    fn stock_pairings() {
        let dir = std::env::temp_dir().join(format!("dumbfw-stock-{}", std::process::id()));
        let d = dir.to_str().unwrap();
        let adapter = format!("{d}/{STOCK_BLUEZ}/00:00:5E:00:53:FF");
        let address = |i: u8| format!("00:00:5E:00:53:0{i}");
        for i in 1..=7u8 {
            let folder = format!("{adapter}/{}", address(i));
            std::fs::create_dir_all(&folder).unwrap();
            let key = if i == 7 { String::new() } else { format!("[LinkKey]\nKey={}\nType=7\nPINLength=0\n", format!("{i:02X}").repeat(16)) };
            std::fs::write(format!("{folder}/info"), format!("[General]\nName=Device {i}\nTrusted=true\n\n{key}")).unwrap();
        }
        std::fs::create_dir_all(format!("{adapter}/cache")).unwrap(); // not a device
        // Device 3 never connected, 7 has no key.
        let json: Vec<String> = [1u8, 2, 4, 5, 6, 7].iter().map(|&i| format!("{{\"macAddress\": \"{}\", \"lastConnection\": {}}}", address(i).to_lowercase(), if i == 1 { 1000 } else { i as u32 * 100 })).collect();
        std::fs::write(format!("{d}/{STOCK_HOSTS}"), format!("[{}]", json.join(","))).unwrap();
        let h = Hosts::from_stock(d);
        let in_slots: Vec<String> = h.devices.iter().map(|d| d.as_ref().map_or(String::new(), |d| d.name.clone())).collect();
        assert_eq!(in_slots, ["Device 1", "Device 6", "Device 5", "Device 4", "Device 2"]);
        assert_eq!((h.active(), h.keys().len()), (Usb, 5));
        assert_eq!(h.keys()[0].1.value, [1; 16]);
        assert_eq!(h.keys()[0].0, address(1));
        // Saved and read again as our own.
        assert_eq!(Hosts::from_text(&h.to_text()).to_text(), h.to_text());
        std::fs::create_dir_all(format!("{d}/{STOCK_BLUEZ}/00:00:5E:00:53:FE")).unwrap();
        assert!(stock_devices(d).is_err(), "two adapters");
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(stock_devices(d).is_ok_and(|d| d.is_empty()));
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

    #[test]
    fn file() {
        let mut h = with_device(0);
        h.devices[4] = Some(Device::new(B, ""));
        h.select(Slot(4));
        assert_eq!(h.device_name(), Some("unnamed"));
        let text = h.to_text();
        assert!(text.ends_with(&format!("\nactive bt5\nbt1 {A} My PC\nbt5 {B}\n")));
        let back = Hosts::from_text(&text);
        assert_eq!((back.active, &back.devices), (h.active, &h.devices));
        let odd = Hosts::from_text("active bt9\nbt1 hello\nusb 00:00:5E:00:53:01\nbt2\n\u{0}");
        assert_eq!((odd.active, odd.devices), (Usb, Default::default()));
        assert_eq!(Hosts::from_text("").active, Usb);
        // A device is in one slot.
        let twice = Hosts::from_text(&format!("bt1 {A} PC\nbt2 {A} PC"));
        assert!(twice.devices[0].is_some() && twice.devices[1].is_none());
    }

    #[test]
    fn link_key_as_text() {
        let key = LinkKey { kind: 4, value: std::array::from_fn(|i| i as u8), pin_len: 6 };
        let text = "000102030405060708090A0B0C0D0E0F 4 6";
        assert_eq!(key.to_text(), text);
        assert!(LinkKey::from_text(text) == Some(key));
    }
}
