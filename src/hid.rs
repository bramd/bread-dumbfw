// SPDX-License-Identifier: MIT
//! HumanWare's HID protocol as BRLTTY's "hw" driver and NVDA's brailliantB driver
//! use it (report layouts from BRLTTY's brldefs-hw.h), and the FunctionFS
//! descriptors that present it on USB.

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

/// The HID protocol a host speaks. Stock 2.6 offers both at once, HumanWare's and the
/// standard braille display (usage page 0x41) that an iPhone or Windows' own braille
/// support needs, and follows the one the host uses: its keys go out that way.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Protocol {
    HumanWare,
    // shortcut: not offered yet, so never heard.
    Standard,
}

/// Channels of HID over Bluetooth.
pub const PSM_CONTROL: u16 = 17;
pub const PSM_INTERRUPT: u16 = 19;

/// Stock's own, byte for byte, over USB as over Bluetooth. NVDA matches the X models on the
/// usage page. Stock also declares a keyboard, and over Bluetooth a standard braille display
/// (usage page 0x41).
// shortcut: those two are left out until we send and take their reports.
pub fn report_descriptor(cells: usize) -> Vec<u8> {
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
    for (slot, code) in r[1..KEYS_PAYLOAD].iter_mut().zip(held) {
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
            let desc = report_descriptor(cells);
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

    #[test]
    fn keymap_lines() {
        let (map, n) = parse_keymap("# c\n48 9 dot8\n123 255 home\n0 5 x\n5 0 y\n200 3\nbad\n50 10\n");
        assert_eq!(n, 3);
        assert_eq!((map[48], map[123], map[50], map[5]), (9, 255, 10, 0));
    }
}
