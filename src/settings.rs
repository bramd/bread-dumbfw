// SPDX-License-Identifier: MIT
//! Stock's user settings that we respect, from the XML files on its profile partition.
//! Anything missing or unreadable means stock's default.

use crate::keys::{DOTS, SPACE_CODE};
use crate::messages::Text;
use crate::{messages, now, partition, say};

pub const PART: &str = "/dev/mmcblk0p6";
const CONFIG: &str = "userprofile/globalConfig.xml";
const USER_TIME: &str = "userprofile/userTime.xml";
/// The larger one, globalConfig.xml, is about 4 kB.
const CONFIG_MAX: u64 = 256 * 1024;

pub const DISABLE_PERKINS: &str = "DisablePerkinsInTerminal";
pub const BLUETOOTH: &str = "BluetoothEnabled";
pub const SOUND: &str = "Beep";
const AIRPLANE: &str = "AirplaneMode";

/// The settings in use. The defaults are those of stock's DefaultSettingsValues.xml.
#[derive(Debug, PartialEq)]
pub struct Settings {
    /// Keep the braille keyboard from the host, as stock's terminal does.
    pub disable_perkins: bool,
    /// Bluetooth switched on, and stock's airplane mode off.
    pub bluetooth: bool,
    /// Off, the reader makes no sound at all.
    pub sound: bool,
    /// Seconds from the hardware clock to local time, summer time included; None is
    /// unknown, so no clock.
    pub utc_offset: Option<i64>,
    /// Minutes without activity until the cells go off; 0 is never.
    pub sleep_minutes: u32,
    /// Minutes asleep until the reader switches off; 0 is never.
    pub off_minutes: u32,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings { disable_perkins: false, bluetooth: false, sound: true, utc_offset: None, sleep_minutes: 5, off_minutes: 180 }
    }
}

impl Settings {
    /// `user_time` is None when stock has no such file: the user never set the time, and
    /// stock shows the clock's time as it is.
    fn from_xml(config: &str, user_time: Option<&str>) -> Settings {
        let default = Settings::default();
        Settings {
            disable_perkins: bool_value(config, DISABLE_PERKINS).unwrap_or(default.disable_perkins),
            bluetooth: bool_value(config, BLUETOOTH).unwrap_or(default.bluetooth) && bool_value(config, AIRPLANE) != Some(true),
            sound: bool_value(config, SOUND).unwrap_or(default.sound),
            utc_offset: user_time.map_or(Some(0), utc_offset),
            sleep_minutes: value(config, "SleepTimeout").and_then(|v| v.parse().ok()).unwrap_or(default.sleep_minutes),
            off_minutes: value(config, "AutoPowerOffTimeout").and_then(|v| v.parse().ok()).unwrap_or(default.off_minutes),
        }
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
}

/// The text of `<Setting name="NAME">text</Setting>`.
fn value<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let attr = format!("name=\"{name}\"");
    xml.split("<Setting ").skip(1).find_map(|s| {
        let (tag, rest) = s.split_once('>')?;
        if tag.trim() != attr {
            return None; // also an empty <Setting name="NAME"/>
        }
        Some(rest.split_once("</Setting>")?.0.trim())
    })
}

/// Stock writes booleans both as true/false and as 1/0.
fn bool_value(xml: &str, name: &str) -> Option<bool> {
    match value(xml, name)? {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}

/// The time the user chose minus the clock's, plus an hour if they switched summer time on.
/// Stock takes the seconds as 00, so it is usually up to a minute below the time zone's: 3574
/// for UTC+1, say.
fn utc_offset(xml: &str) -> Option<i64> {
    let text = |tag: &str| Some(xml.split_once(&format!("<{tag}>"))?.1.split_once(&format!("</{tag}>"))?.0.trim());
    let offset: i64 = text("Offset")?.parse().ok()?;
    match text("DST")?.to_ascii_lowercase().as_str() {
        "on" => offset.checked_add(3600),
        "off" => Some(offset),
        _ => None,
    }
}

/// The file with one setting changed and everything else as it was. Refuses a file that
/// isn't what we expect: stock writes it in place, so a power cut can leave half of one.
fn with_bool(xml: &str, name: &str, on: bool) -> Result<String, String> {
    const END: &str = "</Setting>";
    let root = xml.rfind("</").ok_or("no closing tag")?;
    let root_name = xml[root + 2..].trim_end().strip_suffix('>').unwrap_or("");
    let is_name = !root_name.is_empty() && root_name.chars().all(|c| c.is_ascii_alphanumeric());
    if !is_name || root_name == "Setting" || !xml.contains(&format!("<{root_name}")) {
        return Err("the file is cut off".into());
    }
    let attr = format!("name=\"{name}\"");
    let changed = match xml.split_once(&attr) {
        None => format!("{}\t<Setting {attr}>{on}{END}\n{}", &xml[..root], &xml[root..]),
        Some((_, rest)) if rest.contains(&attr) => return Err("more than one".into()),
        Some((before, rest)) => {
            let (tag, text) = rest.split_once('>').ok_or("an unknown form")?;
            match tag.trim() {
                _ if !before.ends_with("<Setting ") => return Err("an unknown form".into()),
                "/" => format!("{before}{attr}>{on}{END}{text}"),
                "" => {
                    let old = text.split_once(END).ok_or("an unknown form")?.0;
                    if old.contains('<') {
                        return Err("an unknown form".into());
                    }
                    // In the spelling that is there.
                    let new = if matches!(old.trim(), "0" | "1") { (on as u8).to_string() } else { on.to_string() };
                    format!("{before}{attr}{tag}>{new}{}", &text[old.len()..])
                }
                _ => return Err("an unknown form".into()),
            }
        }
    };
    if bool_value(&changed, name) == Some(on) { Ok(changed) } else { Err("the change did not work".into()) }
}

/// As `with_bool`, or None if nothing changes. Bluetooth on also ends stock's airplane mode,
/// which would keep it off at the next start.
fn changed(xml: &str, name: &str, on: bool) -> Result<Option<String>, String> {
    let set = |xml: &str, name, on| with_bool(xml, name, on).map_err(|e| format!("{name}: {e}"));
    let mut new = xml.to_string();
    if bool_value(xml, name) != Some(on) {
        new = set(&new, name, on)?;
    }
    if name == BLUETOOTH && on && bool_value(xml, AIRPLANE) == Some(true) {
        new = set(&new, AIRPLANE, false)?;
    }
    Ok((new != xml).then_some(new))
}

/// Saves one setting in stock's file. `on` is asked for when it is our turn, so with two
/// saves at once the last one writes the newest value. Only on the reader.
pub fn save(name: &str, on: impl FnOnce() -> bool) -> Result<(), String> {
    if std::process::id() != 1 {
        return Err("not on a reader".into());
    }
    let begin = now();
    let mut value = false;
    partition::replace_file(PART, CONFIG, CONFIG_MAX, |xml| {
        value = on();
        changed(xml, name, value)
    })?;
    say!("settings: saved {name} {value} in {:.0} ms", (now() - begin) * 1000.0);
    Ok(())
}

/// Never fails: the defaults stand in for whatever can't be read.
pub fn load() -> Settings {
    let files = partition::read(PART, |dir| {
        [CONFIG, USER_TIME].map(|name| {
            partition::read_text_if_there(&format!("{dir}/{name}"), CONFIG_MAX).unwrap_or_else(|e| {
                say!("settings: {name}: {e}");
                Some(String::new())
            })
        })
    });
    let settings = match files {
        Ok([config, user_time]) => {
            let config = config.unwrap_or_else(|| {
                say!("settings: no {CONFIG}");
                String::new()
            });
            if bool_value(&config, DISABLE_PERKINS).is_none() {
                say!("settings: no usable {DISABLE_PERKINS}, using the default");
            }
            if user_time.is_none() {
                say("settings: the time was never set in stock, so the clock's time is shown");
            }
            Settings::from_xml(&config, user_time.as_deref())
        }
        Err(e) => {
            say!("settings: {e}; using the defaults");
            Settings::default()
        }
    };
    say!("settings: {}", settings.perkins_text().text);
    say!("settings: bluetooth {}", if settings.bluetooth { "on" } else { "off" });
    say!("settings: {}", settings.sound_text().text);
    say!("settings: sleep after {} min, off {} min later (0 is never)", settings.sleep_minutes, settings.off_minutes);
    match settings.utc_offset {
        Some(s) => say!("settings: local time is the clock {s:+} s"),
        None => say("settings: no usable time offset, so no clock"),
    }
    settings
}

#[cfg(test)]
mod tests {
    use super::*;

    fn perkins_off(setting: &str) -> bool {
        let xml = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<BrailleReaderProfile version=\"0.4\">\n\
             \t<Setting name=\"Beep\">1</Setting>\n\t{setting}\n\t<Setting name=\"WordWrap\">true</Setting>\n</BrailleReaderProfile>\n"
        );
        Settings::from_xml(&xml, Some("")).disable_perkins
    }

    #[test]
    fn reads_both_boolean_spellings() {
        assert!(perkins_off("<Setting name=\"DisablePerkinsInTerminal\">1</Setting>"));
        assert!(perkins_off("<Setting name=\"DisablePerkinsInTerminal\">true</Setting>"));
        assert!(!perkins_off("<Setting name=\"DisablePerkinsInTerminal\">0</Setting>"));
        assert!(!perkins_off("<Setting name=\"DisablePerkinsInTerminal\">false</Setting>"));
    }

    #[test]
    fn anything_else_is_the_default() {
        assert!(!perkins_off(""));
        assert!(!perkins_off("<Setting name=\"DisablePerkinsInTerminal\"/>"));
        assert!(!perkins_off("<Setting name=\"DisablePerkinsInTerminal\"></Setting>"));
        assert!(!perkins_off("<Setting name=\"DisablePerkinsInTerminal\">yes</Setting>"));
        assert!(!perkins_off("<Setting name=\"DisablePerkinsInTerminalX\">1</Setting>"));
        for broken in ["", "<Setting ", "<Setting name=\"DisablePerkinsInTerminal\">", "<Setting name=\"DisablePerkinsInTerminal\">1", "\u{fffd}>"] {
            assert_eq!(Settings::from_xml(broken, Some(broken)), Settings::default());
        }
    }

    #[test]
    fn bluetooth() {
        let on = |bluetooth: &str, airplane: &str| {
            let xml = format!("<Setting name=\"AirplaneMode\">{airplane}</Setting>
<Setting name=\"BluetoothEnabled\">{bluetooth}</Setting>");
            Settings::from_xml(&xml, Some("")).bluetooth
        };
        assert_eq!([on("true", "false"), on("1", "0"), on("true", "")], [true; 3]);
        assert_eq!([on("false", "false"), on("true", "true"), on("1", "1"), on("", "")], [false; 4]);
    }

    #[test]
    fn sound() {
        let on = |v: &str| Settings::from_xml(&format!("<Setting name=\"Beep\">{v}</Setting>"), Some("")).sound;
        assert_eq!([on("1"), on("0"), on("false"), on("")], [true, false, false, true]);
    }

    #[test]
    fn bluetooth_on_ends_airplane_mode() {
        let airplane = FILE.replace("AirplaneMode\">false", "AirplaneMode\">true");
        let on = FILE.replace("BluetoothEnabled\"/>", "BluetoothEnabled\">true</Setting>");
        assert_eq!(changed(&airplane, BLUETOOTH, true), Ok(Some(on.clone())));
        // Also when Bluetooth itself was on already.
        let both = on.replace("AirplaneMode\">false", "AirplaneMode\">true");
        assert_eq!(changed(&both, BLUETOOTH, true), Ok(Some(on.clone())));
        assert_eq!(changed(&on, BLUETOOTH, true), Ok(None));
        assert!(changed(&airplane, BLUETOOTH, false).unwrap().unwrap().contains("AirplaneMode\">true"));
        assert!(changed(&airplane, DISABLE_PERKINS, true).unwrap().unwrap().contains("AirplaneMode\">true"));
    }

    const FILE: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<BrailleReaderProfile version=\"0.4\">\n\
        \t<Setting name=\"AirplaneMode\">false</Setting>\n\t<Setting name=\"BluetoothEnabled\"/>\n\
        \t<Setting name=\"DisablePerkinsInTerminal\">0</Setting>\n\t<Setting name=\"Nickname\">é &amp; 0</Setting>\n</BrailleReaderProfile>\n";

    #[test]
    fn changes_one_setting_and_nothing_else() {
        let changed = |name, old: &str, new: &str| {
            assert_eq!(with_bool(FILE, name, true).unwrap(), FILE.replace(old, new));
            let off = with_bool(&with_bool(FILE, name, true).unwrap(), name, false).unwrap();
            assert_eq!(bool_value(&off, name), Some(false));
        };
        changed(AIRPLANE, "AirplaneMode\">false", "AirplaneMode\">true");
        changed(DISABLE_PERKINS, "Terminal\">0", "Terminal\">1");
        changed(BLUETOOTH, "BluetoothEnabled\"/>", "BluetoothEnabled\">true</Setting>");
        changed("New", "</BrailleReaderProfile>", "\t<Setting name=\"New\">true</Setting>\n</BrailleReaderProfile>");
        // On and off again gives the same file, in the spelling it had.
        for name in [AIRPLANE, DISABLE_PERKINS] {
            assert_eq!(with_bool(&with_bool(FILE, name, true).unwrap(), name, false).unwrap(), FILE);
        }
    }

    #[test]
    fn refuses_files_it_does_not_know() {
        // However much of the file a power cut left.
        let whole = FILE.trim_end().len();
        for end in (0..whole).filter(|&e| FILE.is_char_boundary(e)) {
            assert!(with_bool(&FILE[..end], AIRPLANE, true).is_err(), "cut off at {end}");
        }
        assert!(with_bool(&FILE[..whole], AIRPLANE, true).is_ok());
        for (old, new) in [
            ("<Setting name=\"AirplaneMode\">", "<Setting name=\"AirplaneMode\" type=\"x\">"),
            ("<Setting name=\"AirplaneMode\">", "<Other name=\"AirplaneMode\">"),
            ("BluetoothEnabled", "AirplaneMode"),
            ("AirplaneMode\">false</Setting>", "AirplaneMode\">false"),
        ] {
            assert!(FILE.contains(old));
            assert!(with_bool(&FILE.replace(old, new), AIRPLANE, true).is_err(), "{new}");
        }
    }

    #[test]
    fn sleep_and_off_minutes() {
        let minutes = |v: &str| Settings::from_xml(&format!("<Setting name=\"SleepTimeout\">{v}</Setting>"), Some("")).sleep_minutes;
        assert_eq!((minutes("30"), minutes("0")), (30, 0));
        assert_eq!((minutes(""), minutes("-1"), minutes("x")), (5, 5, 5));
        let off = |v: &str| Settings::from_xml(&format!("<Setting name=\"AutoPowerOffTimeout\">{v}</Setting>"), Some("")).off_minutes;
        assert_eq!((off("30"), off("0"), off("x")), (30, 0, 180));
    }

    #[test]
    fn time_offset() {
        let offset = |o: &str, dst: &str| utc_offset(&format!("<UserTime>\n    <Offset>{o}</Offset>\n    <DST>{dst}</DST>\n</UserTime>"));
        assert_eq!(offset("3574", "on"), Some(7174));
        assert_eq!(offset("3574", "off"), Some(3574));
        assert_eq!(offset("-18000", "Off"), Some(-18000));
        assert_eq!(offset("", "on"), None);
        assert_eq!(offset("3574", ""), None);
        assert_eq!(offset("9223372036854775807", "on"), None);
        assert_eq!(utc_offset("<Offset>3574</Offset>"), None);
        // Stock has no file until the user sets the time: the clock as it is.
        assert_eq!(Settings::from_xml("", None).utc_offset, Some(0));
        assert_eq!(Settings::from_xml("", Some("")).utc_offset, None);
    }

    #[test]
    fn blocks_only_dots_and_space() {
        let off = Settings { disable_perkins: true, ..Settings::default() };
        let blocked: Vec<u8> = (0..=255).filter(|&c| off.blocks(c)).collect();
        assert_eq!(blocked, [2, 3, 4, 5, 6, 7, 8, 9, 10]);
        assert!((0..=255).all(|c| !Settings::default().blocks(c)));
    }
}
