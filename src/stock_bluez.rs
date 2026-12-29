// SPDX-License-Identifier: MIT
//! The Bluetooth pairings of stock's own firmware, as BlueZ keeps them.

use crate::bluez::{is_address, LinkKey};
use crate::{partition, say};
use std::cmp::Reverse;
use std::collections::HashMap;
use std::fs::{self, DirBuilder, File};
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;

/// One folder per adapter, in it one per device with an `info` file.
const BLUEZ: &str = "wirelessprofile/lib/bluetooth";
/// Stock's list of hosts, with when each last connected.
const LIST: &str = "wirelessprofile/known_hid_devices.json";
const MAX: u64 = 64 * 1024;

#[derive(Clone, PartialEq)]
pub struct Pairing {
    pub address: String,
    pub name: String,
    /// Class of device: what kind it is. 0 if it doesn't tell.
    pub class: u32,
    pub key: LinkKey,
}

impl Pairing {
    pub fn new(address: &str, name: &str, class: u32, key: LinkKey) -> Pairing {
        Pairing { address: address.into(), name: shown_name(name), class, key }
    }

    /// From a device's `info` file. None if there is no key in it.
    fn from_info(address: &str, info: &str) -> Option<Pairing> {
        let value = |section, name| ini_value(info, section, name);
        // The key's bytes are in the order the kernel gives them, as `LinkKey` has them.
        let key = LinkKey::from_text(&format!("{} {}", value("LinkKey", "Key")?, value("LinkKey", "Type")?))?;
        // BlueZ leaves out a class of 0.
        let class = value("General", "Class").and_then(|c| u32::from_str_radix(c.strip_prefix("0x")?, 16).ok()).unwrap_or(0);
        let name = value("General", "Name").unwrap_or("").replace("\\\\", "\\");
        Some(Pairing::new(&address.to_ascii_uppercase(), &name, class, key))
    }

    /// The `info` file with this in it. The rest stays; from an empty one it makes the least that
    /// BlueZ needs.
    fn put_in(&self, info: &str) -> String {
        let key = self.key.to_text();
        let (key, kind) = key.split_once(' ').unwrap();
        let name = self.name.replace('\\', "\\\\");
        let class = format!("{:#08x}", self.class);
        // Without BR/EDR in it BlueZ takes the device for one it can't reach.
        let mut technologies = ini_value(info, "General", "SupportedTechnologies").unwrap_or("").to_string();
        if !technologies.contains("BR/EDR") {
            technologies.insert_str(0, "BR/EDR;");
        }
        [
            ("General", "Name", &*name, !name.is_empty()),
            ("General", "Class", &class, self.class != 0),
            ("General", "SupportedTechnologies", &technologies, true),
            ("LinkKey", "Key", key, true),
            ("LinkKey", "Type", kind, true),
            ("LinkKey", "PINLength", "0", true),
        ]
        .into_iter()
        .filter(|&(_, _, _, known)| known)
        .fold(info.into(), |info: String, (section, name, value, _)| ini_with(&info, section, name, value))
    }

    /// Whether it may send braille: a computer, phone, tablet or watch, or one without a
    /// class.
    pub fn is_host(&self) -> bool {
        const MISCELLANEOUS: u32 = 0;
        const COMPUTER: u32 = 1;
        const PHONE: u32 = 2;
        const WEARABLE: u32 = 7;
        let major = (self.class >> 8) & 0x1f;
        matches!(major, MISCELLANEOUS | COMPUTER | PHONE | WEARABLE)
    }
}

/// A name the device chose, made safe to show and to keep on one line of a file. After RFC
/// 8266 (PRECIS, nicknames): no control or format characters (direction changes, zero width),
/// line and paragraph separators, private use or noncharacters; any space is one plain space.
/// Not done, as it needs Unicode's tables: normalization, and refusing unassigned characters.
pub fn shown_name(name: &str) -> String {
    let hidden = |c: char| {
        c.is_control()
            || matches!(c,
                '\u{ad}' | '\u{600}'..='\u{605}' | '\u{61c}' | '\u{6dd}' | '\u{70f}' | '\u{8e2}' | '\u{180e}'
                | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
                | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}' // format and separators
                | '\u{e000}'..='\u{f8ff}' | '\u{f0000}'..='\u{10ffff}' // private use
                | '\u{fdd0}'..='\u{fdef}') // noncharacters, with those ending in fffe and ffff:
            || (c as u32) & 0xfffe == 0xfffe
    };
    let plain: String = name.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).filter(|&c| !hidden(c)).collect();
    let joined = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    joined.chars().take(80).collect::<String>().trim_end().into()
}

/// The folders in one that are named after an address.
fn addresses(folder: &str) -> Result<Vec<String>, String> {
    let entries = fs::read_dir(folder).map_err(|e| e.to_string())?;
    let mut names: Vec<_> = entries.filter_map(|e| e.ok()?.file_name().into_string().ok()).filter(|n| is_address(n)).collect();
    names.sort();
    Ok(names)
}

/// The folder of the chip, named after its address: the same in stock and here. None if Bluetooth
/// was never used in stock.
fn adapter(dir: &str) -> Result<Option<String>, String> {
    let bluez = format!("{dir}/{BLUEZ}");
    if !Path::new(&bluez).exists() {
        return Ok(None);
    }
    match &addresses(&bluez)?[..] {
        [] => Ok(None),
        [one] => Ok(Some(format!("{bluez}/{one}"))),
        more => Err(format!("{} adapters", more.len())),
    }
}

/// All that is paired in stock, most recently connected first. `dir`: where the partition is.
pub fn pairings(dir: &str) -> Result<Vec<Pairing>, String> {
    let Some(adapter) = adapter(dir)? else { return Ok(Vec::new()) };
    let mut found = Vec::new();
    for address in addresses(&adapter)? {
        let Ok(Some(info)) = partition::read_text_if_there(&format!("{adapter}/{address}/info"), MAX) else { continue };
        found.extend(Pairing::from_info(&address, &info));
    }
    let known = partition::read_text_if_there(&format!("{dir}/{LIST}"), MAX).ok().flatten().unwrap_or_default();
    let last = last_connections(&known);
    found.sort_by_key(|p| Reverse(last.get(&p.address))); // never connected: at the end
    Ok(found)
}

/// Pairs the device in stock, or updates it there. `chip`: our own address, for the first one ever.
/// Returns the path of the file and its new text, or None if nothing changed.
pub fn store(dir: &str, chip: &str, pairing: &Pairing) -> Result<Option<(String, String)>, String> {
    let adapter = adapter(dir)?.unwrap_or(format!("{dir}/{BLUEZ}/{chip}"));
    let folder = format!("{adapter}/{}", pairing.address);
    DirBuilder::new().recursive(true).mode(0o700).create(&folder).map_err(|e| format!("folder: {e}"))?;
    let path = format!("{folder}/info");
    let text = partition::replace(&path, MAX, |old| {
        let new = pairing.put_in(old);
        Ok((new != old).then_some(new))
    })?;
    Ok(text.map(|t| (path, t)))
}

/// Puts the devices in stock's list of hosts. Returns the same as `store`; the pairings are saved
/// without it too.
pub fn list(dir: &str, devices: &[&Pairing]) -> Option<(String, String)> {
    let path = format!("{dir}/{LIST}");
    let listed = partition::replace(&path, MAX, |old| {
        let new = devices.iter().fold(old.to_string(), |json, d| with_host(&json, &d.address).unwrap_or(json));
        Ok((new != old).then_some(new))
    });
    let text = listed.unwrap_or_else(|e| {
        say!("bluetooth: stock's list of hosts: {e}");
        None
    });
    Some((path, text?))
}

/// Unpairs the device in stock. Its own list of hosts follows by itself when it starts.
pub fn remove(dir: &str, address: &str) -> Result<(), String> {
    let Some(adapter) = adapter(dir)?.filter(|_| is_address(address)) else { return Ok(()) };
    match fs::remove_dir_all(format!("{adapter}/{address}")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => r.and_then(|_| File::open(&adapter)?.sync_all()).map_err(|e| format!("removing: {e}")),
    }
}

/// `name=value` in `[section]` of a BlueZ info file.
fn ini_value<'a>(ini: &'a str, section: &str, name: &str) -> Option<&'a str> {
    let mut inside = false;
    for line in ini.lines().map(str::trim) {
        if line.starts_with('[') {
            inside = line == format!("[{section}]");
        } else if inside {
            if let Some((n, v)) = line.split_once('=') {
                if n.trim() == name {
                    return Some(v.trim());
                }
            }
        }
    }
    None
}

/// `ini` with `name=value` in `[section]`, in place of what it was.
fn ini_with(ini: &str, section: &str, name: &str, value: &str) -> String {
    let (header, line) = (format!("[{section}]"), format!("{name}={value}"));
    let mut lines: Vec<&str> = ini.lines().collect();
    let Some(start) = lines.iter().position(|l| l.trim() == header).map(|i| i + 1) else {
        let gap = if ini.is_empty() { "" } else { "\n" };
        return format!("{ini}{gap}{header}\n{line}\n");
    };
    let end = (start..lines.len()).find(|&i| lines[i].trim_start().starts_with('[')).unwrap_or(lines.len());
    match (start..end).find(|&i| lines[i].split_once('=').is_some_and(|(n, _)| n.trim() == name)) {
        Some(i) => lines[i] = &line,
        None => lines.insert(start, &line),
    }
    lines.join("\n") + "\n"
}

/// Stock's list with this host in it; the address is all it needs. None if it is there already, or
/// without a sound list: stock makes that itself, from what is paired.
fn with_host(json: &str, address: &str) -> Option<String> {
    if json.to_ascii_uppercase().contains(address) || !json.trim_end().ends_with('}') {
        return None;
    }
    let (_, value) = json.split_once("\"devices\"")?;
    let entries = value.trim_start().strip_prefix(':')?.trim_start().strip_prefix('[')?;
    let before = &json[..json.len() - entries.len()];
    let comma = if entries.trim_start().starts_with(']') { "" } else { "," };
    Some(format!("{before}{{\"macAddress\":\"{address}\"}}{comma}{entries}"))
}

/// When each address in stock's list last connected, in seconds.
fn last_connections(json: &str) -> HashMap<String, u64> {
    let field = |entry: &str, name: &str| {
        let value = entry.split_once(&format!("\"{name}\""))?.1.split([',', '}']).next()?;
        Some(value.trim_matches(|c: char| !c.is_ascii_alphanumeric()).to_ascii_uppercase())
    };
    json.split('{').filter_map(|entry| Some((field(entry, "macAddress")?, field(entry, "lastConnection")?.parse().ok()?))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const LAPTOP: &str = "0x2e410c";

    fn address(i: u8) -> String {
        format!("00:00:5E:00:53:0{i}")
    }

    /// As stock writes it.
    fn info(name: &str, class: &str, key: u8) -> String {
        let other = |section: &str| format!("[{section}]\nKey={}\nType=9\n\n", "11".repeat(16));
        format!(
            "{}[LinkKey]\nKey={}\nType=4\nPINLength=0\n\n[General]\nName={name}\nClass={class}\nSupportedTechnologies=BR/EDR;\nTrusted=false\nBlocked=false\n\n[DeviceID]\nSource=1\n",
            other("IdentityResolvingKey") + &other("LongTermKey"),
            format!("{key:02X}").repeat(16)
        )
    }

    fn add(dir: &str, i: u8, info: &str) {
        let folder = format!("{dir}/{BLUEZ}/00:00:5E:00:53:FF/{}", address(i));
        fs::create_dir_all(&folder).unwrap();
        fs::write(format!("{folder}/info"), info).unwrap();
    }

    fn connected(dir: &str, last: &[(u8, u32)]) {
        let entries: Vec<_> = last.iter().map(|&(i, time)| format!("{{\"lastConnection\":{time},\"lastSelection\":1,\"macAddress\":\"{}\"}}", address(i).to_lowercase())).collect();
        fs::write(format!("{dir}/{LIST}"), format!("{{\"devices\":[{}]}}", entries.join(","))).unwrap();
    }

    /// Laptops 1 to `count`, the last one connected last.
    fn make(dir: &str, count: u8) {
        (1..=count).for_each(|i| add(dir, i, &info(&format!("Device {i}"), LAPTOP, i)));
        connected(dir, &(1..=count).map(|i| (i, i.into())).collect::<Vec<_>>());
    }

    fn temp(name: &str) -> String {
        std::env::temp_dir().join(format!("dumbfw-stock-{name}-{}", std::process::id())).to_str().unwrap().into()
    }

    #[test]
    fn by_last_connection() {
        let d = &temp("read");
        assert!(pairings(d).is_ok_and(|p| p.is_empty()), "Bluetooth never used");
        make(d, 4);
        add(d, 5, &"x".repeat(MAX as usize + 1));
        add(d, 6, "[General]\nName=No key\nClass=0x2e410c\n");
        fs::create_dir_all(format!("{d}/{BLUEZ}/00:00:5E:00:53:FF/cache")).unwrap(); // not a device
        let order = || pairings(d).unwrap().iter().map(|p| p.name.clone()).collect::<Vec<_>>();
        connected(d, &[(1, 1000), (2, 200), (4, 999), (6, 6000)]);
        assert_eq!(order(), ["Device 1", "Device 4", "Device 2", "Device 3"]);
        for list in ["{\"devices\" : []}\n", "damaged"] {
            fs::write(format!("{d}/{LIST}"), list).unwrap();
            assert_eq!(order(), ["Device 1", "Device 2", "Device 3", "Device 4"]);
        }
        fs::create_dir_all(format!("{d}/{BLUEZ}/00:00:5E:00:53:FE")).unwrap();
        assert!(pairings(d).is_err(), "two adapters");
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn stocks_list() {
        let spaced = "{\n\t\"devices\" : \n\t[\n\t\t{\n\t\t\t\"lastConnection\" : 1766999999,\n\t\t\t\"macAddress\" : \"00:00:5e:00:53:0a\"\n\t\t}\n\t]\n}\n";
        for json in [spaced, &spaced.replace(['\n', '\t', ' '], "")] {
            assert_eq!(last_connections(json), HashMap::from([("00:00:5E:00:53:0A".into(), 1766999999)]));
        }
        assert!(last_connections("{\"macAddress\":\"00:00:5e:00:53:0a\"},{\"lastConnection\":1}").is_empty());
    }

    #[test]
    fn into_stocks_list() {
        let one = with_host("{\n  \"devices\" : []\n}", &address(1)).unwrap();
        assert_eq!(one, "{\n  \"devices\" : [{\"macAddress\":\"00:00:5E:00:53:01\"}]\n}");
        let old = "{\"devices\" : \n[\n{\"lastConnection\":7,\"macAddress\":\"00:00:5E:00:53:01\"}]}";
        let two = with_host(old, &address(2)).unwrap();
        assert_eq!(two, old.replace("[\n", "[{\"macAddress\":\"00:00:5E:00:53:02\"},\n"));
        assert_eq!(last_connections(&two), last_connections(old));
        for (there, i) in [(old, 1), (&two, 2), (&old.to_lowercase(), 1), ("", 1), ("null", 1), ("{\"devices\":null,\"x\":[]}", 1), ("{\"devices\":[", 1)] {
            assert!(with_host(there, &address(i)).is_none(), "{there}");
        }
    }

    #[test]
    fn from_an_info_file() {
        let p = Pairing::from_info("00:00:5e:00:53:01", &info("A=B\\\\C", LAPTOP, 0xab)).unwrap();
        assert_eq!((&*p.address, &*p.name, p.class, p.key.kind, p.key.value), ("00:00:5E:00:53:01", "A=B\\C", 0x2e410c, 4, [0xab; 16]));
        let good = info("PC", LAPTOP, 1);
        let bare = Pairing::from_info("", &good.replace("Name=PC\n", "").replace("Class=0x2e410c\n", "")).unwrap();
        assert_eq!((&*bare.name, bare.class), ("", 0));
        for missing in ["[LinkKey]\n", "Type=4\n"] {
            assert!(Pairing::from_info("", &good.replace(missing, "")).is_none(), "{missing}");
        }
        assert!(Pairing::from_info("", "").is_none());
    }

    #[test]
    fn names_as_shown() {
        assert_eq!(shown_name("Davy\u{2019}s iPhone"), "Davy\u{2019}s iPhone");
        assert_eq!(shown_name(" a\u{3000}\tb\n\u{a0}c "), "a b c");
        assert_eq!(shown_name("pa\u{200b}ired:\u{202e} x\u{e000}\u{feff}\u{1b}"), "paired: x");
        assert_eq!(shown_name("\u{2801}\u{fffe}\u{10ffff}"), "\u{2801}");
        assert_eq!(shown_name(&"abc ".repeat(30)).len(), 80 - 1); // no space at the end
    }

    fn laptop(i: u8, name: &str, key: u8) -> Pairing {
        Pairing::new(&address(i), name, 0x2e410c, LinkKey { kind: 4, value: [key; 16] })
    }

    #[test]
    fn into_an_info_file() {
        let least = laptop(1, "PC\n", 0xab).put_in("");
        assert_eq!(least, format!("[General]\nSupportedTechnologies=BR/EDR;\nClass=0x2e410c\nName=PC\n\n[LinkKey]\nPINLength=0\nType=4\nKey={}\n", "AB".repeat(16)));
        // Only what is new changes: not the other keys, nor what stock added.
        let old = info("Old", "0x5a020c", 1);
        assert_eq!(laptop(1, "New", 2).put_in(&old), info("New", LAPTOP, 2));
        let same = laptop(1, "New", 2).put_in(&info("New", LAPTOP, 2));
        assert_eq!(same, info("New", LAPTOP, 2));
        // What isn't known stays as it was.
        assert_eq!(Pairing { class: 0, ..laptop(1, "", 1) }.put_in(&old), old);
        let le = laptop(1, "PC", 1).put_in("[General]\nSupportedTechnologies=LE;\n");
        assert_eq!(ini_value(&le, "General", "SupportedTechnologies"), Some("BR/EDR;LE;"));
        // There and back.
        let odd = laptop(1, "A=B [C] \\ Zo\u{eb}", 3);
        assert_eq!(Pairing::from_info(&odd.address, &odd.put_in(&old)).unwrap().name, odd.name);
    }

    #[test]
    fn stored_and_removed() {
        let d = &temp("write");
        let chip = "00:00:5E:00:53:FF";
        let names = || pairings(d).unwrap().iter().map(|p| p.name.clone()).collect::<Vec<_>>();
        let mode = |path: &str| fs::metadata(format!("{d}/{path}")).unwrap().permissions().mode() & 0o777;
        remove(d, &address(1)).unwrap(); // Bluetooth never used
        let (path, text) = store(d, chip, &laptop(1, "PC", 1)).unwrap().unwrap();
        assert_eq!((fs::read_to_string(&path).unwrap(), names()), (text, vec!["PC".to_string()]));
        let folder = format!("{BLUEZ}/{chip}/{}", address(1));
        assert_eq!((mode(BLUEZ), mode(&folder), mode(&format!("{folder}/info"))), (0o700, 0o700, 0o600));
        assert!(store(d, chip, &laptop(1, "PC", 1)).unwrap().is_none(), "nothing new");
        store(d, "00:00:5E:00:53:EE", &laptop(2, "Phone", 2)).unwrap(); // the folder that is there
        assert_eq!(names(), ["PC", "Phone"]);
        fs::write(format!("{d}/{folder}/attributes"), "").unwrap();
        for _ in 0..2 {
            remove(d, &address(1)).unwrap();
            assert_eq!(names(), ["Phone"]);
        }
        remove(d, "").unwrap();
        assert_eq!(names(), ["Phone"]);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn listed_as_hosts() {
        let d = &temp("list");
        let path = format!("{d}/{LIST}");
        fs::create_dir_all(Path::new(&path).parent().unwrap()).unwrap();
        let (one, two) = (laptop(1, "", 1), laptop(2, "", 2));
        assert!(list(d, &[&one]).is_none() && !Path::new(&path).exists(), "stock makes the list");
        connected(d, &[(3, 7)]);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
        let (file, text) = list(d, &[&one, &two]).unwrap();
        assert_eq!((&file, fs::read_to_string(&path).unwrap()), (&path, text.clone()));
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o666);
        assert!((1..=3).all(|i| text.to_uppercase().matches(&address(i)).count() == 1), "{text}");
        assert!(list(d, &[&one, &two]).is_none() && list(d, &[]).is_none(), "nothing new");
        fs::write(&path, [0xff]).unwrap();
        assert!(list(d, &[&one]).is_none() && fs::read(&path).unwrap() == [0xff], "damaged");
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn what_may_send_braille() {
        let is_host = |class| Pairing { class, ..laptop(1, "", 1) }.is_host();
        // A laptop, a phone, a tablet, a watch, and nothing told.
        for class in [0x2e410c, 0x5a020c, 0x000118, 0x000704, 0] {
            assert!(is_host(class), "{class:x}");
        }
        // A router, a headset, a keyboard, a printer, a toy, a scale and uncategorized.
        for class in [0x000300, 0x240404, 0x002540, 0x000680, 0x000804, 0x00090c, 0x001f00] {
            assert!(!is_host(class), "{class:x}");
        }
    }
}
