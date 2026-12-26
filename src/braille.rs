// SPDX-License-Identifier: MIT
//! Text as braille, and the cells.

use crate::read_file;
use std::fs::OpenOptions;
use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};

pub const DISPLAY_DEV: &str = "/sys/class/misc/brailledisplay/device/";
static CELLS: AtomicUsize = AtomicUsize::new(20);
pub fn cells() -> usize {
    CELLS.load(Ordering::Relaxed)
}

/// Takes the cell count from the display driver: 40, or 20 for anything else.
pub fn read_cells() {
    if let Some(n) = read_file(&format!("{DISPLAY_DEV}nb_cells")) {
        CELLS.store(if n.trim() == "40" { 40 } else { 20 }, Ordering::Relaxed);
    }
}

/// North American Computer Braille: all of ASCII, and what else is likely in a device's name.
/// Unicode braille stands for itself. Bit 0 is dot 1.
fn nabcc(c: char) -> u8 {
    const LETTERS: [u8; 26] = [
        0x01, 0x03, 0x09, 0x19, 0x11, 0x0b, 0x1b, 0x13, 0x0a, 0x1a, 0x05, 0x07, 0x0d, 0x1d, 0x15,
        0x0f, 0x1f, 0x17, 0x0e, 0x1e, 0x25, 0x27, 0x3a, 0x2d, 0x3d, 0x35,
    ];
    const DIGITS: [u8; 10] = [0x34, 0x02, 0x06, 0x12, 0x32, 0x22, 0x16, 0x36, 0x26, 0x14];
    match c {
        '\u{2800}'..='\u{28ff}' => (c as u32 - 0x2800) as u8,
        'a'..='z' => LETTERS[c as usize - 'a' as usize],
        'A'..='Z' => LETTERS[c as usize - 'A' as usize] | 0x40,
        '0'..='9' => DIGITS[c as usize - '0' as usize],
        ' '..='~' => SIGNS.iter().find(|s| s.0 == c).map_or(0, |s| s.1),
        '‘' | '’' => nabcc('\''),
        '“' | '”' => nabcc('"'),
        '–' | '—' => nabcc('-'),
        _ => match LATIN.iter().find(|l| l.1.contains(c)) {
            Some((plain, _)) => nabcc(*plain),
            None => 0x3f,
        },
    }
}

const SIGNS: [(char, u8); 32] = [
    ('!', 0x2e), ('"', 0x10), ('#', 0x3c), ('$', 0x2b), ('%', 0x29), ('&', 0x2f), ('\'', 0x04), ('(', 0x37),
    (')', 0x3e), ('*', 0x21), ('+', 0x2c), (',', 0x20), ('-', 0x24), ('.', 0x28), ('/', 0x0c), (':', 0x31),
    (';', 0x30), ('<', 0x23), ('=', 0x3f), ('>', 0x1c), ('?', 0x39), ('@', 0x48), ('[', 0x6a), ('\\', 0x73),
    (']', 0x7b), ('^', 0x58), ('_', 0x38), ('`', 0x08), ('{', 0x2a), ('|', 0x33), ('}', 0x3b), ('~', 0x18),
];

/// Letters shown without their accent.
const LATIN: [(char, &str); 14] = [
    ('a', "àáâãäå"), ('c', "ç"), ('e', "èéêë"), ('i', "ìíîï"), ('n', "ñ"), ('o', "òóôõöø"), ('u', "ùúûü"),
    ('A', "ÀÁÂÃÄÅ"), ('C', "Ç"), ('E', "ÈÉÊË"), ('I', "ÌÍÎÏ"), ('N', "Ñ"), ('O', "ÒÓÔÕÖØ"), ('U', "ÙÚÛÜ"),
];

/// Padded with blanks so shorter text fully replaces what was shown before.
pub fn text_cells(text: &str) -> [u8; 40] {
    let mut dots = [0u8; 40];
    for (d, c) in dots.iter_mut().zip(text.chars()) {
        *d = nabcc(c);
    }
    dots
}

pub fn show(text: &str) {
    if let Ok(mut f) = OpenOptions::new().write(true).open("/dev/brailledisplay") {
        let _ = f.write_all(&text_cells(text)[..cells()]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_to_cells() {
        let cells = text_cells("xX%:-⢎⡱⠀⣿");
        assert_eq!(cells[..9], [0x2d, 0x6d, 0x29, 0x31, 0x24, 0x8e, 0x71, 0, 0xff]);
        assert!(cells[9..].iter().all(|&c| c == 0));
        assert_eq!(text_cells("Zoë’s (2)")[..9], text_cells("Zoe's (2)")[..9]);
        assert_eq!(text_cells("Ñ–“é”"), text_cells("N-\"e\""));
        assert_eq!(text_cells(&"й".repeat(41)), [0x3f; 40]);
        // Braille ASCII: the character of each pattern of dots 1 to 6, in order.
        let ascii = r##" a1b'k2l`cif/msp"e3h9o6r~djg>ntq,*5<-u8v.%{$+x!&;:4|0z7(_?w}#y)="##;
        assert!(ascii.chars().map(nabcc).eq(0..64));
        // Capitals and @[\]^ are the character 32 further on, with dot 7.
        for c in '@'..='^' {
            assert_eq!(nabcc(c), nabcc((c as u8 + 32) as char) | 0x40);
        }
    }
}
