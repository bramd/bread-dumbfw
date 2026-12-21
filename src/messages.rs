// SPDX-License-Identifier: MIT
//! What the firmware itself says on the cells, besides the status line and the facts behind it.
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
