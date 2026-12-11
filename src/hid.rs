// SPDX-License-Identifier: MIT
//! HumanWare's HID protocol as BRLTTY's "hw" driver and NVDA's brailliantB driver
//! use it (report layouts from BRLTTY's brldefs-hw.h), the standard braille display
//! (HID usage page 0x41) next to it, and the FunctionFS descriptors that present them on USB.

pub const REP_CAPS: u8 = 1;
pub const REP_SETTINGS: u8 = 2;
pub const REP_CONFIG: u8 = 3;
pub const REP_KEYS: u8 = 4;
pub const REP_CELLS: u8 = 5;
pub const REP_KEEP_AWAKE: u8 = 6;
pub const REP_POWERING_OFF: u8 = 7;
/// BRLTTY's fixed pressedKeysReportSize for the BI 40X is 46, ID byte included.
pub const KEYS_PAYLOAD: usize = 45;
pub const CAPS_SIZE: usize = 39;
pub const SERIAL: &str = "DUMBFW0000000001";

/// The standard braille display's one report ID: input (keys), output (cells) and feature
/// (the screen reader's identifier), as in stock.
pub const REP_STANDARD: u8 = 0x20;
/// The feature report's identifier, without the ID byte.
pub const IDENTIFIER_SIZE: usize = 16;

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

    pub fn name(self) -> &'static str {
        match self {
            Protocol::HumanWare => "HumanWare's protocol",
            Protocol::Standard => "the standard braille protocol",
        }
    }
}

/// Channels of HID over Bluetooth.
pub const PSM_CONTROL: u16 = 17;
pub const PSM_INTERRUPT: u16 = 19;

/// Both protocols, each a top-level collection of its own, over USB as over Bluetooth.
/// Stock also declares a keyboard.
// shortcut: the keyboard is left out until we send its reports.
pub fn report_descriptor(cells: usize) -> Vec<u8> {
    [humanware_descriptor(cells), standard_descriptor(cells)].concat()
}

/// Stock's own, byte for byte. NVDA matches the X models on the usage page.
pub fn humanware_descriptor(cells: usize) -> Vec<u8> {
    #[rustfmt::skip]
    let d = vec![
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
    ];
    d
}

/// The standard braille display as stock declares it (see the test for the differences). Input: dots 1-8; space, left and
/// right space, pan left and right, d-pad left and right; a routing key per cell. Output: an
/// 8-dot cell per cell, usage 0x04 as stock and Apple use it (NVDA takes 0x03 too). Feature:
/// the screen reader's identifier, 128 bits.
pub fn standard_descriptor(cells: usize) -> Vec<u8> {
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
        // Screen Reader Controls, as stock: left and right, each a d-pad and pan key (not
        // used: the thumb keys are above) and buttons whose numbers are VoiceOver's
        // commands. The command keys go here.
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
pub fn standard_keys_report(pressed: &[u8; 256], cells: usize) -> Vec<u8> {
    let routers = cells.div_ceil(8);
    let mut r = vec![0u8; 3 + routers + 2];
    r[0] = REP_STANDARD;
    let down = |code: usize| pressed[code] > 0;
    for dot in 0..8 {
        r[1] |= u8::from(down(STD_DOT1 + dot)) << dot;
    }
    // In the descriptor's order: space, left space, right space, pan left, pan right,
    // d-pad left, d-pad right. Both space bars are code 10, so only Space.
    for (bit, code) in [STD_SPACE, 0, 0, STD_THUMB_LEFT, STD_THUMB_RIGHT, STD_THUMB_PREVIOUS, STD_THUMB_NEXT].into_iter().enumerate() {
        r[2] |= u8::from(code != 0 && down(code)) << bit;
    }
    for cell in 0..cells {
        r[3 + cell / 8] |= u8::from(down(STD_ROUTING1 + cell)) << (cell % 8);
    }
    // Stock's buttons, in VoiceOver's command numbers. Which command key stock puts on which
    // isn't known: C1 and C3 up and down, C2 and C5 the rotor, C4 and C6 out of and into
    // an element, a pair on each side.
    let controls = 3 + routers;
    for (byte, bit, code) in [(0, 2, STD_C2), (0, 5, STD_C5), (1, 0, STD_C1), (1, 1, STD_C3), (1, 2, STD_C4), (1, 3, STD_C6)] {
        r[controls + byte] |= u8::from(down(code)) << bit;
    }
    r
}

// HumanWare codes as the key map gives them (device/keymap.txt).
const STD_DOT1: usize = 2;
const STD_SPACE: usize = 10;
const STD_THUMB_PREVIOUS: usize = 17;
const STD_THUMB_LEFT: usize = 18;
const STD_THUMB_RIGHT: usize = 19;
const STD_THUMB_NEXT: usize = 20;
const STD_ROUTING1: usize = 80;
const STD_C1: usize = 11;
const STD_C2: usize = 12;
const STD_C3: usize = 13;
const STD_C4: usize = 14;
const STD_C5: usize = 15;
const STD_C6: usize = 16;

/// The keys that are down, in a protocol.
pub fn keys_in(protocol: Protocol, pressed: &[u8; 256], cells: usize) -> Vec<u8> {
    match protocol {
        Protocol::HumanWare => keys_report(pressed).to_vec(),
        Protocol::Standard => standard_keys_report(pressed, cells),
    }
}

/// What the identifier of the standard protocol's feature report says, for the log only:
/// Apple's two are published; anything else is just another screen reader.
pub fn screen_reader(identifier: &[u8]) -> &'static str {
    const IOS: [u8; 16] = [0xd2, 0x11, 0xec, 0x73, 0xae, 0x43, 0x4b, 0x2b, 0xa6, 0x91, 0x5f, 0x66, 0x20, 0xb4, 0xdb, 0xf6];
    const MACOS: [u8; 16] = [0xbc, 0x4b, 0x74, 0xea, 0xb7, 0x87, 0x4a, 0x6d, 0xb5, 0x72, 0x4e, 0x2d, 0x74, 0x6a, 0x9a, 0xfd];
    match identifier {
        i if i == IOS => "VoiceOver on iOS",
        i if i == MACOS => "VoiceOver on macOS",
        _ => "another screen reader",
    }
}

/// Field layout from BRLTTY's HW_CapabilitiesReport; version digits are ASCII.
pub fn caps_report(cells: usize) -> [u8; CAPS_SIZE] {
    let mut r = [0u8; CAPS_SIZE];
    r[0] = REP_CAPS;
    r[1..3].copy_from_slice(b"EN");
    r[3..7].copy_from_slice(b"0001");
    r[7..23].copy_from_slice(SERIAL.as_bytes());
    r[24] = cells as u8;
    r
}

/// The codes of all held keys, `pressed` being a hold count per HumanWare code.
pub fn keys_report(pressed: &[u8; 256]) -> [u8; 1 + KEYS_PAYLOAD] {
    let mut r = [0u8; 1 + KEYS_PAYLOAD];
    r[0] = REP_KEYS;
    let held = (1..256).filter(|&c| pressed[c] > 0);
    for (slot, code) in r[1..].iter_mut().zip(held) {
        *slot = code as u8;
    }
    r
}

/// FunctionFS v2 descriptors: one HID interface with interrupt IN 1 and OUT 2, at
/// full and high speed. BRLTTY checks for those endpoint numbers on interface 0.
pub fn ffs_descriptors(report_len: usize) -> Vec<u8> {
    const MAGIC_V2: u32 = 3;
    const HAS_FS_DESC: u32 = 1;
    const HAS_HS_DESC: u32 = 2;
    let speed = |interval: u8| -> Vec<u8> {
        let mut d = vec![9, 4, 0, 0, 2, 3, 0, 0, 1]; // interface: 2 endpoints, HID, string 1
        d.extend([9, 0x21, 0x11, 0x01, 0, 1, 0x22]); // HID 1.11, one report descriptor
        d.extend((report_len as u16).to_le_bytes());
        d.extend([7, 5, 0x81, 3, 64, 0, interval]); // interrupt IN 1, 64 bytes
        d.extend([7, 5, 0x02, 3, 64, 0, interval]); // interrupt OUT 2
        d
    };
    let mut d = Vec::new();
    d.extend(MAGIC_V2.to_le_bytes());
    d.extend([0; 4]); // total length, filled in below
    d.extend((HAS_FS_DESC | HAS_HS_DESC).to_le_bytes());
    d.extend(4u32.to_le_bytes()); // full-speed descriptor count
    d.extend(4u32.to_le_bytes()); // high-speed descriptor count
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

/// Key map lines: `<scan> <code> [name]`. Codes 1-255; 255 is Home, the exit key,
/// and 254 volume down.
pub fn parse_keymap(text: &str) -> ([u8; 128], usize) {
    let mut map = [0u8; 128];
    let mut n = 0;
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let mut f = line.split_whitespace().map(|w| w.parse::<u32>());
        if let (Some(Ok(scan)), Some(Ok(code))) = (f.next(), f.next()) {
            if (1..128).contains(&scan) && (1..256).contains(&code) {
                map[scan as usize] = code as u8;
                n += 1;
            }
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
            assert_eq!(caps_report(cells).to_vec(), golden(cells, "caps"), "caps, {cells} cells");
            let mut ffs = ffs_descriptors(desc.len());
            ffs.extend(ffs_strings());
            assert_eq!(ffs, golden(cells, "ffs"), "FunctionFS blobs, {cells} cells");
        }
        let mut pressed = [0u8; 256];
        pressed[2] = 1;
        pressed[10] = 2;
        pressed[81] = 1;
        assert_eq!(keys_report(&pressed).to_vec(), golden(0, "keys"));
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
        let mut pressed = [0u8; 256];
        for code in [2, 9, 10, 17, 19, 80, 87, 88, 119] {
            pressed[code] = 1;
        }
        pressed[11] = 1; // command 1
        pressed[15] = 1; // command 5
        assert_eq!(standard_keys_report(&pressed, 40), [0x20, 0x81, 0b0011_0001, 0x81, 0x01, 0, 0, 0x80, 0b0010_0000, 0b0001]);
        assert_eq!(standard_keys_report(&[0; 256], 20), [0x20, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(keys_in(Protocol::HumanWare, &pressed, 40).len(), 1 + KEYS_PAYLOAD);
        assert_eq!(Protocol::of(REP_CELLS), Some(Protocol::HumanWare));
        assert_eq!(Protocol::of(REP_STANDARD), Some(Protocol::Standard));
        assert_eq!(Protocol::of(0x10), None);
    }

    #[test]
    fn keymap_lines() {
        let (map, n) = parse_keymap("# c\n48 9 dot8\n123 255 home\n0 5 x\n5 0 y\n200 3\nbad\n50 10\n");
        assert_eq!(n, 3);
        assert_eq!((map[48], map[123], map[50], map[5]), (9, 255, 10, 0));
    }
}
