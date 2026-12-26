// SPDX-License-Identifier: MIT
//! HumanWare's HID protocol as BRLTTY's "hw" driver and NVDA's brailliantB driver
//! use it (report layouts from BRLTTY's brldefs-hw.h), the standard braille display
//! (HID usage page 0x41) next to it, and the FunctionFS descriptors that present them on USB.

use crate::keys::{COMMAND_KEYS, DOTS, KEYBOARD, KEYPAD_SCANS, MEDIA, MODIFIERS, ROUTING_KEYS, SPACE_CODE, THUMB_KEYS};
use crate::messages::{self, Text};

const REP_CAPS: u8 = 1;
const REP_SETTINGS: u8 = 2;
const REP_CONFIG: u8 = 3;
pub const REP_KEYS: u8 = 4;
pub const REP_CELLS: u8 = 5;
pub const REP_KEEP_AWAKE: u8 = 6;
const REP_POWERING_OFF: u8 = 7;
/// BRLTTY's fixed pressedKeysReportSize for the BI 40X is 46, ID byte included.
const KEYS_PAYLOAD: usize = 45;
const CAPS_SIZE: usize = 39;
pub const SERIAL: &str = "DUMBFW0000000001";

/// The standard braille display's one report ID: input (keys), output (cells) and feature
/// (the screen reader's identifier), as in stock.
pub const REP_STANDARD: u8 = 0x20;
/// An ordinary keyboard's keys, on the Mantis.
pub const REP_KEYBOARD: u8 = 0x10;
/// Its volume keys.
pub const REP_MEDIA: u8 = 0x11;
/// The feature report's identifier, without the ID byte.
const IDENTIFIER_SIZE: usize = 16;

/// The HID protocol a host speaks. Both are offered at once, HumanWare's and the standard
/// braille display (usage page 0x41), as stock 2.6 does; a host's keys go out in the one
/// whose reports it used last.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Protocol {
    HumanWare,
    Standard,
}

impl Protocol {
    /// Which protocol a report with this ID belongs to.
    pub fn of(id: u8) -> Option<Protocol> {
        match id {
            REP_CAPS..=REP_POWERING_OFF => Some(Protocol::HumanWare),
            REP_STANDARD => Some(Protocol::Standard),
            _ => None,
        }
    }

    pub fn name(self) -> Text {
        match self {
            Protocol::HumanWare => messages::CONN_HUMANWARE,
            Protocol::Standard => messages::CONN_STANDARD,
        }
    }
}

/// Channels of HID over Bluetooth.
pub const PSM_CONTROL: u16 = 17;
pub const PSM_INTERRUPT: u16 = 19;

/// Both protocols, each a top-level collection of its own. Over Bluetooth the keyboard comes
/// after them; over USB it has an interface of its own, as in stock.
pub fn report_descriptor(cells: usize) -> Vec<u8> {
    [humanware_descriptor(cells), standard_descriptor(cells)].concat()
}

/// Stock's own: a bit per modifier, and the usages of up to 8 other keys. After it ours for the
/// volume keys, a bit each.
#[rustfmt::skip]
pub const KEYBOARD_DESCRIPTOR: [u8; 73] = [
    0x05, 0x01, 0x09, 0x06, 0xa1, 0x01, // Usage Page (Desktop), Keyboard, Collection (Application)
    0x85, REP_KEYBOARD, 0xa1, 0x00,
    0x05, 0x07, 0x19, 0xe0, 0x29, 0xe7, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x08, 0x81, 0x02,
    0x95, 0x08, 0x75, 0x08, 0x15, 0x00, 0x25, 0x65, 0x05, 0x07, 0x19, 0x00, 0x29, 0x65, 0x81, 0x00,
    0xc0, 0xc0,
    0x05, 0x0c, 0x09, 0x01, 0xa1, 0x01, // Usage Page (Consumer), Consumer Control
    0x85, REP_MEDIA, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x03,
    0x09, 0xe2, 0x09, 0xea, 0x09, 0xe9, 0x81, 0x02, // Mute, Volume Down, Volume Up
    0x95, 0x05, 0x81, 0x03, 0xc0,
];

/// Stock's own, byte for byte. NVDA matches the X models on the usage page.
#[rustfmt::skip]
fn humanware_descriptor(cells: usize) -> Vec<u8> {
    vec![
        0x05, 0x93, 0x09, 0x01, 0xa1, 0x01, // Usage Page (0x93), Collection (Application)
        // Feature: language, version, serial number, cells; 38 bytes.
        0x85, REP_CAPS, 0x09, 0x10, 0xa1, 0x10,
        0x09, 0x30, 0x15, 0x00, 0x26, 0xff, 0x00, 0x75, 0x10, 0x95, 0x01, 0xb1, 0x02,
        0x19, 0x31, 0x29, 0x33, 0x95, 0x04, 0x75, 0x08, 0xb1, 0x03,
        0x09, 0x34, 0x15, 0x00, 0x26, 0xff, 0x00, 0x95, 0x10, 0xb1, 0x03,
        0x09, 0x35, 0xb1, 0x03, 0xc0,
        // Feature, 1 byte.
        0x85, REP_SETTINGS, 0x09, 0x11, 0xa1, 0x13,
        0x09, 0x50, 0x26, 0x00, 0xff, 0x95, 0x01, 0x75, 0x08, 0xb1, 0x02, 0xc0,
        // Feature, 7 bytes.
        0x85, REP_CONFIG, 0x09, 0x12, 0xa1, 0x13,
        0x09, 0x70, 0x26, 0xff, 0x00, 0x75, 0x08, 0x95, 0x01, 0xb1, 0x02,
        0x09, 0x71, 0x75, 0x08, 0x95, 0x01, 0xb1, 0x02,
        0x09, 0x76, 0x75, 0x08, 0x95, 0x01, 0xb1, 0x02,
        0x09, 0x79, 0x75, 0x08, 0x95, 0x01, 0xb1, 0x02,
        0x09, 0x7a, 0x75, 0x08, 0x95, 0x01, 0xb1, 0x02,
        0x09, 0x7b, 0x75, 0x08, 0x95, 0x01, 0xb1, 0x02,
        0x09, 0x7c, 0x75, 0x08, 0x95, 0x01, 0xb1, 0x02, 0xc0,
        // Input: the keys that are down.
        0x85, REP_KEYS, 0x09, 0x14, 0xa1, 0x13,
        0x19, 0x00, 0x29, 0x9f, 0x25, 0x9f, 0x95, KEYS_PAYLOAD as u8, 0x75, 0x08, 0x81, 0x02, 0xc0,
        // Output: module, offset, count, cells. Drivers take the cell count from this
        // report's size (ID byte included) minus 4.
        0x85, REP_CELLS, 0x09, 0x14, 0xa1, 0x13,
        0x09, 0x70, 0x95, 0x01, 0x75, 0x08, 0x91, 0x02,
        0x09, 0x80, 0x09, 0x81, 0x25, 0x50, 0x95, 0x02, 0x75, 0x08, 0x91, 0x02,
        0x09, 0x82, 0x26, 0xff, 0x00, 0x95, cells as u8, 0x75, 0x08, 0x91, 0x00, 0xc0,
        // Feature, though BRLTTY sends it as an output report.
        0x85, REP_KEEP_AWAKE, 0x0a, 0x00, 0x80, 0xa1, 0x13,
        0x0a, 0x01, 0x80, 0x26, 0x00, 0xff, 0x95, 0x01, 0x75, 0x08, 0xb1, 0x02, 0xc0,
        // Input.
        0x85, REP_POWERING_OFF, 0x0a, 0x02, 0x80, 0xa1, 0x13,
        0x0a, 0x03, 0x80, 0x26, 0x00, 0xff, 0x95, 0x01, 0x75, 0x08, 0x81, 0x02, 0xc0,
        0xc0,
    ]
}

/// The standard braille display, for 40 cells as stock declares it. The cells have usage 0x04 as
/// with stock and Apple (NVDA takes 0x03 too).
fn standard_descriptor(cells: usize) -> Vec<u8> {
    let mut d = vec![
        0x05, 0x41, 0x09, 0x01, 0xa1, 0x01, // Usage Page (Braille), Display, Collection (Application)
        0x85, REP_STANDARD,
        // Braille buttons.
        0x05, 0x41, 0xa1, 0x02,
        0x1a, 0x01, 0x02, 0x2a, 0x08, 0x02, // Dot 1 to Dot 8
        0x75, 0x01, 0x95, 0x08, 0x15, 0x00, 0x25, 0x01, 0x81, 0x02,
        0x05, 0x41,
        0x0a, 0x09, 0x02, 0x0a, 0x0a, 0x02, 0x0a, 0x0b, 0x02, // Space, Left Space, Right Space
        0x0a, 0x1a, 0x02, 0x0a, 0x1b, 0x02, // Pan Left, Pan Right
        0x0a, 0x18, 0x02, 0x0a, 0x19, 0x02, // D-pad Left, D-pad Right
        0x75, 0x01, 0x95, 0x07, 0x15, 0x00, 0x25, 0x01, 0x81, 0x02,
        0x75, 0x01, 0x95, 0x01, 0x81, 0x03, 0xc0,
        // Router Set 1: a Router Key per cell.
        0x05, 0x41, 0x09, 0xfa, 0xa1, 0x02,
    ];
    for _ in 0..cells {
        d.extend([0x0a, 0x00, 0x01]);
    }
    d.extend([0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, cells as u8, 0x81, 0x02]);
    let pad = (8 - cells % 8) % 8;
    if pad > 0 {
        d.extend([0x75, pad as u8, 0x95, 0x01, 0x81, 0x03]);
    }
    d.extend([0xc0]);
    d.extend([
        // Screen Reader Controls, two collections. The command keys are the first one's six bits.
        0x05, 0x41, 0x09, 0x06, 0xa1, 0x02,
        0x05, 0x41, 0x0a, 0x0d, 0x02, 0xa1, 0x02, // Left Controls
        0x0a, 0x18, 0x02, 0x0a, 0x1a, 0x02, 0x75, 0x01, 0x95, 0x02, 0x15, 0x00, 0x25, 0x01, 0x81, 0x02,
        0x05, 0x09, 0x09, 0x23, 0x75, 0x01, 0x95, 0x01, 0x15, 0x00, 0x25, 0x01, 0x81, 0x02, 0xc0,
        0x05, 0x41, 0x0a, 0x0e, 0x02, 0xa1, 0x02, // Right Controls
        0x0a, 0x19, 0x02, 0x0a, 0x1b, 0x02, 0x75, 0x01, 0x95, 0x02, 0x15, 0x00, 0x25, 0x01, 0x81, 0x02,
        0x05, 0x09, 0x09, 0x24, 0x75, 0x01, 0x95, 0x01, 0x15, 0x00, 0x25, 0x01, 0x81, 0x02, 0xc0,
        0x75, 0x01, 0x95, 0x02, 0x81, 0x03, 0xc0,
        0x05, 0x41, 0x09, 0x06, 0xa1, 0x02,
        0x0a, 0x0d, 0x02, 0xa1, 0x02, // Left Controls
        0x05, 0x09, 0x09, 0x41, 0x09, 0x42, 0x75, 0x01, 0x95, 0x02, 0x15, 0x00, 0x25, 0x01, 0x81, 0x02, 0xc0,
        0x0a, 0x0e, 0x02, 0xa1, 0x02, // Right Controls
        0x05, 0x09, 0x09, 0x35, 0x09, 0x34, 0x75, 0x01, 0x95, 0x02, 0x15, 0x00, 0x25, 0x01, 0x81, 0x02, 0xc0,
        0x75, 0x01, 0x95, 0x04, 0x81, 0x03, 0xc0,
        // Braille Row: the cells.
        0x05, 0x41, 0x09, 0x02, 0xa1, 0x02,
        0x09, 0x04, 0x15, 0x00, 0x26, 0xff, 0x00, 0x75, 0x08, 0x95, cells as u8, 0x91, 0x03, 0xc0,
        // Screen Reader Identifier.
        0x05, 0x41, 0x09, 0x07, 0x95, 0x01, 0x75, 0x80, 0xb1, 0x02,
        0xc0,
    ]);
    d
}

/// The standard input report: ID, two bytes of buttons, a bit per routing key, two bytes of
/// screen reader controls.
fn standard_keys_report(pressed: &[u8; 256], cells: usize) -> Vec<u8> {
    let routers = cells.div_ceil(8);
    let mut r = vec![0u8; 3 + routers + 2];
    r[0] = REP_STANDARD;
    let down = |code: u8| pressed[code as usize] > 0;
    for dot in 0..8 {
        r[1] |= u8::from(down(DOTS.start() + dot)) << dot;
    }
    // Bits 1 and 2 are left and right space, but both space bars are code 10, so only Space.
    // Then pan left, pan right, d-pad left, d-pad right.
    let thumb = |n: u8| THUMB_KEYS.start() + n;
    for (bit, code) in [(0, SPACE_CODE), (3, thumb(1)), (4, thumb(2)), (5, thumb(0)), (6, thumb(3))] {
        r[2] |= u8::from(down(code)) << bit;
    }
    for cell in 0..cells {
        r[3 + cell / 8] |= u8::from(down(ROUTING_KEYS.start() + cell as u8)) << (cell % 8);
    }
    // As stock 2.6: C1 to C3 are the left controls' d-pad left, pan left and button 0x23, C4 to
    // C6 the right ones' d-pad right, pan right and button 0x24. The second byte stays 0.
    let controls = 3 + routers;
    for c in 0..6 {
        r[controls] |= u8::from(down(COMMAND_KEYS.start() + c)) << c;
    }
    r
}

/// The keyboard's input report. Of more than 8 keys the rest is left out.
pub fn keyboard_report(pressed: &[u8; 256]) -> Vec<u8> {
    let mut r = vec![0; 10];
    r[0] = REP_KEYBOARD;
    for (bit, code) in MODIFIERS.enumerate() {
        r[1] |= u8::from(pressed[code as usize] > 0) << bit;
    }
    let held = (KEYBOARD..*MODIFIERS.start()).filter(|&code| pressed[code as usize] > 0);
    for (slot, code) in r[2..].iter_mut().zip(held) {
        *slot = code - KEYBOARD;
    }
    r
}

pub fn media_report(pressed: &[u8; 256]) -> Vec<u8> {
    let bits = MEDIA.enumerate().map(|(bit, code)| u8::from(pressed[code as usize] > 0) << bit);
    vec![REP_MEDIA, bits.sum()]
}

/// The keys that are down, in a protocol.
pub fn keys_in(protocol: Protocol, pressed: &[u8; 256], cells: usize) -> Vec<u8> {
    match protocol {
        Protocol::HumanWare => keys_report(pressed),
        Protocol::Standard => standard_keys_report(pressed, cells),
    }
}

/// The report a host asks for, over USB or Bluetooth, with the keys it may know of. Kinds: 1
/// input, 3 feature. `keyboard`: whether we are one too.
pub fn requested(kind: u8, id: u8, pressed: &[u8; 256], cells: usize, keyboard: bool) -> Option<Vec<u8>> {
    match (kind, id) {
        (3, REP_CAPS) => Some(caps_report(cells)),
        (1, REP_KEYS) => Some(keys_in(Protocol::HumanWare, pressed, cells)),
        (1, REP_STANDARD) => Some(keys_in(Protocol::Standard, pressed, cells)),
        (1, REP_KEYBOARD) if keyboard => Some(keyboard_report(pressed)),
        (1, REP_MEDIA) if keyboard => Some(media_report(pressed)),
        // Nothing known of the identifier.
        (3, REP_STANDARD) => Some([&[REP_STANDARD][..], &[0; IDENTIFIER_SIZE]].concat()),
        _ => None,
    }
}

/// What the identifier of the standard protocol's feature report says, for the log only:
/// Apple's two are published; anything else is just another screen reader.
pub fn screen_reader(identifier: &[u8]) -> &'static str {
    const IOS: &[u8] = &[0xd2, 0x11, 0xec, 0x73, 0xae, 0x43, 0x4b, 0x2b, 0xa6, 0x91, 0x5f, 0x66, 0x20, 0xb4, 0xdb, 0xf6];
    const MACOS: &[u8] = &[0xbc, 0x4b, 0x74, 0xea, 0xb7, 0x87, 0x4a, 0x6d, 0xb5, 0x72, 0x4e, 0x2d, 0x74, 0x6a, 0x9a, 0xfd];
    match identifier {
        IOS => "VoiceOver on iOS",
        MACOS => "VoiceOver on macOS",
        _ => "another screen reader",
    }
}

/// Field layout from BRLTTY's HW_CapabilitiesReport; version digits are ASCII.
fn caps_report(cells: usize) -> Vec<u8> {
    let mut r = vec![0; CAPS_SIZE];
    r[0] = REP_CAPS;
    r[1..3].copy_from_slice(b"EN");
    r[3..7].copy_from_slice(b"0001");
    r[7..23].copy_from_slice(SERIAL.as_bytes());
    r[24] = cells as u8;
    r
}

/// The codes of all held keys, `pressed` being a hold count per HumanWare code. Not a
/// keyboard's.
pub fn keys_report(pressed: &[u8; 256]) -> Vec<u8> {
    let mut r = vec![0; 1 + KEYS_PAYLOAD];
    r[0] = REP_KEYS;
    let held = (1..usize::from(KEYBOARD)).filter(|&c| pressed[c] > 0);
    for (slot, code) in r[1..].iter_mut().zip(held) {
        *slot = code as u8;
    }
    r
}

/// FunctionFS v2 descriptors: one HID interface with interrupt IN 1 and OUT 2, at
/// full and high speed. BRLTTY checks for those endpoint numbers on interface 0. With a
/// `keyboard` another one, with IN 3.
pub fn ffs_descriptors(report_len: usize, keyboard: bool) -> Vec<u8> {
    const MAGIC_V2: u32 = 3;
    const HAS_FS_DESC: u32 = 1;
    const HAS_HS_DESC: u32 = 2;
    let speed = |interval: u8| -> Vec<u8> {
        let mut d = vec![9, 4, 0, 0, 2, 3, 0, 0, 1]; // interface: 2 endpoints, HID, string 1
        d.extend([9, 0x21, 0x11, 0x01, 0, 1, 0x22]); // HID 1.11, one report descriptor
        d.extend((report_len as u16).to_le_bytes());
        d.extend([7, 5, 0x81, 3, 64, 0, interval]); // interrupt IN 1, 64 bytes
        d.extend([7, 5, 0x02, 3, 64, 0, interval]); // interrupt OUT 2
        if keyboard {
            d.extend([9, 4, 1, 0, 1, 3, 0, 0, 0]);
            d.extend([9, 0x21, 0x11, 0x01, 0, 1, 0x22, KEYBOARD_DESCRIPTOR.len() as u8, 0]);
            d.extend([7, 5, 0x83, 3, 64, 0, interval]); // interrupt IN 3
        }
        d
    };
    let mut d = Vec::new();
    d.extend(MAGIC_V2.to_le_bytes());
    d.extend([0; 4]); // total length, filled in below
    d.extend((HAS_FS_DESC | HAS_HS_DESC).to_le_bytes());
    let count: u32 = if keyboard { 7 } else { 4 };
    d.extend(count.to_le_bytes()); // of the full-speed descriptors
    d.extend(count.to_le_bytes()); // of the high-speed ones
    d.extend(speed(1)); // 1 ms
    d.extend(speed(4)); // 2^(4-1) * 125 us = 1 ms
    let len = d.len() as u32;
    d[4..8].copy_from_slice(&len.to_le_bytes());
    d
}

/// FunctionFS strings: "HID Braille" as the interface name, US English.
pub fn ffs_strings() -> Vec<u8> {
    const MAGIC: u32 = 2;
    let text = b"HID Braille\0";
    let mut d = Vec::new();
    d.extend(MAGIC.to_le_bytes());
    d.extend((16 + 2 + text.len() as u32).to_le_bytes());
    d.extend(1u32.to_le_bytes()); // strings
    d.extend(1u32.to_le_bytes()); // languages
    d.extend(0x0409u16.to_le_bytes());
    d.extend(text);
    d
}

/// Key map lines: `<scan 1-127> <code 1-255> [name]`; # starts a comment line. Codes: HumanWare's
/// or those in `keys`; a keyboard key is its HID usage plus 120, a modifier just its usage.
pub fn parse_keymap(text: &str) -> ([u8; KEYPAD_SCANS], usize) {
    let mut map = [0; KEYPAD_SCANS];
    let mut n = 0;
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let mut f = line.split_whitespace().map(|w| w.parse::<u8>());
        if let (Some(Ok(scan @ 1..=127)), Some(Ok(code @ 1..))) = (f.next(), f.next()) {
            map[usize::from(scan)] = code;
            n += 1;
        }
    }
    (map, n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn golden(cells: usize, name: &str) -> Vec<u8> {
        let text = include_str!("golden-c.txt");
        let mut current = 0;
        for line in text.lines() {
            if let Some(c) = line.strip_prefix("cells ") {
                current = c.parse().unwrap();
            } else if let Some((label, bytes)) = line.split_once(':') {
                if label.split_whitespace().next() == Some(name) && (current == cells || name == "keys") {
                    return bytes.split_whitespace().map(|b| u8::from_str_radix(b, 16).unwrap()).collect();
                }
            }
        }
        panic!("no golden {name} for {cells} cells");
    }

    #[test]
    fn known_bytes() {
        for cells in [20, 40] {
            let desc = humanware_descriptor(cells);
            assert_eq!(desc, golden(cells, "report_desc"), "report descriptor, {cells} cells");
            assert_eq!(caps_report(cells), golden(cells, "caps"), "caps, {cells} cells");
            let mut ffs = ffs_descriptors(desc.len(), false);
            ffs.extend(ffs_strings());
            assert_eq!(ffs, golden(cells, "ffs"), "FunctionFS blobs, {cells} cells");
        }
        let mut pressed = [0u8; 256];
        pressed[2] = 1;
        pressed[10] = 2;
        pressed[81] = 1;
        pressed[150] = 1; // 1 on a keyboard: not in it
        assert_eq!(keys_report(&pressed), golden(0, "keys"));
    }

    /// As in stock's S99hid.
    #[test]
    fn keyboard_descriptor_starts_with_stocks() {
        let stock = "05010906a1018510a100050719e029e715002501750195088102950875081500256505071900296581 00c0c0";
        let ours: String = KEYBOARD_DESCRIPTOR[..44].iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(ours, stock.replace(' ', ""));
    }

    #[test]
    fn keyboard_reports() {
        let report = |codes: &[u8]| {
            let mut pressed = [0u8; 256];
            for &code in codes {
                pressed[code as usize] += 1;
            }
            (keyboard_report(&pressed), keys_report(&pressed), standard_keys_report(&pressed, 40), media_report(&pressed))
        };
        let nothing = report(&[]);
        assert_eq!(nothing.0, [0x10, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let key = |usage: u8| KEYBOARD + usage;
        let keys = report(&[0xe0, 0xe7, key(0x04), key(0x65)]);
        assert_eq!(keys.0, [0x10, 0x81, 0x04, 0x65, 0, 0, 0, 0, 0, 0]);
        // Not in the braille reports, and nothing of those here.
        assert_eq!((keys.1, keys.2), (nothing.1, nothing.2));
        let braille: Vec<u8> = (1..KEYBOARD).collect();
        assert_eq!(report(&braille).0, nothing.0);
        // The volume keys: a bit each, and not in the keyboard's.
        assert_eq!((nothing.3, keys.3), (vec![0x11, 0], vec![0x11, 0]));
        for (code, bit) in MEDIA.zip([1, 2, 4]) {
            let volume = report(&[code]);
            assert_eq!((volume.0, volume.3), (nothing.0.clone(), vec![0x11, bit]));
        }
        // Nine keys: one is left out, the modifiers never.
        let nine: Vec<u8> = (4..13).map(key).chain([0xe1]).collect();
        assert_eq!(report(&nine).0, [0x10, 0x02, 4, 5, 6, 7, 8, 9, 10, 11]);
    }

    #[test]
    fn reports_a_host_asks_for() {
        let mut pressed = [0u8; 256];
        for code in [2, KEYBOARD + 4, *MEDIA.start()] {
            pressed[usize::from(code)] = 1;
        }
        let mut identifier = vec![0; 1 + IDENTIFIER_SIZE];
        identifier[0] = REP_STANDARD;
        for (cells, keyboard) in [(20, false), (40, true)] {
            let ask = |kind, id| requested(kind, id, &pressed, cells, keyboard);
            assert_eq!(ask(3, REP_CAPS), Some(caps_report(cells)));
            assert_eq!(ask(1, REP_KEYS), Some(keys_report(&pressed)));
            assert_eq!(ask(1, REP_STANDARD), Some(standard_keys_report(&pressed, cells)));
            assert_eq!(ask(3, REP_STANDARD), Some(identifier.clone()));
            assert_eq!(ask(1, REP_KEYBOARD), keyboard.then(|| keyboard_report(&pressed)));
            assert_eq!(ask(1, REP_MEDIA), keyboard.then(|| media_report(&pressed)));
            for (kind, id) in [(1, REP_CAPS), (3, REP_KEYS), (2, REP_CELLS)] {
                assert_eq!(ask(kind, id), None);
            }
        }
    }

    /// The keyboard's interface comes after the other's descriptors, which stay the same.
    #[test]
    fn usb_interface_of_the_keyboard() {
        let (without, with) = (ffs_descriptors(300, false), ffs_descriptors(300, true));
        assert_eq!((with.len(), with[4] as usize, &with[12..20]), (without.len() + 50, with.len(), &[7, 0, 0, 0, 7, 0, 0, 0][..]));
        let (without, with) = (&without[20..], &with[20..]);
        for (half, interval) in [(0, 1), (1, 4)] {
            let (old, new) = (&without[half * 32..][..32], &with[half * 57..][..57]);
            assert_eq!(&new[..32], old);
            assert_eq!(new[32..], [9, 4, 1, 0, 1, 3, 0, 0, 0, 9, 0x21, 0x11, 1, 0, 1, 0x22, 73, 0, 7, 5, 0x83, 3, 64, 0, interval]);
        }
    }

    /// Stock's 40-cell one, byte for byte. Its 20-cell one leaves out the usage page before the
    /// routing keys, which changes nothing, and the screen reader controls.
    #[test]
    fn standard_descriptor_is_stocks() {
        let hex = |s: &str| (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect::<Vec<u8>>();
        let find = |d: &[u8], what: &[u8]| d.windows(what.len()).position(|w| w == what).unwrap();
        let stock40 = hex(include_str!("stock-standard-40.txt").trim());
        assert_eq!(standard_descriptor(40), stock40);
        let mut stock20 = hex(include_str!("stock-standard-20.txt").trim());
        let routers = find(&stock20, &[0x09, 0xfa]);
        stock20.splice(routers..routers, [0x05, 0x41]);
        let (controls, row) = (find(&stock40, &[0x05, 0x41, 0x09, 0x06]), find(&stock40, &[0x05, 0x41, 0x09, 0x02]));
        let at = find(&stock20, &[0x05, 0x41, 0x09, 0x02]);
        stock20.splice(at..at, stock40[controls..row].to_vec());
        assert_eq!(standard_descriptor(20), stock20);
    }

    #[test]
    fn standard_keys() {
        let set = |code: usize, cells: usize| {
            let mut pressed = [0u8; 256];
            pressed[code] = 2; // a count, not a bit
            let r = standard_keys_report(&pressed, cells);
            assert_eq!((r[0], r.len()), (0x20, 5 + cells.div_ceil(8)));
            (8..r.len() * 8).filter(|bit| r[bit / 8] & (1 << (bit % 8)) != 0).map(|bit| (bit / 8, bit % 8)).collect::<Vec<_>>()
        };
        for (code, at) in [(2, (1, 0)), (9, (1, 7)), (10, (2, 0)), (18, (2, 3)), (19, (2, 4)), (17, (2, 5)), (20, (2, 6))] {
            assert_eq!((set(code, 20), set(code, 40)), (vec![at], vec![at]), "{code}");
        }
        // The first and last routing key, commands 1 and 6.
        for (cells, code, at) in [
            (20, 80, (3, 0)), (20, 99, (5, 3)), (20, 11, (6, 0)), (20, 16, (6, 5)),
            (40, 80, (3, 0)), (40, 119, (7, 7)), (40, 11, (8, 0)), (40, 16, (8, 5)),
        ] {
            assert_eq!(set(code, cells), [at], "{code} of {cells}");
        }
        assert!(set(100, 20).is_empty(), "no such routing key");
    }

    #[test]
    fn protocol_of_a_report() {
        assert_eq!(Protocol::of(REP_CELLS), Some(Protocol::HumanWare));
        assert_eq!(Protocol::of(REP_STANDARD), Some(Protocol::Standard));
        assert_eq!(Protocol::of(REP_KEYBOARD), None);
    }

    #[test]
    fn reports_are_as_long_as_the_descriptor_says() {
        for cells in [20, 40] {
            let d = [&report_descriptor(cells)[..], &KEYBOARD_DESCRIPTOR].concat();
            let (mut at, mut id, mut size, mut count) = (0, 0, 0, 0);
            let mut bits = std::collections::BTreeMap::new();
            while at < d.len() {
                let n = [0, 1, 2, 4][usize::from(d[at] & 3)];
                let value = d[at + 1..][..n].iter().rev().fold(0, |v, &b| (v << 8) | usize::from(b));
                match d[at] & 0xfc {
                    0x74 => size = value,
                    0x94 => count = value,
                    0x84 => id = value as u8,
                    // Input, output, feature.
                    tag @ (0x80 | 0x90 | 0xb0) => *bits.entry((tag, id)).or_insert(0) += size * count,
                    _ => {}
                }
                at += 1 + n;
            }
            for (kind, id) in [(3, REP_CAPS), (1, REP_KEYS), (1, REP_STANDARD), (3, REP_STANDARD), (1, REP_KEYBOARD), (1, REP_MEDIA)] {
                let report = requested(kind, id, &[0; 256], cells, true).unwrap();
                assert_eq!(bits[&(if kind == 1 { 0x80 } else { 0xb0 }, id)], 8 * (report.len() - 1), "{kind} {id:#x}, {cells} cells");
            }
            assert_eq!((bits[&(0x90, REP_CELLS)], bits[&(0x90, REP_STANDARD)]), (8 * (3 + cells), 8 * cells));
        }
    }

    #[test]
    fn keymap_lines() {
        let (map, n) = parse_keymap("# c\n48 9 dot8\n123 255 home\n0 5 x\n5 0 y\n200 3\nbad\n50 10\n127 1\n128 3\n7 256\n#41 2\n");
        assert_eq!(n, 4);
        assert_eq!([48, 123, 50, 127, 5, 7, 41].map(|scan| map[scan]), [9, 255, 10, 1, 0, 0, 0]);
    }
}
