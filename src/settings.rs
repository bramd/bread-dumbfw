// SPDX-License-Identifier: MIT
//! Stock's user settings that we respect, from the XML files on its profile partition.
//! Only ever read: stock formats that partition when it fails to mount, so damaging it
//! would cost the user every setting. Anything missing or unreadable means stock's default.

use crate::{say, sys};
use std::fs::File;
use std::io::{self, Read};

const PART: &str = "/dev/mmcblk0p6";
const MNT: &str = "/run/profile";
const CONFIG: &str = "userprofile/globalConfig.xml";
const USER_TIME: &str = "userprofile/userTime.xml";
/// The larger one, globalConfig.xml, is about 4 kB.
const CONFIG_MAX: u64 = 256 * 1024;

const DISABLE_PERKINS: &str = "DisablePerkinsInTerminal";

/// The settings in use. The defaults are those of stock's DefaultSettingsValues.xml.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    /// Keep the braille keyboard from the host, as stock's terminal does.
    pub disable_perkins: bool,
    /// Bluetooth switched on, and not overruled by airplane mode.
    pub bluetooth: bool,
    /// Seconds from the hardware clock to local time, summer time included.
    pub utc_offset: Option<i64>,
    /// Minutes without activity until the cells go off; 0 is never.
    pub sleep_minutes: u32,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings { disable_perkins: false, bluetooth: false, utc_offset: None, sleep_minutes: 5 }
    }
}

impl Settings {
    pub fn from_xml(config: &str, user_time: &str) -> Settings {
        let default = Settings::default();
        Settings {
            disable_perkins: bool_value(config, DISABLE_PERKINS).unwrap_or(default.disable_perkins),
            bluetooth: bool_value(config, "BluetoothEnabled").unwrap_or(default.bluetooth)
                && !bool_value(config, "AirplaneMode").unwrap_or(false),
            utc_offset: utc_offset(user_time),
            sleep_minutes: value(config, "SleepTimeout").and_then(|v| v.parse().ok()).unwrap_or(default.sleep_minutes),
        }
    }

    /// Whether a key with this HumanWare code stays on the reader. Stock's terminal
    /// drops dots 1-8 (codes 2-9) and both space bars (10), and nothing else.
    pub fn blocks(&self, code: u8) -> bool {
        self.disable_perkins && (2..=10).contains(&code)
    }

    /// For the log.
    pub fn perkins_text(&self) -> &'static str {
        if self.disable_perkins { "perkins off" } else { "perkins on" }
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

/// Stock adds an hour when the user has switched summer time on; it has no date rules.
/// The offset is the time the user chose minus the clock's. Stock takes the seconds as 00,
/// so it is usually up to a minute below the time zone's: 3574 for UTC+1, say.
fn utc_offset(xml: &str) -> Option<i64> {
    let text = |tag: &str| Some(xml.split_once(&format!("<{tag}>"))?.1.split_once(&format!("</{tag}>"))?.0.trim());
    let offset: i64 = text("Offset")?.parse().ok()?;
    match text("DST")?.to_ascii_lowercase().as_str() {
        "on" => offset.checked_add(3600),
        "off" => Some(offset),
        _ => None,
    }
}

/// Reads the files without a single write to the partition. A read-only mount is not
/// enough: ext4 still replays the journal and cleans up orphans. So the kernel is told to
/// refuse writes to the partition first, and without that we don't mount.
fn read_files() -> Result<[String; 2], String> {
    let err = |what: &'static str| move |e: io::Error| format!("{what}: {e}");
    sys::set_block_read_only(PART).map_err(err("write protect"))?;
    std::fs::create_dir_all(MNT).map_err(err("mount point"))?;
    let flags = libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
    // errors=continue: the partition's own setting could be to panic.
    sys::mount(PART, MNT, "ext4", flags, "noload,errors=continue").map_err(err("mount"))?;
    let files = [CONFIG, USER_TIME].map(|name| {
        let mut bytes = Vec::new();
        if let Err(e) = File::open(format!("{MNT}/{name}")).and_then(|f| f.take(CONFIG_MAX).read_to_end(&mut bytes)) {
            say!("settings: {name}: {e}");
            bytes.clear();
        }
        String::from_utf8_lossy(&bytes).into_owned()
    });
    sys::umount(MNT);
    Ok(files)
}

/// Never fails: the defaults stand in for whatever can't be read.
pub fn load() -> Settings {
    let settings = match read_files() {
        Ok([config, user_time]) => {
            if bool_value(&config, DISABLE_PERKINS).is_none() {
                say!("settings: no usable {DISABLE_PERKINS}, using the default");
            }
            Settings::from_xml(&config, &user_time)
        }
        Err(e) => {
            say!("settings: {e}; using the defaults");
            Settings::default()
        }
    };
    say!("settings: {}", settings.perkins_text());
    say!("settings: bluetooth {}", if settings.bluetooth { "on" } else { "off" });
    say!("settings: sleep after {} min (0 is never)", settings.sleep_minutes);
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
        Settings::from_xml(&xml, "").disable_perkins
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
            assert_eq!(Settings::from_xml(broken, broken), Settings::default());
        }
    }

    #[test]
    fn bluetooth() {
        let on = |bluetooth: &str, airplane: &str| {
            let xml = format!("<Setting name=\"AirplaneMode\">{airplane}</Setting>
<Setting name=\"BluetoothEnabled\">{bluetooth}</Setting>");
            Settings::from_xml(&xml, "").bluetooth
        };
        assert!(on("true", "false") && on("1", "0") && on("true", ""));
        assert!(!on("false", "false") && !on("", "false") && !on("true", "true"));
    }

    #[test]
    fn sleep_minutes() {
        let minutes = |v: &str| Settings::from_xml(&format!("<Setting name=\"SleepTimeout\">{v}</Setting>"), "").sleep_minutes;
        assert_eq!((minutes("30"), minutes("0")), (30, 0));
        assert_eq!((minutes(""), minutes("-1"), minutes("x")), (5, 5, 5));
        assert_eq!(Settings::from_xml("", "").sleep_minutes, 5);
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
    }

    #[test]
    fn blocks_only_dots_and_space() {
        let off = Settings { disable_perkins: true, ..Settings::default() };
        let blocked: Vec<u8> = (0..=255).filter(|&c| off.blocks(c)).collect();
        assert_eq!(blocked, [2, 3, 4, 5, 6, 7, 8, 9, 10]);
        assert!((0..=255).all(|c| !Settings::default().blocks(c)));
    }
}
