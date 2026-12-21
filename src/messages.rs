// SPDX-License-Identifier: MIT
//! What the firmware itself says on the cells, besides the status line and the facts behind it,
//! and for how long.
//!
//! In lower case, with the slot first. What went wrong is "... failed", what is missing "no ...".

/// The build stops at a message that doesn't fit on the smallest readers.
const CELLS: usize = 20;

macro_rules! messages {
    ($room:expr; $($name:ident = $text:literal;)*) => {
        $(pub const $name: &str = {
            assert!($text.len() <= $room, concat!("'", $text, "' is too long: make it 20 characters or fewer, or implement panning with the thumb keys"));
            $text
        };)*
    };
}

messages! { CELLS;
    STARTING = "starting";
    REBOOTING = "rebooting";
    POWER_OFF = "power off";
    BATTERY_EMPTY = "battery empty";
    CHARGER_CONNECTED = "charger connected";
    CHARGER_DISCONNECTED = "charger disconnected";
    USB_FAILED = "usb failed";
    NO_KEYS = "no keys";
    // Until the screen reader sends braille.
    BRAILLE_DISPLAY = "braille display";

    PERKINS_ON = "perkins on";
    PERKINS_OFF = "perkins off";
    SETTING_NOT_SAVED = "setting not saved";
    SLOTS_NOT_SAVED = "slots not saved";

    BLUETOOTH_ON = "bluetooth on";
    BLUETOOTH_OFF = "bluetooth off";
    BLUETOOTH_STARTING = "bluetooth starting";
    BLUETOOTH_STOPPING = "bluetooth stopping";
    BLUETOOTH_BUSY = "bluetooth busy";
    BLUETOOTH_FAILED = "bluetooth failed";
    NO_BLUETOOTH_YET = "no bluetooth yet";
    PAIRING_STOPPED = "pairing stopped";

    // The stick, and the reader's own storage.
    LOG_SAVED = "log saved";
    NO_STICK = "no stick";
    NO_FIRMWARE = "no firmware";
    ONLY_ON_BI40X = "only on BI 40X";
    INSTALLING = "installing";
    INSTALLED = "installed";
    INSTALL_FAILED = "install failed";
    REMOVING = "removing";
    REMOVED = "removed";
    REMOVE_FAILED = "remove failed";
    CHECKING = "checking";
    UPGRADING = "upgrading";
    UPGRADED = "upgraded: power off";
    UPGRADE_FAILED = "upgrade failed";

    SLEEPING = "sleeping 2 minutes";
    SLEEP_TEST_OK = "sleep test ok";
    SLEEP_TEST_FAILED = "sleep test failed";
    POWER_TEST_STARTED = "power test started";
    POWER_TEST_DONE = "power test done";
    UNPLUG_CHARGER = "unplug charger first";
}

// After the slot's name.
messages! { CELLS - "bt1 ".len();
    PAIRING = "pairing";
    UNPAIRED = "unpaired by host";
    KEY_CHECK_FAILED = "key check failed";
}

// In place of the device's name.
messages! { CELLS - "bt1: ".len();
    EMPTY = "empty";
    UNNAMED = "unnamed";
}

/// One of the messages about a slot.
pub fn slot(slot: &str, text: &str) -> String {
    format!("{slot} {text}")
}

/// A device's name can make this and `paired` longer than the cells.
pub fn slot_device(slot: &str, device: &str) -> String {
    format!("{slot}: {device}")
}

pub fn paired(device: &str) -> String {
    format!("paired: {device}")
}

/// "platform" is the longest, and just fits.
pub fn sleep_test(level: &str) -> String {
    format!("sleep test: {level}")
}

/// How long a message shows, unless said otherwise.
pub const NOTICE: f64 = 3.0;
/// How long a page of details shows: longer, as there is more to read and a key ends it.
const DETAILS: f64 = 10.0;

/// On the cells over everything else, for a while.
pub struct Message {
    pages: Vec<String>, // never empty; the one shown first
    until: f64,
}

impl Message {
    pub fn new(text: &str, until: f64) -> Message {
        Message { pages: vec![text.into()], until }
    }

    pub fn notice(text: &str, now: f64) -> Message {
        Message::new(text, now + NOTICE)
    }

    /// In pages for the thumb keys; `None` without any.
    pub fn details(pages: Vec<String>, now: f64) -> Option<Message> {
        (!pages.is_empty()).then_some(Message { pages, until: now + DETAILS })
    }

    pub fn text(&self) -> &str {
        &self.pages[0]
    }

    pub fn until(&self) -> f64 {
        self.until
    }

    pub fn over(&self, now: f64) -> bool {
        now >= self.until
    }

    /// The next or previous page; returns whether there is more than one.
    pub fn turn_page(&mut self, forward: bool, now: f64) -> bool {
        if self.pages.len() < 2 {
            return false;
        }
        if forward {
            self.pages.rotate_left(1);
        } else {
            self.pages.rotate_right(1);
        }
        self.until = now + DETAILS;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notice_is_over_after_3_s() {
        let mut m = Message::notice(LOG_SAVED, 10.0);
        assert_eq!((m.text(), m.until()), ("log saved", 13.0));
        assert!(!m.over(12.9) && m.over(13.0));
        assert!(!m.turn_page(true, 12.0), "only one page");
        assert_eq!(m.until(), 13.0);
        assert!(!Message::new(NO_KEYS, f64::INFINITY).over(1e9));
    }

    #[test]
    fn details_turn_both_ways_and_each_page_stays_10_s() {
        let mut m = Message::details(["a", "b", "c"].map(String::from).to_vec(), 0.0).unwrap();
        assert_eq!((m.text(), m.until()), ("a", 10.0));
        for (forward, text) in [(true, "b"), (true, "c"), (true, "a"), (false, "c"), (false, "b")] {
            assert!(m.turn_page(forward, 5.0));
            assert_eq!((m.text(), m.until()), (text, 15.0));
        }
        assert!(Message::details(Vec::new(), 0.0).is_none());
    }

    #[test]
    fn the_slot_comes_first() {
        assert_eq!(slot("bt1", PAIRING), "bt1 pairing");
        assert_eq!(slot_device("bt1", EMPTY), "bt1: empty");
    }
}
