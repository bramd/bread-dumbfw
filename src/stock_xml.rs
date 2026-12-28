// SPDX-License-Identifier: MIT
//! Reads and edits the text of stock's XML files.

/// The text of `<Setting name="NAME">text</Setting>`.
pub(crate) fn value<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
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
pub(crate) fn bool_value(xml: &str, name: &str) -> Option<bool> {
    match value(xml, name)? {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}

/// The text of `<NAME>text</NAME>`.
pub(crate) fn element<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    Some(xml.split_once(&format!("<{name}>"))?.1.split_once(&format!("</{name}>"))?.0.trim())
}

pub(crate) fn on_off(text: &str) -> Option<bool> {
    match text.to_ascii_lowercase().as_str() {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

const UNKNOWN: &str = "an unknown form";

/// Where the closing tag of a whole file starts. Stock writes a file in place, so a power cut
/// can leave half of one.
fn end_of(xml: &str) -> Result<usize, String> {
    let root = xml.rfind("</").ok_or("no closing tag")?;
    let name = xml[root + 2..].trim_end().strip_suffix('>').unwrap_or("");
    let first = xml.split('<').find(|tag| tag.starts_with(|c: char| c.is_ascii_alphabetic()));
    let is_root = first.and_then(|tag| tag.strip_prefix(name)).is_some_and(|rest| rest.starts_with(['>', ' ']));
    if !is_root {
        return Err("the file is cut off".into());
    }
    Ok(root)
}

/// The file with one `<Setting>` changed and everything else as it was. Refuses a file that
/// isn't what we expect.
pub(crate) fn with_value(xml: &str, name: &str, text: &str) -> Result<String, String> {
    const END: &str = "</Setting>";
    let old = value(xml, name);
    // Booleans in the spelling that is there.
    let text = match (text, old) {
        ("true", Some("0" | "1")) => "1",
        ("false", Some("0" | "1")) => "0",
        _ => text,
    };
    if old == Some(text) {
        return Ok(xml.into());
    }
    let root = end_of(xml)?;
    let attr = format!("name=\"{name}\"");
    let changed = match xml.split_once(&attr) {
        None => format!("{}\t<Setting {attr}>{text}{END}\n{}", &xml[..root], &xml[root..]),
        Some((_, rest)) if rest.contains(&attr) => return Err("more than one".into()),
        Some((before, rest)) => {
            let (tag, rest) = rest.split_once('>').ok_or(UNKNOWN)?;
            match tag.trim() {
                _ if !before.ends_with("<Setting ") => return Err(UNKNOWN.into()),
                "/" => format!("{before}{attr}>{text}{END}{rest}"),
                "" => {
                    let old = rest.split_once(END).ok_or(UNKNOWN)?.0;
                    if old.contains('<') {
                        return Err(UNKNOWN.into());
                    }
                    format!("{before}{attr}{tag}>{text}{}", &rest[old.len()..])
                }
                _ => return Err(UNKNOWN.into()),
            }
        }
    };
    if value(&changed, name) == Some(text) { Ok(changed) } else { Err("the change did not work".into()) }
}

/// The same for `<NAME>`.
pub(crate) fn with_element(xml: &str, name: &str, text: &str) -> Result<String, String> {
    let root = end_of(xml)?;
    let (tag, close) = (format!("<{name}"), format!("</{name}>"));
    let Some((before, rest)) = xml.split_once(&tag) else {
        return Ok(format!("{}    {tag}>{text}{close}\n{}", &xml[..root], &xml[root..]));
    };
    let after = match rest.strip_prefix("/>") {
        Some(after) => after,
        None => {
            let (old, after) = rest.strip_prefix('>').and_then(|r| r.split_once(&close)).ok_or(UNKNOWN)?;
            if old.contains('<') {
                return Err(UNKNOWN.into());
            }
            after
        }
    };
    if after.contains(&tag) {
        return Err(UNKNOWN.into());
    }
    Ok(format!("{before}{tag}>{text}{close}{after}"))
}

#[cfg(test)]
pub(crate) const FILE: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<BrailleReaderProfile version=\"0.4\">\n\
    \t<Setting name=\"AirplaneMode\">false</Setting>\n\t<Setting name=\"BluetoothEnabled\"/>\n\
    \t<Setting name=\"DisablePerkinsInTerminal\">0</Setting>\n\t<Setting name=\"Nickname\">é &amp; 0</Setting>\n</BrailleReaderProfile>\n";

#[cfg(test)]
pub(crate) const TIME_FILE: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<UserTime>\n    <GMTLastDate>1788102686</GMTLastDate>\n\
    \x20   <Offset>3574</Offset>\n    <DST>on</DST>\n    <Clock24Hour>true</Clock24Hour>\n</UserTime>\n";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_booleans() {
        let read = |xml: &str| bool_value(&format!("<Setting name=\"B\">1</Setting>\n{xml}"), "A");
        for (text, expected) in [("1", Some(true)), ("true", Some(true)), ("0", Some(false)), ("false", Some(false)), ("", None), ("yes", None)] {
            assert_eq!(read(&format!("<Setting name=\"A\">{text}</Setting>")), expected, "{text}");
        }
        for other in ["", "<Setting name=\"A\"/>", "<Setting name=\"AB\">1</Setting>", "<Setting name=\"A\">1", "<Setting name=\"A\""] {
            assert_eq!(read(other), None, "{other}");
        }
    }

    #[test]
    fn changes_one_setting_and_nothing_else() {
        let changed = |name, old: &str, new: &str| {
            let on = with_value(FILE, name, "true").unwrap();
            assert_eq!(on, FILE.replace(old, new));
            let off = with_value(&on, name, "false").unwrap();
            assert_eq!(bool_value(&off, name), Some(false));
        };
        changed("AirplaneMode", "AirplaneMode\">false", "AirplaneMode\">true");
        changed("DisablePerkinsInTerminal", "Terminal\">0", "Terminal\">1");
        changed("BluetoothEnabled", "BluetoothEnabled\"/>", "BluetoothEnabled\">true</Setting>");
        changed("New", "</BrailleReaderProfile>", "\t<Setting name=\"New\">true</Setting>\n</BrailleReaderProfile>");
        // On and off again gives the same file, in the spelling it had.
        for name in ["AirplaneMode", "DisablePerkinsInTerminal"] {
            assert_eq!(with_value(&with_value(FILE, name, "true").unwrap(), name, "false").unwrap(), FILE);
        }
        assert_eq!(with_element(TIME_FILE, "Offset", "-18000").unwrap(), TIME_FILE.replace("3574", "-18000"));
        assert_eq!(with_element(&TIME_FILE.replace("<Offset>3574</Offset>", "<Offset/>"), "Offset", "3574").unwrap(), TIME_FILE);
        assert_eq!(with_element(TIME_FILE, "New", "1").unwrap(), TIME_FILE.replace("</UserTime>", "    <New>1</New>\n</UserTime>"));
    }

    #[test]
    fn refuses_files_it_does_not_know() {
        // However much of the file a power cut left.
        let whole = FILE.trim_end().len();
        for end in (0..whole).filter(|&e| FILE.is_char_boundary(e)) {
            assert!(with_value(&FILE[..end], "AirplaneMode", "true").is_err(), "cut off at {end}");
        }
        assert!(with_value(&FILE[..whole], "AirplaneMode", "true").is_ok());
        for (old, new) in [
            ("<Setting name=\"AirplaneMode\">", "<Setting name=\"AirplaneMode\" type=\"x\">"),
            ("<Setting name=\"AirplaneMode\">", "<Other name=\"AirplaneMode\">"),
            ("BluetoothEnabled", "AirplaneMode"),
            ("AirplaneMode\">false</Setting>", "AirplaneMode\">false"),
        ] {
            assert!(FILE.contains(old));
            assert!(with_value(&FILE.replace(old, new), "AirplaneMode", "true").is_err(), "{new}");
        }
    }

    #[test]
    fn refuses_time_files_it_does_not_know() {
        let whole = TIME_FILE.trim_end().len();
        for end in 0..whole {
            assert!(with_element(&TIME_FILE[..end], "Offset", "0").is_err(), "cut off at {end}");
        }
        for (old, new) in [
            ("<GMTLastDate>1788102686</GMTLastDate>", "<Offset/>"),
            ("GMTLastDate", "Offset"),
            ("<Offset>", "<Offset x=\"1\">"),
            ("<Offset>3574</Offset>", "<Offset />"),
            ("3574</Offset>", "3574"),
            ("3574", "<b>3574</b>"),
        ] {
            assert!(TIME_FILE.contains(old));
            assert!(with_element(&TIME_FILE.replace(old, new), "Offset", "0").is_err(), "{new}");
        }
    }
}
