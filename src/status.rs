// SPDX-License-Identifier: MIT
//! The reader's own status lines, shown without a host or after a press on Home.

use crate::clock;

/// How many lines the thumb keys go through. Line 0 is always the first one shown.
pub const LINES: usize = 2;
/// The line with the running clock.
pub const CLOCK_LINE: usize = 1;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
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

#[derive(Clone, Debug, Default)]
pub struct Info {
    pub model: &'static str,
    pub link: Link,
    pub bluetooth: Bluetooth,
    pub battery: Option<u8>,
    pub charging: bool,
    pub perkins_off: bool,
    /// Seconds since 1970, local time.
    pub clock: Option<i64>,
}

/// What a routing key above the first line switches, or shows more about.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Switch {
    Model,
    /// The connection in use.
    Connection,
    Bluetooth,
    Battery,
    Charger,
    Keyboard,
}

impl Info {
    /// The switch under cell `cell` of the first line.
    pub fn switch_at(&self, cell: usize, cells: usize) -> Option<Switch> {
        let gap = if cells >= 40 { 2 } else { 1 };
        // Blocks as in `line`: the link, 3 cells and a space, comes before Bluetooth; the
        // battery, 4, and charging, 2, before the keyboard.
        let model = self.model.chars().count();
        let bluetooth = model + gap + 4;
        let battery = bluetooth + 1 + gap;
        let charging = battery + 4 + gap;
        let keyboard = charging + 2 + gap;
        match cell {
            c if c < model => Some(Switch::Model),
            c if (bluetooth - 4..bluetooth - 1).contains(&c) => Some(Switch::Connection),
            c if c == bluetooth => Some(Switch::Bluetooth),
            c if (battery..battery + 4).contains(&c) => Some(Switch::Battery),
            // Also while they are empty: why it isn't charging is worth a look too.
            c if c == charging || c == charging + 1 => Some(Switch::Charger),
            c if c == keyboard || c == keyboard + 1 => Some(Switch::Keyboard),
            _ => None,
        }
    }

    /// Every block keeps its width, so nothing shifts when a value changes.
    pub fn line(&self, line: usize, cells: usize) -> String {
        let gap = if cells >= 40 { "  " } else { " " };
        if line == CLOCK_LINE {
            let (date, time) = self.clock.map_or(("----------".into(), "--:--:--".into()), clock::date_time);
            return [date, time].join(gap);
        }
        let link = match self.link {
            Link::None => "⠤⠤⠤",
            Link::Usb => "usb",
            Link::WrongRole => "⠿⠿⠿",
            Link::Slot(name) => name,
        };
        let bluetooth = match self.bluetooth {
            Bluetooth::Off => "⠤",
            Bluetooth::On => "⣤",
            Bluetooth::Paired => "⣶",
            Bluetooth::Connected => "⣿",
            Bluetooth::Pairing => "⣉",
        };
        let link = format!("{link} {bluetooth}");
        let battery = self.battery.map_or("---%".into(), |b| format!("{b:>3}%"));
        let charging = if self.charging { "⢎⡱" } else { "  " };
        let keyboard = if self.perkins_off { "⣮⣵" } else { "⣎⣱" };
        [self.model, &link, &battery, charging, keyboard].join(gap)
    }
}

/// Puts facts together as they fit on the cells. A comma at the end: there is more.
pub fn pages(facts: &[String], cells: usize) -> Vec<String> {
    let mut pages: Vec<String> = Vec::new();
    for (i, fact) in facts.iter().enumerate() {
        let comma = (i + 1 < facts.len()) as usize;
        match pages.last_mut() {
            Some(page) if page.chars().count() + 1 + fact.chars().count() + comma <= cells => {
                page.push(' ');
                page.push_str(fact);
            }
            _ => pages.push(fact.clone()),
        }
        if comma == 1 {
            pages.last_mut().unwrap().push(',');
        }
    }
    pages
}

/// The battery as the gauge has it: its charge, and its raw voltage word.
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
        let mut i = Info { model: "BI 40X", link: Link::Usb, battery: Some(86), charging: true, ..Info::default() };
        assert_eq!(i.line(0, 40), "BI 40X  usb ⠤   86%  ⢎⡱  ⣎⣱");
        i = Info { model: "20X", perkins_off: true, bluetooth: Bluetooth::On, battery: Some(100), ..Info::default() };
        assert_eq!(i.line(0, 20), "20X ⠤⠤⠤ ⣤ 100%    ⣮⣵");
        assert_eq!(i.line(0, 20).chars().count(), 20);
        i = Info { link: Link::WrongRole, battery: None, ..i };
        assert_eq!(i.line(0, 20), "20X ⠿⠿⠿ ⣤ ---%    ⣮⣵");
        for (bluetooth, symbol) in [(Bluetooth::Paired, '⣶'), (Bluetooth::Connected, '⣿'), (Bluetooth::Pairing, '⣉')] {
            i = Info { link: Link::Slot("bt3"), bluetooth, ..i };
            assert_eq!(i.line(0, 20), format!("20X bt3 {symbol} ---%    ⣮⣵"));
        }
    }

    #[test]
    fn switches_are_under_their_symbols() {
        for (model, cells) in [("BI 40X", 40), ("Mantis Q40", 40), ("20X", 20)] {
            for (bluetooth, perkins_off, symbols) in [(Bluetooth::On, false, "bt3⣤⣎⣱"), (Bluetooth::Paired, true, "bt3⣶⣮⣵")] {
                let i = Info { model, link: Link::Slot("bt3"), bluetooth, perkins_off, battery: Some(100), charging: true, ..Info::default() };
                assert_eq!((0..40).filter(|&c| i.switch_at(c, cells) == Some(Switch::Model)).count(), model.len());
                let under = |s| i.line(0, cells).chars().enumerate().filter(|&(c, _)| i.switch_at(c, cells) == Some(s)).map(|(_, c)| c).collect::<String>();
                assert_eq!((under(Switch::Battery).as_str(), under(Switch::Charger).as_str()), ("100%", "⢎⡱"));
                let line: Vec<char> = i.line(0, cells).chars().collect();
                let found: Vec<(char, Switch)> = (0..line.len()).filter_map(|c| Some((line[c], i.switch_at(c, cells)?))).filter(|f| !matches!(f.1, Switch::Model | Switch::Battery | Switch::Charger)).collect();
                assert_eq!(found.iter().map(|f| f.0).collect::<String>(), symbols);
                let c = Switch::Connection;
                assert_eq!(found.iter().map(|f| f.1).collect::<Vec<_>>(), [c, c, c, Switch::Bluetooth, Switch::Keyboard, Switch::Keyboard]);
            }
        }
    }

    #[test]
    fn facts_fill_the_cells() {
        let facts = ["Brailliant BI 40X", "s/n 65-4000-000000", "firmware 1a2b3c4d"].map(String::from);
        assert_eq!(pages(&facts, 40), ["Brailliant BI 40X, s/n 65-4000-000000,", "firmware 1a2b3c4d"]);
        assert_eq!(pages(&facts, 20), ["Brailliant BI 40X,", "s/n 65-4000-000000,", "firmware 1a2b3c4d"]);
        let exact = ["a".repeat(18), "b".into(), "c".repeat(20)];
        assert_eq!(pages(&exact[..2], 21), ["a".repeat(18) + ", b"]);
        assert_eq!(pages(&exact[1..], 20), ["b,".to_string(), "c".repeat(20)]);
        assert!(pages(&[], 40).is_empty());
        assert_eq!(battery_facts(Some(86), Some(0xc9e0)), ["battery 86%", "4.04 V"]);
        assert_eq!(battery_facts(None, None), ["battery unknown"]);
    }

    #[test]
    fn clock_line() {
        let mut i = Info { clock: Some(1_790_167_870), ..Info::default() };
        assert_eq!(i.line(1, 40), "2026-09-23  12:51:10");
        assert_eq!(i.line(1, 20), "2026-09-23 12:51:10");
        i.clock = None;
        assert_eq!(i.line(1, 20), "---------- --:--:--");
    }
}
