// SPDX-License-Identifier: MIT
//! The fuel gauge of every model, a Richtek RT9428 on I2C0 at 0x36. It works like a MAX17048.
//!
//! It could also signal each change of 1% (KEY_PROG1 of `WAKE_NAME`), as in stock: write 0 to
//! 0x0a, then set 0x40 and clear 0x20 in 0x0c, at the start and after each signal.

use crate::sys;
use std::fmt;
use std::fs::File;

pub struct Rt9428(File);

impl Rt9428 {
    pub fn open() -> Option<Self> {
        sys::i2c_open("i2c@f0014000", 0x36).map(Rt9428)
    }

    /// The cell's voltage, in steps of 78.125 uV.
    pub fn voltage(&self) -> Option<u16> {
        sys::i2c_read_word(&self.0, 0x02)
    }

    /// The charge, in 1/256 %.
    pub fn charge(&self) -> Option<u16> {
        sys::i2c_read_word(&self.0, 0x04)
    }
}

/// Its raw words, for the log.
impl fmt::Display for Rt9428 {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let word = |w: Option<u16>| w.map_or("----".into(), |w| format!("{w:04x}"));
        write!(f, "02={} 04={}", word(self.voltage()), word(self.charge()))
    }
}

/// Below a raw 3%: a margin, as the gauge is least sure there.
pub fn is_empty(charge: u16) -> bool {
    charge < 3 * 256
}

/// In percent, scaled by 1.17 like stock's CapacityScaling: stock stops charging at a raw 86%.
/// From the whole register: scaling whole percents would skip some.
pub fn percent(charge: u16) -> u8 {
    ((charge as u32 * 117 + 12_800) / 25_600).min(100) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaled_and_rounded() {
        assert_eq!(percent(0), 0);
        // 58.5% raw (the gauge before a deep sleep): 68.4%.
        assert_eq!(percent(0x3a80), 68);
        // 58% raw: 67.86%, rounded up.
        assert_eq!(percent(0x3a00), 68);
        // 85.5% raw is already full; never over 100.
        assert_eq!(percent(0x5580), 100);
        assert_eq!(percent(0xffff), 100);
        // Every percent is reached: no steps of two.
        let shown: std::collections::BTreeSet<u8> = (0..=0x5600u16).map(percent).collect();
        assert_eq!(shown.len(), 101);
    }

    #[test]
    fn no_words_from_a_gauge_that_does_not_answer() {
        assert_eq!(Rt9428(File::open("/dev/null").unwrap()).to_string(), "02=---- 04=----");
    }

    #[test]
    fn empty_below_a_raw_three_percent() {
        assert!(is_empty(0x02ff));
        assert!(!is_empty(0x0300));
    }
}
