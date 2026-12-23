// SPDX-License-Identifier: MIT
//! The charger, whichever the model has.

use dumbfw::charger::{self, Charge, Charger};
use dumbfw::{bq24075, sys};
use std::fs::File;

pub(super) enum ChargerChip {
    /// On I2C: the BI 40X.
    Bq25895(File, Charger),
    /// Only lines, the cable's too: the other models.
    Bq24075(File),
}

use ChargerChip::*;

impl ChargerChip {
    pub(super) fn open(bi40x: bool) -> Option<Self> {
        if bi40x {
            sys::i2c_open("i2c@f0014000", 0x6a).map(|chip| Bq25895(chip, Charger::default()))
        } else {
            dumbfw::open_input(dumbfw::WAKE_NAME).map(Bq24075)
        }
    }

    pub(super) fn charge(&self) -> Option<Charge> {
        match self {
            Bq25895(chip, _) => sys::i2c_read_byte(chip, charger::REG_STATUS).map(charger::charge),
            Bq24075(lines) => bq24075::charge(lines),
        }
    }

    /// The cable as the TUSB320 has it, for the models without one.
    pub(super) fn attached(&self) -> i32 {
        match self {
            Bq25895(..) => -1,
            Bq24075(lines) => bq24075::attached(lines),
        }
    }

    /// `full`: charging is held off until the battery needs it again.
    pub(super) fn facts(&self, full: bool) -> Vec<String> {
        match self {
            Bq25895(chip, _) => charger::facts(|reg| sys::i2c_read_byte(chip, reg), full),
            Bq24075(_) => charger::charge_facts(self.charge(), full),
        }
    }

    /// See `Charger::step`. The BQ24075's input limit is set in the device tree.
    pub(super) fn step(&mut self, now: f64, tusb: (i32, Option<u8>), minute: bool, interrupt: bool) -> Vec<String> {
        match self {
            Bq25895(chip, control) => control.step(&mut I2cChip(chip), now, tusb, minute, interrupt),
            Bq24075(_) => Vec::new(),
        }
    }

    pub(super) fn due(&self) -> f64 {
        match self {
            Bq25895(_, control) => control.due(),
            Bq24075(_) => f64::INFINITY,
        }
    }
}

struct I2cChip<'a>(&'a File);

impl charger::Chip for I2cChip<'_> {
    fn read(&mut self, reg: u8) -> Option<u8> {
        sys::i2c_read_byte(self.0, reg)
    }
    fn write(&mut self, reg: u8, value: u8) -> bool {
        sys::i2c_write_byte(self.0, reg, value).is_ok()
    }
}
