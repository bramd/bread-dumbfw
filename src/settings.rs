// SPDX-License-Identifier: MIT
//! Stock's user settings that we respect, from globalConfig.xml on its profile partition.
//! Only ever read: stock formats that partition when it fails to mount, so damaging it
//! would cost the user every setting. Anything missing or unreadable means stock's default.

use crate::{say, sys};
use std::fs::File;
use std::io::{self, Read};

const PART: &str = "/dev/mmcblk0p6";
const MNT: &str = "/run/profile";
const CONFIG: &str = "userprofile/globalConfig.xml";
/// The real file is about 4 kB.
const CONFIG_MAX: u64 = 256 * 1024;

const DISABLE_PERKINS: &str = "DisablePerkinsInTerminal";

/// The settings in use. The defaults are those of stock's DefaultSettingsValues.xml.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Settings {
    /// Keep the braille keyboard from the host, as stock's terminal does.
    pub disable_perkins: bool,
}

impl Settings {
    pub fn from_xml(xml: &str) -> Settings {
        let default = Settings::default();
        Settings { disable_perkins: bool_value(xml, DISABLE_PERKINS).unwrap_or(default.disable_perkins) }
    }

    /// Whether a key with this HumanWare code stays on the reader. Stock's terminal
    /// drops dots 1-8 (codes 2-9) and both space bars (10), and nothing else.
    pub fn blocks(&self, code: u8) -> bool {
        self.disable_perkins && (2..=10).contains(&code)
    }

    /// For the cells and the log.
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

/// Reads the file without a single write to the partition. A read-only mount is not
/// enough: ext4 still replays the journal and cleans up orphans. So the kernel is told to
/// refuse writes to the partition first, and without that we don't mount.
fn read_config() -> Result<String, String> {
    let err = |what: &'static str| move |e: io::Error| format!("{what}: {e}");
    sys::set_block_read_only(PART).map_err(err("write protect"))?;
    std::fs::create_dir_all(MNT).map_err(err("mount point"))?;
    let flags = libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
    // errors=continue: the partition's own setting could be to panic.
    sys::mount(PART, MNT, "ext4", flags, "noload,errors=continue").map_err(err("mount"))?;
    let mut bytes = Vec::new();
    let read = File::open(format!("{MNT}/{CONFIG}")).and_then(|f| f.take(CONFIG_MAX).read_to_end(&mut bytes));
    sys::umount(MNT);
    read.map_err(err(CONFIG))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Never fails: the defaults stand in for whatever can't be read.
pub fn load() -> Settings {
    let settings = match read_config() {
        Ok(xml) => {
            if bool_value(&xml, DISABLE_PERKINS).is_none() {
                say!("settings: no usable {DISABLE_PERKINS}, using the default");
            }
            Settings::from_xml(&xml)
        }
        Err(e) => {
            say!("settings: {e}; using the defaults");
            Settings::default()
        }
    };
    say!("settings: {}", settings.perkins_text());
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
        Settings::from_xml(&xml).disable_perkins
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
            assert_eq!(Settings::from_xml(broken), Settings::default());
        }
    }

    #[test]
    fn blocks_only_dots_and_space() {
        let off = Settings { disable_perkins: true };
        let blocked: Vec<u8> = (0..=255).filter(|&c| off.blocks(c)).collect();
        assert_eq!(blocked, [2, 3, 4, 5, 6, 7, 8, 9, 10]);
        assert!((0..=255).all(|c| !Settings::default().blocks(c)));
    }
}
