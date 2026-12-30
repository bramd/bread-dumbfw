// SPDX-License-Identifier: MIT
//! What the firmware itself says on the cells, besides the status line and the facts behind it,
//! and for how long.
//!
//! In lower case, with the slot first. What went wrong is "... failed", what is missing "no ...".

use crate::status::pages;

/// The build stops at a message that doesn't fit on the smallest readers.
const CELLS: usize = 20;

/// A new message replaces that of its own group, and stands before those of the others.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Group {
    Conn,
    Set,
    Power,
    /// What is written: log, settings, slots.
    Save,
    /// What came of a job: installing, a test.
    Job,
    /// Alone, until another of these or what came of the job.
    Stay,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Text {
    pub group: Group,
    /// With `{slot}`, `{device}`, `{number}` and `{on}` still to fill in.
    pub text: &'static str,
    number: u32,
}

impl Text {
    pub fn with(self, number: u32) -> Text {
        Text { number, ..self }
    }

    pub fn on(self, on: bool) -> Text {
        self.with(on as u32)
    }

    /// Without a slot or device in it.
    pub fn plain(&self) -> String {
        self.fill("", "")
    }

    pub fn fill(&self, slot: &str, device: &str) -> String {
        let on = if self.number == 0 { "off" } else { "on" };
        self.text.replace("{on}", on).replace("{number}", &self.number.to_string()).replace("{slot}", slot).replace("{device}", device)
    }
}

/// The cells a text takes with a slot's name or a number up to 99 in it. A device's name may be
/// longer than the cells: then it pans.
const fn length(text: &str) -> usize {
    let (text, mut i, mut n) = (text.as_bytes(), 0, 0);
    while i < text.len() {
        if text[i] == b'{' {
            n += match text[i + 1] {
                b's' => "bt1".len(),
                b'n' => "99".len(),
                b'o' => "off".len(),
                _ => 0,
            };
            while text[i] != b'}' {
                i += 1;
            }
        } else {
            n += 1;
        }
        i += 1;
    }
    n
}

macro_rules! messages {
    ($group:expr; $($name:ident = $text:literal;)*) => {
        $(pub const $name: Text = {
            assert!(length($text) <= CELLS, "this message doesn't fit on 20 cells");
            Text { group: $group, text: $text, number: 0 }
        };)*
    };
}

messages! { Group::Conn;
    CONN_USB = "usb";
    CONN_DEVICE = "{slot}: {device}";
    CONN_NO_HOST = "no host";
    CONN_USB_FAILED = "usb failed";
    // The protocol, until a screen reader sends anything.
    CONN_UNKNOWN = "unknown";
    CONN_HUMANWARE = "humanware";
    CONN_STANDARD = "standard";
    CONN_PAIRING = "{slot} pairing";
    CONN_PAIRING_STOPPED = "pairing stopped";
    CONN_PAIRED = "paired: {device}";
    CONN_UNPAIRED = "{slot} unpaired by host";
    CONN_KEY_CHECK_FAILED = "{slot} key check failed";
    CONN_ALREADY_EMPTY = "{slot} already empty";
    CONN_NO_SLOT = "no slot in use";
}

messages! { Group::Set;
    SET_SOUND = "sound: {on}";
    SET_PERKINS = "perkins: {on}";
    SET_DST = "daylight saving: {on}";
    SET_CANCELED = "canceled";
    SET_SLEEP = "sleep: {number} min";
    SET_SLEEP_NEVER = "sleep: never";
    SET_POWER_OFF = "power off: {number} h";
    SET_POWER_OFF_NEVER = "power off: never";
    SET_SLOT = "slot: bt{number}";
    SET_SLOT_USB = "slot: usb";
    SET_BLUETOOTH = "bluetooth: {on}";
    SET_BLUETOOTH_STARTING = "bluetooth starting";
    SET_BLUETOOTH_STOPPING = "bluetooth stopping";
    SET_BLUETOOTH_BUSY = "bluetooth busy";
    SET_BLUETOOTH_FAILED = "bluetooth failed";
    SET_NO_BLUETOOTH_YET = "no bluetooth yet";
}

messages! { Group::Power;
    POWER_CHARGER_CONNECTED = "charger connected";
    POWER_CHARGER_DISCONNECTED = "charger disconnected";
}

messages! { Group::Save;
    SAVE_LOG_SAVED = "log saved";
    SAVE_LOG_FAILED = "log not saved";
    SAVE_SETTING_FAILED = "setting not saved";
    SAVE_SLOTS_FAILED = "slots not saved";
}

messages! { Group::Job;
    JOB_INSTALLED = "installed";
    JOB_INSTALL_FAILED = "install failed";
    JOB_REMOVED = "removed";
    JOB_REMOVE_FAILED = "remove failed";
    JOB_UPGRADE_FAILED = "upgrade failed";
    JOB_NO_STICK = "no usb";
    JOB_NO_FIRMWARE = "no firmware";
    JOB_NOT_ON_THIS_MODEL = "not on this model";
    JOB_OLD_VERSION = "old version started";
    JOB_BOOT_SETUP_FAILED = "boot setup failed";
    JOB_SLEEP_TEST_OK = "sleep test ok";
    JOB_SLEEP_TEST_FAILED = "sleep test failed";
    JOB_POWER_TEST_STARTED = "power test started";
    JOB_POWER_TEST_DONE = "power test done";
    JOB_UNPLUG_CHARGER = "unplug charger first";
}

messages! { Group::Stay;
    // Before there is anything else to show.
    STAY_STARTING = "starting";
    STAY_STARTING_STOCK = "starting stock";
    STAY_STARTING_STICK = "starting usb";
    STAY_POWER_OFF = "power off";
    STAY_BATTERY_EMPTY = "battery empty";
    STAY_NO_KEYS = "no keys";
    STAY_INSTALLING = "installing";
    STAY_REMOVING = "removing";
    STAY_CHECKING = "checking";
    STAY_UPGRADING = "upgrading";
    STAY_UPGRADED = "upgraded: power off";
    STAY_TEST_FREEZER = "sleep test: freezer";
    STAY_TEST_DEVICES = "sleep test: devices";
    STAY_TEST_PLATFORM = "sleep test: platform";
    STAY_TEST_CORE = "sleep test: core";
    STAY_SLEEPING = "sleeping a minute";
    STAY_POWER_TEST_DONE = "power test done";
}

// Not messages: in place of a device's name, and of braille until the host sends any.
pub const EMPTY: &str = "empty";
pub const UNNAMED: &str = "unnamed";
pub const BRAILLE_DISPLAY: &str = "braille display";

/// How long messages show, in seconds, after the last one came.
pub const NOTICE: f64 = 3.0;
/// How long a page of details shows: longer, as there is more to read and a key ends it.
const DETAILS: f64 = 10.0;

/// On the cells over everything else, for a while: messages or details. The thumb keys go
/// through its pages, and each time it stays that long again.
pub struct Message {
    /// The newest first; none for details.
    texts: Vec<(Group, String)>,
    pages: Vec<String>,
    page: usize,
    /// From the last page back to the first.
    round: bool,
    seconds: f64,
    until: f64,
}

impl Message {
    /// Along with the messages `there`, or in place of details. None if it can't be shown now.
    pub fn notice(there: Option<&Message>, group: Group, text: String, now: f64) -> Option<Message> {
        let there = there.filter(|m| !m.over(now)); // the main loop may be late to take it away
        if there.is_some_and(Message::stays) && !matches!(group, Group::Job | Group::Stay) {
            return None;
        }
        let kept = there.into_iter().flat_map(|m| &m.texts).filter(|t| t.0 != group && t.0 != Group::Stay && group != Group::Stay);
        let texts: Vec<_> = std::iter::once((group, text)).chain(kept.cloned()).collect();
        let pages = pages(&texts.iter().map(|t| t.1.clone()).collect::<Vec<_>>(), crate::cells());
        let seconds = if group == Group::Stay { f64::INFINITY } else { NOTICE };
        Some(Message { texts, pages, page: 0, round: false, seconds, until: now + seconds })
    }

    pub fn details(facts: &[String], now: f64) -> Message {
        Message { texts: Vec::new(), pages: pages(facts, crate::cells()), page: 0, round: true, seconds: DETAILS, until: now + DETAILS }
    }

    pub fn stays(&self) -> bool {
        self.until == f64::INFINITY
    }

    pub fn text(&self) -> &str {
        self.pages.get(self.page).map_or("", String::as_str)
    }

    pub fn until(&self) -> f64 {
        self.until
    }

    pub fn over(&self, now: f64) -> bool {
        now >= self.until
    }

    /// A thumb key: the next or previous page. Returns whether it is another one.
    pub fn turn_page(&mut self, forward: bool, now: f64) -> bool {
        self.until = now + self.seconds;
        let before = self.page;
        let last = self.pages.len().saturating_sub(1);
        self.page = match (forward, self.round) {
            (true, true) if before == last => 0,
            (false, true) if before == 0 => last,
            (true, _) => last.min(before + 1),
            (false, _) => before.saturating_sub(1),
        };
        self.page != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The messages one after the other, and what is there then.
    fn shown(texts: &[Text]) -> Message {
        texts.iter().fold(None, |there: Option<Message>, t| Message::notice(there.as_ref(), t.group, t.fill("bt1", "phone"), 0.0).or(there)).unwrap()
    }

    const ONE_OF_EACH: [Text; 5] = [CONN_DEVICE, SET_SOUND, POWER_CHARGER_CONNECTED, SAVE_LOG_SAVED, JOB_INSTALLED];

    #[test]
    fn a_message_replaces_its_own_group_and_goes_before_the_others() {
        let all = |m: Message| m.texts.into_iter().map(|t| t.1).collect::<Vec<_>>();
        assert_eq!(all(shown(&ONE_OF_EACH)), ["installed", "log saved", "charger connected", "sound: off", "bt1: phone"]);
        for text in ONE_OF_EACH {
            let other = Text { text: "new", ..text };
            let mut want = all(shown(&ONE_OF_EACH));
            want.retain(|t| *t != text.fill("bt1", "phone"));
            want.insert(0, "new".into());
            assert_eq!(all(shown(&[&ONE_OF_EACH[..], &[other]].concat())), want);
        }
    }

    #[test]
    fn what_stays_is_alone_until_the_job_is_done() {
        let there = shown(&[&ONE_OF_EACH[..], &[STAY_INSTALLING]].concat());
        assert_eq!((there.text(), there.texts.len(), there.until()), ("installing", 1, f64::INFINITY));
        for text in ONE_OF_EACH {
            let new = Message::notice(Some(&there), text.group, text.text.into(), 5.0);
            assert_eq!(new.map(|m| (m.text().to_string(), m.until())), (text == JOB_INSTALLED).then(|| ("installed".into(), 8.0)));
        }
        assert_eq!(shown(&[STAY_CHECKING, STAY_UPGRADING]).text(), "upgrading");
        assert_eq!(shown(&[STAY_INSTALLING, JOB_INSTALLED, SAVE_LOG_SAVED]).pages.concat(), "log saved, installed");
    }

    #[test]
    fn a_new_message_starts_the_time_and_the_pages_again() {
        let long = "x".repeat(crate::cells());
        let mut m = Message::notice(None, Group::Conn, long.clone() + "y", 0.0).unwrap();
        assert!(m.turn_page(true, 1.0));
        let m = Message::notice(Some(&m), Group::Save, "z".into(), 2.0).unwrap();
        assert_eq!((m.text(), m.until()), ("z,", 5.0));
        assert_eq!(m.pages[1..], [long, "y".into()]);
    }

    #[test]
    fn details_and_messages_replace_each_other() {
        let details = Message::details(&["fact".into()], 0.0);
        let m = Message::notice(Some(&details), Group::Set, "sound: on".into(), 1.0).unwrap();
        assert_eq!((m.pages.concat(), m.until()), ("sound: on".into(), 4.0));
    }

    #[test]
    fn a_message_whose_time_is_over_does_not_come_back() {
        let there = shown(&[JOB_INSTALLED]);
        for (now, text) in [(2.9, "log saved, installed"), (3.0, "log saved")] {
            assert_eq!(Message::notice(Some(&there), Group::Save, "log saved".into(), now).unwrap().pages.concat(), text);
        }
    }

    #[test]
    fn a_device_cannot_have_a_slot_filled_in() {
        assert_eq!(CONN_DEVICE.fill("bt1", "{slot}"), "bt1: {slot}");
        assert_eq!([CONN_DEVICE, CONN_PAIRED, CONN_USB, SET_SLEEP, SET_SOUND].map(|t| length(t.text)), [5, 8, 3, 13, 10]);
        assert_eq!([true, false].map(|on| SET_SOUND.on(on).plain()), ["sound: on", "sound: off"]);
    }

    #[test]
    fn a_notice_is_over_3_s_after_the_last_thumb_key() {
        let mut m = Message::notice(None, Group::Save, "log saved".into(), 10.0).unwrap();
        assert_eq!((m.text(), m.until()), ("log saved", 13.0));
        assert!(!m.over(12.9) && m.over(13.0));
        assert!(!m.turn_page(true, 12.0), "only one page");
        assert_eq!((m.text(), m.until()), ("log saved", 15.0));
        let mut m = shown(&[STAY_INSTALLING]);
        m.turn_page(true, 1.0);
        assert!(!m.over(1e9), "stays until something replaces it");
    }

    #[test]
    fn a_long_notice_pans_and_stops_at_both_ends() {
        let pages = ["é".repeat(crate::cells()), "b".repeat(crate::cells()), "c".into()];
        let notice = |text| Message::notice(None, Group::Conn, text, 0.0).unwrap();
        let mut m = notice(pages.concat());
        assert_eq!(m.text(), pages[0]);
        for (forward, turned, page) in [(false, false, 0), (true, true, 1), (true, true, 2), (true, false, 2), (false, true, 1)] {
            assert_eq!((m.turn_page(forward, 1.0), m.text()), (turned, pages[page].as_str()));
        }
        assert!(!notice(pages[0].clone()).turn_page(true, 0.0), "just fits");
    }

    #[test]
    fn details_go_round_and_each_page_stays_10_s() {
        let pages = ["a", "b", "c"].map(|t| t.repeat(crate::cells()));
        let mut m = Message::details(&pages, 0.0);
        assert_eq!((m.text(), m.until()), (pages[0].as_str(), 10.0));
        for (forward, page) in [(true, 1), (true, 2), (true, 0), (false, 2), (false, 1)] {
            assert!(m.turn_page(forward, 5.0));
            assert_eq!((m.text(), m.until()), (pages[page].as_str(), 15.0));
        }
    }
}
