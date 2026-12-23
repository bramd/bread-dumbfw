// SPDX-License-Identifier: MIT
//! The charger, whichever the model has.

use crate::bq25895::{self, Control};
use crate::{bq24075, sys};
use std::fs::File;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Charge {
    /// As the BQ25895's CHRG_STAT: 0 not charging, 1 pre-charge, 2 fast charging, 3 done.
    pub state: u8,
    /// There is external power.
    pub power: bool,
}

/// What any charger has for the status line. `full`: charging is held off until the battery
/// needs it again.
pub fn charge_facts(charge: Option<Charge>, full: bool) -> Vec<String> {
    let fact = match charge {
        None => "charger unknown",
        Some(Charge { power: false, .. }) => "no external power",
        Some(Charge { state: 0, .. }) if full => "full",
        Some(Charge { state, .. }) => ["not charging", "pre-charge", "charging", "charge done"][state as usize],
    };
    vec![fact.into()]
}

pub enum ChargerChip {
    /// On I2C: the BI 40X.
    Bq25895(File, Control),
    /// Only lines, the cable's too: the other models.
    Bq24075(File),
}

use ChargerChip::*;

impl ChargerChip {
    pub fn open(bi40x: bool) -> Option<Self> {
        if bi40x {
            sys::i2c_open("i2c@f0014000", 0x6a).map(|chip| Bq25895(chip, Control::default()))
        } else {
            crate::open_input(crate::WAKE_NAME).map(Bq24075)
        }
    }

    pub fn charge(&self) -> Option<Charge> {
        match self {
            Bq25895(chip, _) => sys::i2c_read_byte(chip, bq25895::REG_STATUS).map(bq25895::charge),
            Bq24075(lines) => bq24075::charge(lines),
        }
    }

    /// The cable as the TUSB320 has it, for the models without one.
    pub fn attached(&self) -> i32 {
        match self {
            Bq25895(..) => -1,
            Bq24075(lines) => bq24075::attached(lines),
        }
    }

    /// `full`: charging is held off until the battery needs it again.
    pub fn facts(&self, full: bool) -> Vec<String> {
        match self {
            Bq25895(chip, _) => bq25895::facts(|reg| sys::i2c_read_byte(chip, reg), full),
            Bq24075(_) => charge_facts(self.charge(), full),
        }
    }

    /// See `Control::step`. The BQ24075's input limit is set in the device tree.
    pub fn step(&mut self, now: f64, tusb: (i32, Option<u8>), minute: bool, interrupt: bool) -> Vec<String> {
        match self {
            Bq25895(chip, control) => control.step(&mut I2cChip(chip), now, tusb, minute, interrupt),
            Bq24075(_) => Vec::new(),
        }
    }

    pub fn due(&self) -> f64 {
        match self {
            Bq25895(_, control) => control.due(),
            Bq24075(_) => f64::INFINITY,
        }
    }
}

struct I2cChip<'a>(&'a File);

impl bq25895::Chip for I2cChip<'_> {
    fn read(&mut self, reg: u8) -> Option<u8> {
        sys::i2c_read_byte(self.0, reg)
    }
    fn write(&mut self, reg: u8, value: u8) -> bool {
        sys::i2c_write_byte(self.0, reg, value).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_any_charger_says() {
        let text = |state, power, full| charge_facts(Some(Charge { state, power }), full);
        assert_eq!([text(2, true, false), text(0, true, false), text(0, true, true)], [["charging"], ["not charging"], ["full"]]);
        assert_eq!(text(2, false, false), ["no external power"]);
        assert_eq!(charge_facts(None, true), ["charger unknown"]);
    }
}
