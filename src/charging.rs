// SPDX-License-Identifier: MIT
//! The charger, whichever the model has.

use crate::bq25895::{self, Control};
use crate::bq24075::Bq24075;
use crate::sys;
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
    Bq24075(Bq24075),
}

impl ChargerChip {
    pub fn open(bi40x: bool) -> Option<Self> {
        if bi40x {
            sys::i2c_open("i2c@f0014000", 0x6a).map(|chip| Self::Bq25895(chip, Control::default()))
        } else {
            Bq24075::open().map(Self::Bq24075)
        }
    }

    pub fn charge(&self) -> Option<Charge> {
        match self {
            Self::Bq25895(chip, _) => sys::i2c_read_byte(chip, bq25895::REG_STATUS).map(bq25895::charge),
            Self::Bq24075(chip) => chip.charge(),
        }
    }

    /// The cable as the TUSB320 has it, for the models without one.
    pub fn attached(&self) -> i32 {
        match self {
            Self::Bq25895(..) => -1,
            Self::Bq24075(chip) => chip.attached(),
        }
    }

    pub fn facts(&self, full: bool) -> Vec<String> {
        match self {
            Self::Bq25895(chip, _) => bq25895::facts(|reg| sys::i2c_read_byte(chip, reg), full),
            Self::Bq24075(chip) => chip.facts(full),
        }
    }

    /// Sets the chip up, and its input limit to what the source gives; returns lines for the log.
    pub fn step(&mut self, now: f64, tusb: (i32, Option<u8>), minute: bool, interrupt: bool) -> Vec<String> {
        match self {
            Self::Bq25895(chip, control) => control.step(chip, now, tusb, minute, interrupt),
            Self::Bq24075(chip) => chip.step(tusb.0),
        }
    }

    pub fn due(&self) -> f64 {
        match self {
            Self::Bq25895(_, control) => control.due(),
            Self::Bq24075(_) => f64::INFINITY,
        }
    }
}

impl bq25895::Chip for File {
    fn read(&mut self, reg: u8) -> Option<u8> {
        sys::i2c_read_byte(self, reg)
    }
    fn write(&mut self, reg: u8, value: u8) -> bool {
        sys::i2c_write_byte(self, reg, value).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_any_charger_says() {
        let text = |state, power, full| charge_facts(Some(Charge { state, power }), full);
        assert_eq!([0, 1, 2, 3].map(|state| text(state, true, false)), [["not charging"], ["pre-charge"], ["charging"], ["charge done"]]);
        // Held off, but the chip may still be charging for a moment.
        assert_eq!([text(0, true, true), text(2, true, true)], [["full"], ["charging"]]);
        assert_eq!(text(2, false, false), ["no external power"]);
        assert_eq!(charge_facts(None, true), ["charger unknown"]);
    }
}
