// SPDX-License-Identifier: MIT
//! Stock's user settings that we respect, from the XML files on its profile partition.
//! Anything missing or unreadable means stock's default.

use crate::keys::{DOTS, SPACE_CODE};
use crate::messages::Text;
use crate::stock_xml::{bool_value, element, on_off, value, with_element, with_value};
use crate::{messages, now, partition, say};

pub const PART: &str = "/dev/mmcblk0p6";
const CONFIG: &str = "userprofile/globalConfig.xml";
const USER_TIME: &str = "userprofile/userTime.xml";
/// The larger one, globalConfig.xml, is about 4 kB.
const CONFIG_MAX: u64 = 256 * 1024;
const NEW_CONFIG: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<BrailleReaderProfile version=\"0.4\">\n</BrailleReaderProfile>\n";
const NEW_USER_TIME: &str =
    "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<UserTime>\n    <Offset>0</Offset>\n    <DST>off</DST>\n</UserTime>\n";

const AIRPLANE: &str = "AirplaneMode";

/// One of stock's settings.
#[derive(Clone, Copy)]
pub struct Item {
    pub name: &'static str,
    field: Field,
}

#[derive(Clone, Copy)]
enum Field {
    Bool(fn(&mut Settings) -> &mut bool),
    Minutes(fn(&mut Settings) -> &mut u32),
    // These two in userTime.xml.
    Seconds(fn(&mut Settings) -> &mut i64),
    OnOff(fn(&mut Settings) -> &mut bool),
}

impl Item {
    /// None leaves the default: it isn't there, or not in a form we know.
    fn read(self, config: &str, user_time: &str, settings: &mut Settings) -> Option<()> {
        match self.field {
            Bool(field) => *field(settings) = bool_value(config, self.name)?,
            Minutes(field) => *field(settings) = value(config, self.name)?.parse().ok()?,
            Seconds(field) => *field(settings) = element(user_time, self.name)?.parse().ok()?,
            OnOff(field) => *field(settings) = on_off(element(user_time, self.name)?)?,
        }
        Some(())
    }
}

impl Field {
    fn file(self) -> &'static str {
        match self {
            Bool(_) | Minutes(_) => CONFIG,
            Seconds(_) | OnOff(_) => USER_TIME,
        }
    }

    /// For a file that isn't there, or that a power cut left empty.
    fn new_file(self) -> &'static str {
        match self {
            Bool(_) | Minutes(_) => NEW_CONFIG,
            Seconds(_) | OnOff(_) => NEW_USER_TIME,
        }
    }

    /// As stock writes it.
    fn text(self, settings: &mut Settings) -> String {
        match self {
            Bool(field) => field(settings).to_string(),
            Minutes(field) => field(settings).to_string(),
            Seconds(field) => field(settings).to_string(),
            OnOff(field) => if *field(settings) { "on" } else { "off" }.into(),
        }
    }
}

use Field::{Bool, Minutes, OnOff, Seconds};

pub const SOUND: Item = Item { name: "Beep", field: Bool(|s| &mut s.sound) };
pub const DISABLE_PERKINS: Item = Item { name: "DisablePerkinsInTerminal", field: Bool(|s| &mut s.disable_perkins) };
/// Only on with `AIRPLANE` off, so switching it on ends that too.
pub const BLUETOOTH: Item = Item { name: "BluetoothEnabled", field: Bool(|s| &mut s.bluetooth) };

pub const SLEEP: Item = Item { name: "SleepTimeout", field: Minutes(|s| &mut s.sleep_minutes) };
pub const POWER_OFF: Item = Item { name: "AutoPowerOffTimeout", field: Minutes(|s| &mut s.off_minutes) };
pub const CLOCK_OFFSET: Item = Item { name: "Offset", field: Seconds(|s| &mut s.clock_offset) };
pub const DST: Item = Item { name: "DST", field: OnOff(|s| &mut s.dst) };

/// The sleep times to choose from; 0 is never. Stock takes any up to 60.
const SLEEP_CHOICES: [u32; 10] = [0, 1, 2, 3, 5, 10, 15, 30, 45, 60];

/// What stock takes, in whole hours; 0 is never.
const MAX_OFF_HOURS: u32 = 4;

const ITEMS: [Item; 7] = [SOUND, DISABLE_PERKINS, BLUETOOTH, SLEEP, POWER_OFF, CLOCK_OFFSET, DST];

/// The settings in use. The defaults are those of stock's DefaultSettingsValues.xml.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    /// Keep the braille keyboard from the host, as stock's terminal does.
    pub disable_perkins: bool,
    /// Bluetooth switched on, and stock's airplane mode off.
    pub bluetooth: bool,
    /// Off, the reader makes no sound at all.
    pub sound: bool,
    /// Seconds from the hardware clock to local time without daylight saving. Stock takes the
    /// seconds of the time the user chose as 00, so it is usually up to a minute below the
    /// time zone's: 3574 for UTC+1, say.
    pub clock_offset: i64,
    /// Daylight saving: an hour more.
    pub dst: bool,
    /// Minutes without activity until the cells go off; 0 is never.
    pub sleep_minutes: u32,
    /// Minutes asleep until the reader switches off; 0 is never.
    pub off_minutes: u32,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings { disable_perkins: false, bluetooth: false, sound: true, clock_offset: 0, dst: false, sleep_minutes: 5, off_minutes: 180 }
    }
}

impl Settings {
    fn from_xml(config: &str, user_time: &str) -> Settings {
        let mut settings = Settings::default();
        for item in ITEMS {
            if item.read(config, user_time, &mut settings).is_none() {
                say!("settings: no usable {}, using the default", item.name);
            }
        }
        settings.bluetooth &= bool_value(config, AIRPLANE) != Some(true);
        settings.sleep_minutes = nearest_choice(settings.sleep_minutes);
        settings
    }

    /// Seconds from the hardware clock to local time.
    pub fn utc_offset(&self) -> i64 {
        self.clock_offset.saturating_add(if self.dst { 3600 } else { 0 })
    }

    /// Whether a key with this HumanWare code stays on the reader. Stock's terminal
    /// drops dots 1-8 (codes 2-9) and both space bars (10), and nothing else.
    pub fn blocks(&self, code: u8) -> bool {
        self.disable_perkins && (DOTS.contains(&code) || code == SPACE_CODE)
    }

    pub fn perkins_text(&self) -> Text {
        if self.disable_perkins { messages::SET_PERKINS_OFF } else { messages::SET_PERKINS_ON }
    }

    pub fn sound_text(&self) -> Text {
        if self.sound { messages::SET_SOUND_ON } else { messages::SET_SOUND_OFF }
    }

    pub fn dst_text(&self) -> Text {
        if self.dst { messages::SET_DST_ON } else { messages::SET_DST_OFF }
    }

    pub fn next_sleep_minutes(&self) -> u32 {
        SLEEP_CHOICES.into_iter().find(|&c| c > self.sleep_minutes).unwrap_or(0)
    }

    pub fn sleep_text(&self) -> Text {
        if self.sleep_minutes == 0 { messages::SET_SLEEP_NEVER } else { messages::SET_SLEEP.with(self.sleep_minutes) }
    }

    pub fn next_off_minutes(&self) -> u32 {
        (self.off_minutes / 60 + 1) % (MAX_OFF_HOURS + 1) * 60
    }

    pub fn off_text(&self) -> Text {
        if self.off_minutes == 0 { messages::SET_POWER_OFF_NEVER } else { messages::SET_POWER_OFF.with(self.off_minutes / 60) }
    }
}

/// The longest of two that are as near.
fn nearest_choice(minutes: u32) -> u32 {
    SLEEP_CHOICES.into_iter().rev().min_by_key(|c| c.abs_diff(minutes)).unwrap()
}

/// The item's file with this text for it, new if there is none, or None if nothing changes.
/// Bluetooth on also ends stock's airplane mode, which would keep it off at the next start.
fn changed(xml: &str, Item { name, field, .. }: Item, text: &str) -> Result<Option<String>, String> {
    let with = if field.file() == CONFIG { with_value } else { with_element };
    let old = if xml.trim().is_empty() { field.new_file() } else { xml };
    let mut new = with(old, name, text).map_err(|e| format!("{name}: {e}"))?;
    if name == BLUETOOTH.name && text == "true" && bool_value(xml, AIRPLANE) == Some(true) {
        new = with_value(&new, AIRPLANE, "false").map_err(|e| format!("{AIRPLANE}: {e}"))?;
    }
    Ok((new != xml).then_some(new))
}

/// Saves one setting in stock's file, in a thread. `settings` is asked for when it is our turn,
/// so with two saves at once the last one writes the newest value.
pub fn save(item: Item, settings: fn() -> Settings, failed: fn()) {
    std::thread::spawn(move || {
        if let Err(e) = write(item, settings) {
            say!("settings: {} not saved: {e}", item.name);
            failed();
        }
    });
}

/// Only on the reader.
fn write(item: Item, settings: fn() -> Settings) -> Result<(), String> {
    if std::process::id() != 1 {
        return Err("not on a reader".into());
    }
    let begin = now();
    let mut text = String::new();
    partition::replace_file(PART, item.field.file(), CONFIG_MAX, |xml| {
        text = item.field.text(&mut settings());
        changed(xml, item, &text)
    })?;
    say!("settings: saved {} {text} in {:.0} ms", item.name, (now() - begin) * 1000.0);
    Ok(())
}

/// Never fails: the defaults stand in for whatever can't be read.
pub fn load() -> Settings {
    let files = partition::read(PART, |dir| {
        [CONFIG, USER_TIME].map(|name| {
            let text = partition::read_text_if_there(&format!("{dir}/{name}"), CONFIG_MAX);
            text.and_then(|t| t.ok_or("not there".into())).unwrap_or_else(|e| {
                say!("settings: {name}: {e}");
                String::new()
            })
        })
    });
    let settings = match files {
        Ok([config, user_time]) => Settings::from_xml(&config, &user_time),
        Err(e) => {
            say!("settings: {e}; using the defaults");
            Settings::default()
        }
    };
    say!("settings: {}", settings.perkins_text().text);
    say!("settings: bluetooth {}", if settings.bluetooth { "on" } else { "off" });
    say!("settings: {}", settings.sound_text().text);
    say!("settings: sleep after {} min, off {} min later (0 is never)", settings.sleep_minutes, settings.off_minutes);
    say!("settings: local time is the clock {:+} s", settings.utc_offset());
    settings
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stock_xml::{FILE, TIME_FILE};

    #[test]
    fn each_item_reads_its_own_field() {
        let setting = |name, text| (format!("<Setting name=\"{name}\">{text}</Setting>"), String::new());
        let element = |name, text| (String::new(), format!("<{name}>{text}</{name}>"));
        let default = Settings::default();
        let expected = [
            (SOUND, setting("Beep", "0"), Settings { sound: false, ..default }),
            (DISABLE_PERKINS, setting("DisablePerkinsInTerminal", "1"), Settings { disable_perkins: true, ..default }),
            (BLUETOOTH, setting("BluetoothEnabled", "1"), Settings { bluetooth: true, ..default }),
            (SLEEP, setting("SleepTimeout", "10"), Settings { sleep_minutes: 10, ..default }),
            (POWER_OFF, setting("AutoPowerOffTimeout", "7"), Settings { off_minutes: 7, ..default }),
            (CLOCK_OFFSET, element("Offset", "3574"), Settings { clock_offset: 3574, ..default }),
            (DST, element("DST", "on"), Settings { dst: true, ..default }),
        ];
        assert_eq!(ITEMS.map(|i| i.name), expected.each_ref().map(|e| e.0.name));
        for (item, (config, user_time), settings) in expected {
            assert_eq!(Settings::from_xml(&config, &user_time), settings, "{}", item.name);
        }
    }

    #[test]
    fn the_sleep_time_is_the_nearest_choice() {
        for (stock, nearest) in [(4, 5), (7, 5), (8, 10), (20, 15), (25, 30), (37, 30), (38, 45), (u32::MAX, 60)] {
            let config = format!("<Setting name=\"SleepTimeout\">{stock}</Setting>");
            assert_eq!(Settings::from_xml(&config, "").sleep_minutes, nearest, "{stock}");
        }
    }

    #[test]
    fn anything_unusable_is_the_default() {
        for text in ["", "x", "1x"] {
            let config = ITEMS.map(|i| format!("<Setting name=\"{}\">{text}</Setting>", i.name)).concat();
            let user_time = ITEMS.map(|i| format!("<{0}>{text}</{0}>", i.name)).concat();
            assert_eq!(Settings::from_xml(&config, &user_time), Settings::default());
        }
    }

    #[test]
    fn saves_only_on_a_reader() {
        for item in ITEMS {
            assert_eq!(write(item, || unreachable!()).unwrap_err(), "not on a reader");
        }
    }

    #[test]
    fn every_item_can_be_written_and_read_back() {
        let one = Settings { disable_perkins: true, bluetooth: true, sound: false, clock_offset: -18000, dst: false, sleep_minutes: 0, off_minutes: 30 };
        let other = Settings { disable_perkins: false, bluetooth: false, sound: true, clock_offset: 7, dst: true, sleep_minutes: 1, off_minutes: 0 };
        let bare = ("<BrailleReaderProfile version=\"0.4\">\n</BrailleReaderProfile>", "<UserTime>\n</UserTime>");
        for (config, time) in [(FILE, TIME_FILE), ("", ""), bare] {
            let (mut config, mut time) = (config.to_string(), time.to_string());
            for mut settings in [one, other] {
                for item in ITEMS {
                    let xml = if item.field.file() == CONFIG { &mut config } else { &mut time };
                    let text = item.field.text(&mut settings);
                    if let Some(new) = changed(xml, item, &text).unwrap() {
                        *xml = new;
                    }
                    assert_eq!(changed(xml, item, &text), Ok(None), "{}", item.name);
                }
                assert_eq!(Settings::from_xml(&config, &time), settings);
            }
        }
    }

    #[test]
    fn makes_a_file_only_where_there_is_none() {
        for nothing in ["", "\n"] {
            assert_eq!(changed(nothing, CLOCK_OFFSET, "0"), Ok(Some(NEW_USER_TIME.into())));
            assert_eq!(changed(nothing, DST, "on"), Ok(Some(NEW_USER_TIME.replace("off", "on"))));
        }
        assert!(changed("<Bra", SOUND, "true").is_err());
        assert!(changed("<Use", DST, "on").is_err());
    }

    #[test]
    fn bluetooth() {
        let on = |bluetooth: &str, airplane: &str| {
            let xml = format!("<Setting name=\"AirplaneMode\">{airplane}</Setting>
<Setting name=\"BluetoothEnabled\">{bluetooth}</Setting>");
            Settings::from_xml(&xml, "").bluetooth
        };
        assert_eq!([on("true", "false"), on("1", "0"), on("true", "")], [true; 3]);
        assert_eq!([on("false", "false"), on("true", "true"), on("1", "1"), on("", "")], [false; 4]);
    }

    #[test]
    fn bluetooth_on_ends_airplane_mode() {
        let airplane = FILE.replace("AirplaneMode\">false", "AirplaneMode\">true");
        let on = FILE.replace("BluetoothEnabled\"/>", "BluetoothEnabled\">true</Setting>");
        assert_eq!(changed(&airplane, BLUETOOTH, "true"), Ok(Some(on.clone())));
        // Also when Bluetooth itself was on already.
        let both = on.replace("AirplaneMode\">false", "AirplaneMode\">true");
        assert_eq!(changed(&both, BLUETOOTH, "true"), Ok(Some(on.clone())));
        assert_eq!(changed(&on, BLUETOOTH, "true"), Ok(None));
        assert!(changed(&airplane, BLUETOOTH, "false").unwrap().unwrap().contains("AirplaneMode\">true"));
        assert!(changed(&airplane, DISABLE_PERKINS, "true").unwrap().unwrap().contains("AirplaneMode\">true"));
    }

    #[test]
    fn time_offset() {
        let offset = |o: &str, dst: &str| {
            Settings::from_xml("", &format!("<UserTime>\n    <Offset>{o}</Offset>\n    <DST>{dst}</DST>\n</UserTime>")).utc_offset()
        };
        assert_eq!([offset("3574", "on"), offset("3574", "off"), offset("-18000", "Off")], [7174, 3574, -18000]);
        assert_eq!(offset("9223372036854775807", "on"), i64::MAX);
    }

    #[test]
    fn blocks_only_dots_and_space() {
        let off = Settings { disable_perkins: true, ..Settings::default() };
        let blocked: Vec<u8> = (0..=255).filter(|&c| off.blocks(c)).collect();
        assert_eq!(blocked, [2, 3, 4, 5, 6, 7, 8, 9, 10]);
        assert!((0..=255).all(|c| !Settings::default().blocks(c)));
    }
}
