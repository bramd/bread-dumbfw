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
    /// Stock's setting: we don't drive the Bluetooth chip yet, so never ⣿ (connected).
    pub bluetooth: bool,
    pub battery: Option<u8>,
    pub charging: bool,
    pub perkins_off: bool,
    /// Seconds since 1970, local time.
    pub clock: Option<i64>,
}

impl Info {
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
    fn clock_line() {
        let mut i = Info { clock: Some(1_790_167_870), ..Info::default() };
        assert_eq!(i.line(1, 40), "2026-09-23  12:51:10");
        assert_eq!(i.line(1, 20), "2026-09-23 12:51:10");
        i.clock = None;
        assert_eq!(i.line(1, 20), "---------- --:--:--");
    }
}
