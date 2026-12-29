// SPDX-License-Identifier: MIT
//! The Bluetooth pairings of stock's own firmware, as BlueZ keeps them.

use crate::hosts::{is_address, LinkKey};
use crate::partition;
use std::cmp::Reverse;
use std::collections::HashMap;

/// One folder per adapter, in it one per device with an `info` file.
const BLUEZ: &str = "wirelessprofile/lib/bluetooth";
/// Stock's list of hosts, with when each last connected.
const LIST: &str = "wirelessprofile/known_hid_devices.json";
const MAX: u64 = 64 * 1024;

pub(crate) struct Pairing {
    pub address: String,
    pub name: String,
    pub key: LinkKey,
}

/// The hosts paired in stock, most recently connected first. `dir`: where the partition is.
pub(crate) fn pairings(dir: &str) -> Result<Vec<Pairing>, String> {
    let list = |path: &str| -> Result<Vec<String>, String> {
        let mut names: Vec<String> = std::fs::read_dir(path)
            .map_err(|e| e.to_string())?
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|n| is_address(n))
            .collect();
        names.sort();
        Ok(names)
    };
    let bluez = format!("{dir}/{BLUEZ}");
    let adapters = match list(&bluez) {
        Err(_) if !std::path::Path::new(&bluez).exists() => return Ok(Vec::new()),
        a => a?,
    };
    // The chip's own address, the same in stock and here. Which one it is isn't known yet.
    let [adapter] = &adapters[..] else {
        return if adapters.is_empty() { Ok(Vec::new()) } else { Err(format!("{} adapters", adapters.len())) };
    };
    let mut found = Vec::new();
    for address in list(&format!("{bluez}/{adapter}"))? {
        let Ok(Some(info)) = partition::read_text_if_there(&format!("{bluez}/{adapter}/{address}/info"), MAX) else { continue };
        found.extend(pairing(&address, &info));
    }
    let known = partition::read_text_if_there(&format!("{dir}/{LIST}"), MAX).ok().flatten().unwrap_or_default();
    let last = last_connections(&known);
    found.sort_by_key(|p| Reverse(last.get(&p.address))); // never connected: at the end
    Ok(found)
}

/// Address, name and key from a device's `info` file. None if it has no key or isn't a host.
fn pairing(address: &str, info: &str) -> Option<Pairing> {
    let value = |section, name| ini_value(info, section, name);
    if !is_host(value("General", "Class").unwrap_or("0")) {
        return None;
    }
    // The key's bytes are in the order the kernel gives them, as `LinkKey` has them.
    let key = LinkKey::from_text(&format!("{} {}", value("LinkKey", "Key")?, value("LinkKey", "Type")?))?;
    Some(Pairing { address: address.to_ascii_uppercase(), name: value("General", "Name").unwrap_or("").into(), key })
}

/// By its class of device: a computer, phone, tablet or watch. BlueZ leaves out a class of 0, as
/// of a computer that doesn't set one.
fn is_host(class: &str) -> bool {
    const UNSPECIFIED: u32 = 0;
    const COMPUTER: u32 = 1;
    const PHONE: u32 = 2;
    const WEARABLE: u32 = 7;
    let Ok(class) = u32::from_str_radix(class.trim_start_matches("0x"), 16) else { return false };
    let major = (class >> 8) & 0x1f;
    matches!(major, UNSPECIFIED | COMPUTER | PHONE | WEARABLE)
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

/// When each address in stock's list last connected, in seconds.
fn last_connections(json: &str) -> HashMap<String, u64> {
    let field = |entry: &str, name: &str| {
        let value = entry.split_once(&format!("\"{name}\""))?.1.split([',', '}']).next()?;
        Some(value.trim_matches(|c: char| !c.is_ascii_alphanumeric()).to_ascii_uppercase())
    };
    json.split('{').filter_map(|entry| Some((field(entry, "macAddress")?, field(entry, "lastConnection")?.parse().ok()?))).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;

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
    pub(crate) fn make(dir: &str, count: u8) {
        (1..=count).for_each(|i| add(dir, i, &info(&format!("Device {i}"), LAPTOP, i)));
        connected(dir, &(1..=count).map(|i| (i, i.into())).collect::<Vec<_>>());
    }

    #[test]
    fn hosts_by_last_connection() {
        let dir = std::env::temp_dir().join(format!("dumbfw-stock-{}", std::process::id()));
        let d = dir.to_str().unwrap();
        assert!(pairings(d).is_ok_and(|p| p.is_empty()), "Bluetooth never used");
        make(d, 4);
        add(d, 5, &info("Headset", "0x240404", 5));
        add(d, 6, "[General]\nName=No key\nClass=0x2e410c\n");
        fs::create_dir_all(format!("{d}/{BLUEZ}/00:00:5E:00:53:FF/cache")).unwrap(); // not a device
        let order = || pairings(d).unwrap().iter().map(|p| p.name.clone()).collect::<Vec<_>>();
        connected(d, &[(1, 1000), (2, 200), (4, 999), (5, 5000), (6, 6000)]);
        assert_eq!(order(), ["Device 1", "Device 4", "Device 2", "Device 3"]);
        for list in ["{\"devices\" : []}\n", "damaged"] {
            fs::write(format!("{d}/{LIST}"), list).unwrap();
            assert_eq!(order(), ["Device 1", "Device 2", "Device 3", "Device 4"]);
        }
        fs::create_dir_all(format!("{d}/{BLUEZ}/00:00:5E:00:53:FE")).unwrap();
        assert!(pairings(d).is_err(), "two adapters");
        fs::remove_dir_all(&dir).unwrap();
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
    fn one_pairing() {
        let p = pairing("00:00:5e:00:53:01", &info("A=B", LAPTOP, 0xab)).unwrap();
        assert_eq!((&*p.address, &*p.name, p.key.kind, p.key.value), ("00:00:5E:00:53:01", "A=B", 4, [0xab; 16]));
        let good = info("PC", LAPTOP, 1);
        let bare = good.replace("Name=PC\n", "").replace("Class=0x2e410c\n", "");
        assert_eq!(pairing("", &bare).unwrap().name, "");
        for missing in ["[LinkKey]\n", "Type=4\n"] {
            assert!(pairing("", &good.replace(missing, "")).is_none(), "{missing}");
        }
        assert!(pairing("", "").is_none());
    }

    #[test]
    fn what_may_send_braille() {
        // A phone, a tablet, a watch, and nothing told.
        for class in [LAPTOP, "0x5a020c", "0x000118", "0x000704", "0x000000", "0"] {
            assert!(is_host(class), "{class}");
        }
        // A router, a headset, a keyboard, a printer, a toy, a scale, uncategorized, and no number.
        for class in ["0x000300", "0x240404", "0x002540", "0x000680", "0x000804", "0x00090c", "0x001f00", "0x", "PC"] {
            assert!(!is_host(class), "{class}");
        }
    }
}
