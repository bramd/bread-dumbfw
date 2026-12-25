// SPDX-License-Identifier: MIT
//! The cable and the charger of every model but the BI 40X. Its BQ24075 has no bus, only
//! pins. The kernel makes the cable's and the charging pin keys of the wake-up device, so a
//! change comes as an event.

use crate::charging::{charge_facts, Charge};
use crate::usb3751::{self, Source};
use crate::{cc, sys};
use std::fs::File;

/// What a PC gives without offering more; also how the device tree sets the pins.
const DEFAULT_MA: u16 = 500;
/// The most the charger takes, set by a resistor.
const MAX_MA: u16 = 1500;

pub struct Bq24075 {
    lines: File,
    /// EN1 and EN2, which choose the input limit.
    limit_pins: Option<[sys::GpioOut; 2]>,
    limit_ma: u16,
    /// As last logged; None without a cable, Some(None) for an offer that says nothing.
    last_offer: Option<Option<u16>>,
    source_chip: Option<File>,
    /// What the cable leads to, once known.
    source: Option<Source>,
}

impl Bq24075 {
    pub fn open() -> Option<Self> {
        let pin = |line, value| sys::GpioOut::request("fffff200.gpio", line, value);
        let limit_pins = pin(1, false).zip(pin(0, true)).map(|(en2, en1)| [en1, en2]);
        if limit_pins.is_none() {
            crate::say("cannot drive PA0 and PA1: the input limit stays 500 mA");
        }
        Some(Self {
            lines: crate::open_input(crate::WAKE_NAME)?,
            limit_pins,
            limit_ma: DEFAULT_MA,
            last_offer: None,
            source_chip: usb3751::open(),
            source: None,
        })
    }

    /// As `Tusb320::read` has it: 0 nothing attached, 2 we are the device, -1 unreadable.
    pub fn attached(&self) -> i32 {
        match sys::key_down(&self.lines, sys::KEY_CONNECT) {
            None => -1,
            Some(false) => 0,
            Some(true) => 2,
        }
    }

    pub fn charge(&self) -> Option<Charge> {
        let down = |key| sys::key_down(&self.lines, key);
        Some(charge_from(down(sys::KEY_CONNECT)?, down(sys::KEY_BATTERY)?))
    }

    pub fn facts(&self, full: bool) -> Vec<String> {
        let charge = self.charge();
        let mut facts = charge_facts(charge, full);
        if charge.is_some_and(|c| c.power) {
            facts.extend(self.source.map(|s| s.name.into()));
            facts.push(format!("limit {} mA", self.limit_ma));
        }
        facts
    }

    /// Sets the input limit to what the source offers over USB-C or can give by its kind.
    pub fn step(&mut self, attached: i32) -> Vec<String> {
        let mut log = Vec::new();
        let mut offer = None;
        if attached == 2 {
            let lines = cc::read();
            offer = cc::offered_ma(lines);
            if self.last_offer != Some(offer) {
                let offer = offer.map_or("nothing known".into(), |ma| format!("{ma} mA"));
                log.push(format!("charger: USB-C offers {offer}, CC lines at {lines:?} mV"));
            }
            self.last_offer = Some(offer);
            if let Some(source) = self.source_chip.as_ref().and_then(usb3751::read) {
                if self.source != Some(source) {
                    log.push(format!("charger: on {}, {} mA", source.name, source.ma));
                }
                self.source = Some(source);
            }
        } else {
            (self.last_offer, self.source) = (None, None);
        }
        let want = limit_for(offer.max(self.source.map(|s| s.ma)));
        if want != self.limit_ma && self.set_limit(want == MAX_MA) {
            log.push(format!("charger: input limit {} -> {want} mA", self.limit_ma));
            self.limit_ma = want;
        }
        log
    }

    /// First both pins low, 100 mA: both high would cut the power for a moment.
    fn set_limit(&self, max: bool) -> bool {
        let Some([en1, en2]) = &self.limit_pins else { return false };
        if max {
            en1.set(false) && en2.set(true)
        } else {
            en2.set(false) && en1.set(true)
        }
    }
}

fn limit_for(offer: Option<u16>) -> u16 {
    offer.unwrap_or(DEFAULT_MA).clamp(DEFAULT_MA, MAX_MA)
}

fn charge_from(cable: bool, charging: bool) -> Charge {
    Charge { state: if cable && charging { 2 } else { 0 }, power: cable }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn charging_only_with_a_cable() {
        assert_eq!(charge_from(false, false), Charge { state: 0, power: false });
        assert_eq!(charge_from(false, true), Charge { state: 0, power: false });
        assert_eq!(charge_from(true, false), Charge { state: 0, power: true });
        assert_eq!(charge_from(true, true), Charge { state: 2, power: true });
    }

    #[test]
    fn the_input_limit_follows_the_offer_up_to_the_chips_maximum() {
        assert_eq!([None, Some(500), Some(1500), Some(3000)].map(limit_for), [500, 500, 1500, 1500]);
    }

    #[test]
    fn the_source_goes_with_the_cable() {
        let mut chip = Bq24075 {
            lines: File::open("/dev/null").unwrap(),
            limit_pins: None,
            limit_ma: DEFAULT_MA,
            last_offer: None,
            source_chip: None,
            source: Some(Source { name: "charger", ma: 1500 }),
        };
        // The offer is logged once. Without the pins the limit stays.
        assert_eq!([chip.step(2).len(), chip.step(2).len()], [1, 0]);
        assert_eq!((chip.source.is_some(), chip.limit_ma), (true, DEFAULT_MA));
        assert!(chip.step(0).is_empty() && chip.source.is_none());
        assert_eq!(chip.step(2).len(), 1, "a new cable");
    }
}
