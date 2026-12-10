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
}

#[derive(Clone, Debug, Default)]
pub struct Info {
    pub model: &'static str,
    pub link: Link,
    /// The chip is on. Nothing can connect yet, so never ⣿ (connected).
    pub bluetooth: bool,
    pub battery: Option<u8>,
    pub charging: bool,
    pub perkins_off: bool,
    /// Seconds since 1970, local time.
    pub clock: Option<i64>,
}

/// What a routing key above the first line switches.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Switch {
    Bluetooth,
    Keyboard,
}

impl Info {
    /// The switch under cell `cell` of the first line.
    pub fn switch_at(&self, cell: usize, cells: usize) -> Option<Switch> {
        let gap = if cells >= 40 { 2 } else { 1 };
        // Blocks as in `line`: the link, 3 cells and a space, comes before Bluetooth; the
        // battery, 4, and charging, 2, before the keyboard.
        let bluetooth = self.model.chars().count() + gap + 4;
        let keyboard = bluetooth + 1 + gap + 4 + gap + 2 + gap;
        match cell {
            c if c == bluetooth => Some(Switch::Bluetooth),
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
        };
        let bluetooth = if self.bluetooth { "⣤" } else { "⠤" };
        let link = format!("{link} {bluetooth}");
        let battery = self.battery.map_or("---%".into(), |b| format!("{b:>3}%"));
        let charging = if self.charging { "⢎⡱" } else { "  " };
        let keyboard = if self.perkins_off { "⣮⣵" } else { "⣎⣱" };
        [self.model, &link, &battery, charging, keyboard].join(gap)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_line() {
        let mut i = Info { model: "BI 40X", link: Link::Usb, battery: Some(86), charging: true, ..Info::default() };
        assert_eq!(i.line(0, 40), "BI 40X  usb ⠤   86%  ⢎⡱  ⣎⣱");
        i = Info { model: "20X", perkins_off: true, bluetooth: true, battery: Some(100), ..Info::default() };
        assert_eq!(i.line(0, 20), "20X ⠤⠤⠤ ⣤ 100%    ⣮⣵");
        assert_eq!(i.line(0, 20).chars().count(), 20);
        i = Info { link: Link::WrongRole, battery: None, ..i };
        assert_eq!(i.line(0, 20), "20X ⠿⠿⠿ ⣤ ---%    ⣮⣵");
    }

    #[test]
    fn switches_are_under_their_symbols() {
        for (model, cells) in [("BI 40X", 40), ("Mantis Q40", 40), ("20X", 20)] {
            for (bluetooth, perkins_off, symbols) in [(true, false, "⣤⣎⣱"), (true, true, "⣤⣮⣵")] {
                let i = Info { model, link: Link::Usb, bluetooth, perkins_off, battery: Some(100), charging: true, ..Info::default() };
                let line: Vec<char> = i.line(0, cells).chars().collect();
                let found: Vec<(char, Switch)> = (0..line.len()).filter_map(|c| Some((line[c], i.switch_at(c, cells)?))).collect();
                assert_eq!(found.iter().map(|f| f.0).collect::<String>(), symbols);
                assert_eq!(found.iter().map(|f| f.1).collect::<Vec<_>>(), [Switch::Bluetooth, Switch::Keyboard, Switch::Keyboard]);
            }
        }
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
