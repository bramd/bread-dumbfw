// SPDX-License-Identifier: MIT
//! The USB3751 on I2C0 at 0x68, on every model but the BI 40X: the kind of USB source on the
//! data lines. It finds out by itself when power appears, then pulses its interrupt line.
//! Without power it doesn't answer. Never written to: its reset cuts the power.

use crate::sys;
use std::fs::File;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Source {
    /// As the BI 40X's charger has it, short enough for 20 cells.
    pub name: &'static str,
    pub ma: u16,
}

pub fn open() -> Option<File> {
    sys::i2c_open("i2c@f0014000", 0x68)
}

/// None until the chip has found out.
pub fn read(chip: &File) -> Option<Source> {
    sys::i2c_read_byte(chip, 0).and_then(source)
}

/// From the status register. The currents are stock's, but at most the charger's 1500 mA, and
/// for a charger of 1000 mA the 500 below that.
fn source(status: u8) -> Option<Source> {
    const DONE: u8 = 0x10;
    if status & DONE == 0 {
        return None;
    }
    let (name, ma) = match status >> 5 {
        1 => ("charger", 1500),
        2 => ("charging port", 1500),
        3 => ("PC port", 500),
        4 => ("odd adapter", 500), // Apple's, 1 A
        5 | 6 => ("odd adapter", 1500), // Apple's, 2.1 or 2.4 A
        _ => ("unknown adapter", 500),
    };
    Some(Source { name, ma })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_of_each_kind() {
        let found = |kind: u8| source((kind << 5) | 0x10).map(|s| (s.name, s.ma)).unwrap();
        assert_eq!([1, 2, 3].map(found), [("charger", 1500), ("charging port", 1500), ("PC port", 500)]);
        assert_eq!([4, 5, 6].map(found), [("odd adapter", 500), ("odd adapter", 1500), ("odd adapter", 1500)]);
        assert_eq!([0, 7].map(found), [("unknown adapter", 500); 2]);
    }

    #[test]
    fn nothing_until_it_has_found_out() {
        assert!((0..=0xff).filter(|status| status & 0x10 == 0).all(|status| source(status).is_none()));
        // The bits of the power switch don't matter.
        assert_eq!(source(0x3f), source(0x30));
    }
}
