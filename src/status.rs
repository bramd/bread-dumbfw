// SPDX-License-Identifier: MIT
//! The reader's own status lines, shown without a host or after a press on Home.

use crate::clock;

/// How many lines the thumb keys go through. Line 0 is always the first one shown.
pub const LINES: usize = 4;
pub const CLOCK_LINE: usize = 1;
const MODEL_LINE: usize = 2;
const SETTINGS_LINE: usize = 3;
const SETTINGS: &str = "open settings";

#[derive(Clone, Copy, Default)]
pub enum Link {
    #[default]
    None,
    /// A host has configured us.
    Usb,
    /// The USB-C port made us the host, so a PC can't see the display.
    WrongRole,
    /// The name of the Bluetooth slot in use, connected or not.
    Slot(&'static str),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Bluetooth {
    #[default]
    Off,
    /// On, with USB or an empty slot in use.
    On,
    /// The slot in use has a device, but it isn't connected.
    Paired,
    Connected,
    Pairing,
}

/// From a charger or a computer.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Power {
    #[default]
    None,
    Charging,
    /// There is power, but the battery isn't charging: mostly because it is full.
    Idle,
}

#[derive(Default)]
pub struct Info {
    pub model: &'static str,
    /// For the first line; empty on 20 cells, where there is no room.
    pub short: &'static str,
    pub link: Link,
    pub bluetooth: Bluetooth,
    /// Changes every second, for the symbol while pairing.
    pub joined: bool,
    pub battery: Option<u8>,
    pub power: Power,
    pub sound: bool,
    /// Whether this model has dots and space bars.
    pub has_perkins: bool,
    pub perkins_off: bool,
    /// Seconds since 1970, local time.
    pub clock: Option<i64>,
}

/// What a routing key above a line switches, or shows more about.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Switch {
    Model,
    Connection,
    Bluetooth,
    Sound,
    Battery,
    Charger,
    Keyboard,
    /// To set it, from 0 for the year to 5 for the seconds; None beside them.
    ClockField(Option<usize>),
    Settings,
}

impl Info {
    /// The first line's blocks. Each keeps its width, so nothing shifts when a value changes.
    fn blocks(&self) -> Vec<(Switch, String)> {
        let battery = self.battery.map_or("---%".into(), |b| format!("{b:>3}%"));
        let link = match self.link {
            Link::None => "⣀⣀⣀",
            Link::Usb => "usb",
            Link::WrongRole => "⣿⣿⣿",
            Link::Slot(name) => name,
        };
        // Two sides: the reader on the left, the device on the right.
        let bluetooth = match self.bluetooth {
            Bluetooth::Off => "⣀⣀",
            Bluetooth::On => "⡇⣀",
            Bluetooth::Pairing if self.joined => "⡷⢾",
            Bluetooth::Paired | Bluetooth::Pairing => "⡇⢸",
            Bluetooth::Connected => "⡷⢾",
        };
        let sound = if self.sound { "⢾⡱" } else { "⢾⣀" };
        let keyboard = if self.perkins_off { "⣮⣵" } else { "⣎⣱" };
        let charger = match self.power {
            Power::None => "⣀⣀",
            Power::Charging => "⢎⡱",
            Power::Idle => "⣿⣿",
        };
        let mut blocks = vec![
            (Switch::Battery, battery),
            (Switch::Connection, link.into()),
            (Switch::Bluetooth, bluetooth.into()),
            (Switch::Sound, sound.into()),
            (Switch::Charger, charger.into()),
        ];
        if self.has_perkins {
            blocks.insert(4, (Switch::Keyboard, keyboard.into()));
        }
        if !self.short.is_empty() {
            blocks.insert(0, (Switch::Model, self.short.into()));
        }
        blocks
    }

    pub fn switch_at(&self, line: usize, cell: usize, cells: usize) -> Option<Switch> {
        match line {
            0 => {
                let mut start = 0;
                for (switch, text) in self.blocks() {
                    let end = start + text.chars().count();
                    if (start..end).contains(&cell) {
                        return Some(switch);
                    }
                    start = end + gap(cells).len();
                }
                None
            }
            CLOCK_LINE => (cell < self.line(line, cells).len()).then(|| Switch::ClockField(self.clock_field(cell, cells))),
            MODEL_LINE => (cell < self.model.len()).then_some(Switch::Model),
            SETTINGS_LINE => (cell < SETTINGS.len()).then_some(Switch::Settings),
            _ => None,
        }
    }

    fn clock_field(&self, cell: usize, cells: usize) -> Option<usize> {
        let line = self.line(CLOCK_LINE, cells);
        let until = line.get(..=cell).filter(|s| s.ends_with(|c: char| c.is_ascii_digit()))?;
        Some(until.split(|c: char| !c.is_ascii_digit()).filter(|s| !s.is_empty()).count() - 1)
    }

    pub fn line(&self, line: usize, cells: usize) -> String {
        match line {
            CLOCK_LINE => {
                let (date, time) = self.clock.map_or(("----------".into(), "--:--:--".into()), clock::date_time);
                [date, time].join(gap(cells))
            }
            MODEL_LINE => self.model.into(),
            SETTINGS_LINE => SETTINGS.into(),
            _ => self.blocks().into_iter().map(|b| b.1).collect::<Vec<_>>().join(gap(cells)),
        }
    }
}

fn gap(cells: usize) -> &'static str {
    if cells >= 40 { "   " } else { " " }
}

/// Puts facts together as they fit on the cells. A comma at the end: there is more.
pub fn pages(facts: &[String], cells: usize) -> Vec<String> {
    let mut pages: Vec<String> = Vec::new();
    for (i, fact) in facts.iter().enumerate() {
        let mut text: Vec<char> = fact.chars().collect();
        // After a name that just fills the cells, the comma would be alone on the next page.
        if i + 1 < facts.len() && text.len() % cells != 0 {
            text.push(',');
        }
        match pages.last_mut() {
            Some(page) if page.chars().count() + 1 + text.len() <= cells => {
                page.push(' ');
                page.extend(text);
            }
            // A device's name may be longer than the cells.
            _ => pages.extend(text.chunks(cells).map(String::from_iter)),
        }
    }
    pages
}

/// The charge in percent, and the voltage in the gauge's steps of 78.125 uV.
pub fn battery_facts(charge: Option<u8>, voltage: Option<u16>) -> Vec<String> {
    let mut facts = vec![charge.map_or("battery unknown".into(), |c| format!("battery {c}%"))];
    facts.extend(voltage.map(|v| format!("{:.2} V", v as f64 * 78.125e-6)));
    facts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_line() {
        let mut i = Info { short: "BI 40X", link: Link::Usb, battery: Some(86), power: Power::Charging, sound: true, has_perkins: true, ..Info::default() };
        assert_eq!(i.line(0, 40), "BI 40X    86%   usb   ⣀⣀   ⢾⡱   ⣎⣱   ⢎⡱");
        i = Info { has_perkins: true, perkins_off: true, bluetooth: Bluetooth::On, battery: Some(100), power: Power::Idle, ..Info::default() };
        assert_eq!(i.line(0, 20), "100% ⣀⣀⣀ ⡇⣀ ⢾⣀ ⣮⣵ ⣿⣿");
        i = Info { link: Link::WrongRole, battery: None, power: Power::None, ..i };
        assert_eq!(i.line(0, 20), "---% ⣿⣿⣿ ⡇⣀ ⢾⣀ ⣮⣵ ⣀⣀");
        for (bluetooth, joined, symbol) in [
            (Bluetooth::Paired, false, "⡇⢸"),
            (Bluetooth::Connected, true, "⡷⢾"),
            (Bluetooth::Pairing, false, "⡇⢸"),
            (Bluetooth::Pairing, true, "⡷⢾"),
        ] {
            i = Info { link: Link::Slot("bt3"), bluetooth, joined, ..i };
            assert_eq!(i.line(0, 20), format!("---% bt3 {symbol} ⢾⣀ ⣮⣵ ⣀⣀"));
        }
    }

    #[test]
    fn switches_are_under_their_symbols() {
        let i = Info { model: "Brailliant BI 40X", link: Link::Slot("bt3"), battery: Some(7), power: Power::Idle, has_perkins: true, ..Info::default() };
        for (cells, short) in [(20, ""), (40, "BI 40X"), (40, "Mantis")] {
            let i = Info { short, ..i };
            assert!(i.line(0, cells).chars().count() <= cells);
            let under = |line, s| i.line(line, cells).chars().enumerate().filter(|&(c, _)| i.switch_at(line, c, cells) == Some(s)).map(|(_, c)| c).collect::<String>();
            for (switch, symbol) in [
                (Switch::Model, short),
                (Switch::Battery, "  7%"),
                (Switch::Connection, "bt3"),
                (Switch::Bluetooth, "⣀⣀"),
                (Switch::Sound, "⢾⣀"),
                (Switch::Keyboard, "⣎⣱"),
                (Switch::Charger, "⣿⣿"),
            ] {
                assert_eq!(under(0, switch), symbol);
            }
            assert_eq!(under(2, Switch::Model), i.model);
            assert_eq!(under(3, Switch::Settings), "open settings");
            assert_eq!((0..cells).filter(|&c| i.switch_at(0, c, cells).is_some()).count(), 15 + short.len());
            assert_eq!(under(CLOCK_LINE, Switch::ClockField(None)), i.line(CLOCK_LINE, cells), "unknown time");
        }
    }

    #[test]
    fn no_keyboard_symbol_or_switch_without_perkins_keys() {
        let i = Info { short: "Mantis", link: Link::Usb, battery: Some(86), power: Power::Charging, perkins_off: true, ..Info::default() };
        assert_eq!(i.line(0, 40), "Mantis    86%   usb   ⣀⣀   ⢾⣀   ⢎⡱");
        assert!((0..40).all(|c| i.switch_at(0, c, 40) != Some(Switch::Keyboard)));
    }

    #[test]
    fn facts_fill_the_cells() {
        let facts = ["Brailliant BI 40X", "s/n 65-4000-000000", "firmware 1a2b3c4d"].map(String::from);
        assert_eq!(pages(&facts, 40), ["Brailliant BI 40X, s/n 65-4000-000000,", "firmware 1a2b3c4d"]);
        assert_eq!(pages(&facts, 20), ["Brailliant BI 40X,", "s/n 65-4000-000000,", "firmware 1a2b3c4d"]);
        let exact = ["a".repeat(18), "b".into(), "c".repeat(20)];
        assert_eq!(pages(&exact[..2], 21), ["a".repeat(18) + ", b"]);
        assert_eq!(pages(&exact[1..], 20), ["b,".to_string(), "c".repeat(20)]);
        assert_eq!(pages(&["n".repeat(25), "humanware".into()], 20), ["n".repeat(20), "nnnnn, humanware".into()]);
        assert_eq!(pages(&["n".repeat(20), "humanware".into()], 20), ["n".repeat(20), "humanware".into()]);
        assert!(pages(&[], 40).is_empty());
        assert_eq!(battery_facts(Some(86), Some(0xc9e0)), ["battery 86%", "4.04 V"]);
        assert_eq!(battery_facts(None, None), ["battery unknown"]);
    }

    #[test]
    fn clock_line() {
        let mut i = Info { clock: Some(1_790_167_870), ..Info::default() };
        assert_eq!(i.line(1, 40), "2026-09-23   12:51:10");
        assert_eq!(i.line(1, 20), "2026-09-23 12:51:10");
        for (cells, fields) in [(40, "0000-11-22   33-44-55-------------------"), (20, "0000-11-22 33-44-55-")] {
            let under = (0..cells).map(|c| i.switch_at(CLOCK_LINE, c, cells));
            let line = i.line(CLOCK_LINE, cells).len();
            assert!(under.eq(fields.chars().enumerate().map(|(c, f)| (c < line).then(|| Switch::ClockField(f.to_digit(10).map(|d| d as usize))))));
        }
        i.clock = None;
        assert_eq!(i.line(1, 20), "---------- --:--:--");
    }
}
