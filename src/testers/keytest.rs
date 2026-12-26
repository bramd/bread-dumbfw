// SPDX-License-Identifier: MIT
//! Key tester: PID 1 of a USB-booted image. Prompts for each key on the cells and
//! records the keypad controller's raw scan codes, so the dumb firmware gets a
//! complete key map without vendor files. Also logs a read-only snapshot of the hardware.
//!
//! Writes to the stick: dumbfw-keymap.txt (the firmware's format) or
//! dumbfw-keymap-partial.txt, and keytest-log.txt.

use dumbfw::keys::{HOME_CODE, THUMB_KEYS, VOLUME_DOWN_CODE};
use dumbfw::sys::{self, EV_KEY, EV_MSC, EV_SYN, MSC_SCAN, SYN_DROPPED};
use dumbfw::{cells, msleep, now, say, show, STICK};
use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write as _;
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::path::Path;

const PROMPT_MS: u64 = 20000;
/// The keys leaven documents: dot 8 on the 40-cell braille keyboard, Enter on the Mantis.
const DOT8_SCAN: usize = 48;
const ENTER_SCAN: usize = 95;

/// HumanWare key codes from BRLTTY's brldefs-hw.h (HW_KEY_*).
const PROMPTS: &[(&str, u8)] = &[
    ("dot1", 2), ("dot2", 3), ("dot3", 4), ("dot4", 5), ("dot5", 6), ("dot6", 7),
    ("dot7", 8), ("space", 10), ("space2", 10),
    ("command1", 11), ("command2", 12), ("command3", 13),
    ("command4", 14), ("command5", 15), ("command6", 16),
    ("thumb previous", 17), ("thumb left", 18), ("thumb right", 19), ("thumb next", 20),
    ("home", HOME_CODE), ("volume down", VOLUME_DOWN_CODE),
];

/// Samples of the Mantis's keyboard, to check the scan codes of stock's driver.
const QWERTY: &[&str] = &["esc", "1", "6", "backspace", "q", "a", "fn", "space", "up arrow", "down arrow"];
/// Those keys have no HumanWare code.
const NO_CODE: u8 = 1;

/// Reads 32-bit registers at the given offsets in one page of physical memory. Not a PIO's ISR
/// (0x4c): reading it clears pending interrupts.
fn read_page<const N: usize>(page: u32, offsets: [usize; N]) -> io::Result<[u32; N]> {
    let p = sys::map_page(page)?;
    let values = offsets.map(|off| unsafe { p.add(off / 4).read_volatile() });
    unsafe { libc::munmap(p.cast(), 4096) };
    Ok(values)
}

/// Adds to the log on the stick. What could not be written stays, for the next time.
fn save(log: &mut String) {
    match dumbfw::append_file(&log_path(), log.as_bytes()) {
        Ok(()) => log.clear(),
        Err(e) => say!("writing {} failed: {e}", log_path()),
    }
}

struct Tester {
    keypad: File,
    pending: VecDeque<sys::InputEvent>,
    buttons: Option<File>,
    show_buttons: bool,
    /// By scan code: the HumanWare code, 0 for none, and the name.
    keys: BTreeMap<usize, (u8, String)>,
    /// Skips a prompt: dot 8, or Enter on a Mantis.
    skip_name: &'static str,
    skip_scan: Option<usize>,
    skipped: u32,
    events_dropped: u32,
    routing_recorded: usize,
    routing_skipped: bool,
    /// A Mantis: its key map is never complete.
    partial: bool,
    /// Collected in RAM and written between prompts: per-event writes to a slow
    /// stick could let the evdev buffer overflow during a fast run over the routing keys.
    log: String,
}

fn log_path() -> String {
    format!("{STICK}/keytest-log.txt")
}

fn show_for(text: &str, ms: u64) {
    show(text);
    msleep(ms);
}

impl Tester {
    /// Next raw key press within `timeout_ms`: its scan code. Every raw event goes
    /// to the log, whatever the prompt.
    fn next_press(&mut self, timeout_ms: u64) -> Option<usize> {
        let deadline = now() + timeout_ms as f64 / 1000.0;
        loop {
            let left = ((deadline - now()) * 1000.0) as i32;
            if left <= 0 {
                return None;
            }
            let Some(ev) = self.pending.pop_front() else {
                let mut p = [
                    libc::pollfd { fd: self.keypad.as_raw_fd(), events: libc::POLLIN, revents: 0 },
                    libc::pollfd { fd: self.buttons.as_ref().map_or(-1, |b| b.as_raw_fd()), events: libc::POLLIN, revents: 0 },
                ];
                if unsafe { libc::poll(p.as_mut_ptr(), 2, left) } <= 0 {
                    continue;
                }
                if p[0].revents & libc::POLLIN != 0 {
                    self.pending.extend(dumbfw::read_events(&mut self.keypad).unwrap_or_default());
                }
                if p[1].revents & libc::POLLIN != 0 {
                    self.log_buttons();
                }
                continue;
            };
            if ev.kind == EV_SYN && ev.code == SYN_DROPPED {
                self.events_dropped += 1;
                let _ = writeln!(self.log, "raw {:.3} EVENTS DROPPED by the input buffer", ev.time);
            }
            if ev.kind != EV_MSC || ev.code != MSC_SCAN {
                continue;
            }
            let raw = ev.value & 0xff;
            let scan = (raw & 0x7f) as usize;
            let down = raw & 0x80 != 0;
            let _ = writeln!(self.log, "raw {:.3} scan {scan} {}", ev.time, if down { "down" } else { "up" });
            if down {
                return Some(scan);
            }
        }
    }

    /// Power, volume and OK come through gpio-keys, not the keypad controller.
    fn log_buttons(&mut self) {
        let Some(b) = self.buttons.as_mut() else { return };
        for ev in dumbfw::read_events(b).unwrap_or_default().into_iter().filter(|e| e.kind == EV_KEY) {
            let name = sys::key_name(ev.code);
            let _ = writeln!(self.log, "raw {:.3} button {name} {}", ev.time, if ev.value != 0 { "down" } else { "up" });
            if self.show_buttons && ev.value == 1 {
                show(&format!("button {name}"));
            }
        }
    }

    fn assign(&mut self, scan: usize, code: u8, name: &str) {
        self.keys.insert(scan, (code, name.to_string()));
        let _ = writeln!(self.log, "map scan {scan} = {name} (code {code})");
    }

    /// One prompt: the first press of a key not yet assigned. The skip key skips any
    /// prompt, so keys the model lacks don't cost the full timeout.
    fn ask(&mut self, name: &str, code: u8) {
        show(&format!("press {name}"));
        let deadline = now() + PROMPT_MS as f64 / 1000.0;
        loop {
            let left = ((deadline - now()) * 1000.0) as u64; // 0 once it has passed
            let Some(scan) = self.next_press(left) else {
                let _ = writeln!(self.log, "prompt {name}: no key (timeout)");
                show_for("skipped", 600);
                return;
            };
            if Some(scan) == self.skip_scan {
                self.skipped += 1;
                let _ = writeln!(self.log, "prompt {name}: skipped with {}", self.skip_name);
                show_for("skipped", 600);
                return;
            }
            if let Some((_, taken)) = self.keys.get(&scan) {
                show_for(&format!("taken by {taken}"), 1000);
                show(&format!("press {name}"));
                continue;
            }
            self.assign(scan, code, name);
            show_for(&format!("{name} {scan}"), 700);
            return;
        }
    }

    /// Whether Fn and this key come through together, and as what: only for the log.
    fn ask_with_fn(&mut self, name: &str) {
        show(&format!("press fn and {name} together"));
        let _ = writeln!(self.log, "prompt fn and {name}");
        let mut wait = PROMPT_MS;
        while self.next_press(wait).is_some() {
            wait = 1500;
        }
    }

    /// Routing keys: pressed left to right, one new scan code per cell, until all
    /// cells are done or 20 s pass without a key. The skip key skips the whole run.
    fn ask_routing(&mut self) {
        show(&format!("routing left to right {} skips", self.skip_name));
        let mut done = 0;
        while done < cells() {
            let Some(scan) = self.next_press(PROMPT_MS) else { break };
            if Some(scan) == self.skip_scan {
                self.routing_skipped = true;
                let _ = writeln!(self.log, "routing keys: skipped with {} after {done}", self.skip_name);
                show_for("skipped", 600);
                break;
            }
            if self.keys.contains_key(&scan) {
                continue;
            }
            self.assign(scan, 80 + done as u8, &format!("routing{}", done + 1));
            show(&format!("r{} {scan}", done + 1));
            done += 1;
        }
        self.routing_recorded = done;
        let _ = writeln!(self.log, "routing keys recorded: {done} of {}", cells());
    }

    /// Anything not covered by a prompt (power, volume, other keys).
    fn free_run(&mut self) {
        show("other keys then wait");
        self.show_buttons = true;
        let mut n = 0;
        while let Some(scan) = self.next_press(PROMPT_MS) {
            if self.keys.contains_key(&scan) {
                continue;
            }
            n += 1;
            self.keys.insert(scan, (0, format!("other{n}")));
            let _ = writeln!(self.log, "unprompted key {n}: scan {scan}");
            show(&format!("other {scan}"));
        }
    }

    fn keymap_text(&self) -> String {
        let mut text = String::from(
            "# dumbfw key map written by the key tester\n# scan  humanware-code  name (255: home, the exit key; 254: volume down)\n",
        );
        // A lost routing key shifts every later index, so say so in the file itself.
        if self.events_dropped > 0 {
            let _ = writeln!(text, "# WARNING: key events were lost ({} times); run the key tester again", self.events_dropped);
        }
        if self.routing_recorded != cells() {
            let _ = writeln!(text, "# WARNING: {} routing keys recorded for {} cells", self.routing_recorded, cells());
        }
        for (scan, (code, name)) in self.keys.range(1..) {
            let _ = if *code != 0 { writeln!(text, "{scan} {code} {name}") } else { writeln!(text, "# {scan} unassigned {name}") };
        }
        text
    }

    /// Without all routing keys it gets a name that dumbfw doesn't read.
    fn keymap_name(&self) -> &'static str {
        if self.partial || self.routing_recorded != cells() { "dumbfw-keymap-partial.txt" } else { "dumbfw-keymap.txt" }
    }

    /// Returns whether that worked.
    fn write_keymap(&mut self) -> bool {
        let path = format!("{STICK}/{}", self.keymap_name());
        let _ = std::fs::remove_file(&path);
        let written = dumbfw::append_file(&path, self.keymap_text().as_bytes());
        if let Err(e) = &written {
            let _ = writeln!(self.log, "writing {path} failed: {e}");
        }
        written.is_ok()
    }
}

/// Read-only: the TUSB320's registers, the pins through /dev/mem (requesting the lines would
/// turn them into inputs), and what uses power.
fn capture_usb_state(log: &mut String) {
    log.push_str("--- usb state: booted from the stick\n");
    match sys::i2c_open("i2c@f801c000", 0x60) {
        None => log.push_str("tusb320: cannot open its I2C bus\n"),
        Some(f) => {
            log.push_str("tusb320 regs 0x00-0x0a:");
            for reg in 0..=10 {
                match sys::i2c_read_byte(&f, reg) {
                    Some(b) => {
                        let _ = write!(log, " {b:02x}");
                    }
                    None => log.push_str(" --"),
                }
            }
            log.push('\n');
        }
    }
    const REGS: [(&str, usize); 6] = [
        ("PSR(gpio)", 0x08), ("OSR(output)", 0x18), ("ODSR(out value)", 0x38),
        ("PDSR(pin level)", 0x3c), ("PUSR(pullup off)", 0x68), ("PPDSR(pulldown off)", 0x98),
    ];
    // All five banks: which unused pins float, or pull against a level set from outside.
    for bank in 0..5 {
        match read_page(0xfffff000, REGS.map(|r| 0x200 + bank * 0x200 + r.1)) {
            Err(e) => {
                let _ = writeln!(log, "/dev/mem PIO read failed: {e}");
                break;
            }
            Ok(values) => {
                for ((name, _), v) in REGS.iter().zip(values) {
                    let _ = writeln!(log, "PIO{} {name:<20} {v:08x}", (b'A' + bank as u8) as char);
                }
            }
        }
    }
    log.push_str("(TUSB320 ID = PA0, IRQ = PB15, usbCtrl = PB1, otgCtrl = PB2 in the stock DT)\n");
    // Which clocks and supplies are on, and who raises interrupts: what still uses power
    // with nothing to do.
    for path in ["/sys/kernel/debug/gpio", "/sys/kernel/debug/clk/clk_summary", "/sys/kernel/debug/regulator/regulator_summary", "/proc/interrupts"] {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let _ = write!(log, "--- {path}\n{text}");
            }
            Err(e) => {
                let _ = writeln!(log, "--- {path}: {e}");
            }
        }
    }
}

/// Read-only: chip IDs and revisions, to tell hardware versions apart. Leaves out the
/// serial numbers in the EEPROM and eMMC, so the log can be shared.
fn capture_chip_ids(log: &mut String) {
    const I2C0: &str = "i2c@f0014000";
    const I2C2: &str = "i2c@f801c000";
    log.push_str("--- chip ids (--: no answer)\n");
    let model = dumbfw::read_file("/proc/device-tree/model").unwrap_or_default();
    let _ = writeln!(log, "board file: {}", model.trim_end_matches('\0'));
    match read_page(0xffffe000, [0xe40, 0xe44]) { // DBGU_CIDR, DBGU_EXID
        Ok([cidr, exid]) => {
            let _ = writeln!(log, "soc: cidr {cidr:08x} exid {exid:08x} (SAMA5D31: exid 00444300), revision {}", cidr & 0x1f);
        }
        Err(e) => {
            let _ = writeln!(log, "soc: /dev/mem read failed: {e}");
        }
    }
    // Which low-power mode the DDR controller uses, as the bootloader left it: LPCB 0 none,
    // 1 self-refresh (broken, SAMA5D3 erratum 59.4.3), 2 power-down.
    match read_page(0xffffe000, [0xa1c, 0xa20, 0xa04]) { // MPDDRC_LPR, _MD, _RTR
        Ok([lpr, md, rtr]) => {
            let memory = match md & 7 { 3 => "LPDDR1", 6 => "DDR2", 7 => "LPDDR2", _ => "other" };
            let _ = writeln!(
                log,
                "ddr: lpr {lpr:08x} (lpcb {}, timeout {}, apde {}), md {md:08x} ({memory}), rtr {rtr:08x}",
                lpr & 3,
                (lpr >> 12) & 3,
                (lpr >> 16) & 1
            );
        }
        Err(e) => {
            let _ = writeln!(log, "ddr: /dev/mem read failed: {e}");
        }
    }

    // Byte 68 is the cell type, also when model.rs refuses it.
    match dumbfw::model::record() {
        Some(e) if e.len() > 68 => {
            let _ = writeln!(
                log,
                "eeprom: format {} cells {} keyboard {} model {} cell type {} (0 KGS_HV513, 1 KGS_HV509, 2 HW_HV509, 255 unset)",
                e[4], e[5], e[6], e[7], e[68]
            );
        }
        _ => log.push_str("eeprom: --\n"),
    }
    let cmdline = std::fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let cells_model = cmdline.split_whitespace().find(|t| t.starts_with("cells_model="));
    let _ = writeln!(log, "bootloader: {}", cells_model.unwrap_or("no cells_model"));

    let byte = |f: &Option<File>, reg| {
        f.as_ref().and_then(|f| sys::i2c_read_byte(f, reg)).map_or("--".into(), |v| format!("{v:02x}"))
    };
    let word = |f: &Option<File>, reg| {
        f.as_ref().and_then(|f| sys::i2c_read_word(f, reg)).map_or("----".into(), |v| format!("{v:04x}"))
    };
    // Linux reads the revision at 0xa0 on the TUSB320L only.
    let usbc = sys::i2c_open(I2C2, 0x60);
    let _ = writeln!(log, "usb-c tusb320: reg a0 {} (revision on the TUSB320L)", byte(&usbc, 0xa0));
    let charger = sys::i2c_open(I2C0, 0x6a);
    let _ = writeln!(log, "charger bq2589x: reg 14 {} (bits 5:3 part: 7 BQ25895, 3 BQ25890, 0 BQ25896; bits 1:0 revision)", byte(&charger, 0x14));
    let kind = sys::i2c_open_shared(I2C0, 0x68);
    let _ = writeln!(log, "i2c0 0x68: reg 00 {} 01 {} 04 {} (USB3751 charger detection; on the BI 40X the clock)", byte(&kind, 0), byte(&kind, 1), byte(&kind, 4));
    let gauge = sys::i2c_open(I2C0, 0x36);
    let _ = writeln!(log, "fuel gauge rt9428: reg 08 {} (version on the MAX17048)", word(&gauge, 0x08));
    // The kernel's drivers hold the next two.
    let keypad = sys::i2c_open_shared(I2C2, 0x08);
    let _ = writeln!(log, "keypad stm32: reg 00 {} (high digit: keyboard type) reg 01 {} (firmware version)", byte(&keypad, 0), byte(&keypad, 1));
    let codec = sys::i2c_open_shared(I2C2, 0x1c);
    let _ = writeln!(
        log,
        "codec rt5640: reg 00 {} (bits 2:1: 0 RT5639, 2 RT5640, 3 RT5642) fd {} fe {} ff {} (RT5640 family: 6231)",
        word(&codec, 0x00), word(&codec, 0xfd), word(&codec, 0xfe), word(&codec, 0xff)
    );

    log.push_str("emmc:");
    for name in ["name", "manfid", "oemid", "date", "hwrev", "fwrev", "prv", "rev"] {
        let value = dumbfw::read_file(&format!("/sys/block/mmcblk0/device/{name}"));
        let _ = write!(log, " {name} {}", value.as_deref().unwrap_or("--"));
    }
    log.push('\n');
}

fn main() {
    if std::process::id() != 1 {
        std::process::exit(1);
    }
    dumbfw::log_to("keytest", false);
    dumbfw::install_panic_hook(|| {});
    dumbfw::reader_init();
    show("keytest");
    let mut found = false;
    for _ in 0..600 {
        found = dumbfw::mount_stick();
        if found {
            break;
        }
        msleep(50);
    }
    if !found {
        say("boot stick not found");
        show("err no usb");
        dumbfw::stop_here();
    }
    let mut log = String::from("\n==== keytest run ====\n");
    capture_usb_state(&mut log);

    let mut keypad = None;
    for _ in 0..100 {
        keypad = dumbfw::open_input(dumbfw::KEYPAD_NAME);
        if keypad.is_some() {
            break;
        }
        msleep(50);
    }
    // After the wait: the keypad driver resets its controller while it starts. Written
    // at once, so it is on the stick even if the test is cut short.
    capture_chip_ids(&mut log);
    save(&mut log);
    match keypad {
        None => {
            show("err no keypad");
            say("keypad not found");
        }
        Some(keypad) => {
            let qwerty = matches!(dumbfw::model::record().and_then(|r| dumbfw::model::name(&r)), Some("_APHQT40" | "_HWQT40"));
            let (skip_name, skip_code, known_scan) = if qwerty { ("enter", NO_CODE, ENTER_SCAN) } else { ("dot8", 9, DOT8_SCAN) };
            let mut t = Tester {
                keypad,
                pending: VecDeque::new(),
                buttons: dumbfw::open_input(dumbfw::BUTTONS_NAME),
                show_buttons: false,
                keys: BTreeMap::new(),
                skip_name,
                skip_scan: None,
                skipped: 0,
                events_dropped: 0,
                routing_recorded: 0,
                routing_skipped: false,
                partial: qwerty,
                log,
            };
            // First the only known key, which skips prompts afterwards.
            show(&format!("press {skip_name}"));
            match t.next_press(60000) {
                Some(s) => {
                    t.assign(s, skip_code, skip_name);
                    t.skip_scan = Some(s);
                    show_for(&format!("{skip_name} {s}"), 800);
                    if s != known_scan {
                        let _ = writeln!(t.log, "{skip_name} is scan {s}, leaven documents {known_scan}");
                    }
                }
                None => {
                    let _ = writeln!(t.log, "prompt {skip_name}: no key (timeout)");
                }
            }
            show_for(&format!("{skip_name} skips a key"), 2500);
            save(&mut t.log);
            // Where volume down is a button, the keypad doesn't report it.
            let volume_is_button = Path::new("/proc/device-tree/dumbfw-buttons/volume-down").exists();
            let mut prompts = PROMPTS.to_vec();
            if qwerty {
                // Of the usual keys it has only the thumb keys; its Home is a button.
                prompts.retain(|p| THUMB_KEYS.contains(&p.1));
                prompts.splice(0..0, QWERTY.iter().map(|&name| (name, NO_CODE)));
            } else if volume_is_button {
                prompts.retain(|p| p.1 != VOLUME_DOWN_CODE);
            }
            for (name, code) in prompts {
                t.ask(name, code);
                save(&mut t.log);
            }
            if qwerty {
                ["1", "6", "backspace", "up arrow", "down arrow"].iter().for_each(|name| t.ask_with_fn(name));
            }
            t.ask_routing();
            save(&mut t.log);
            t.free_run();
            let written = t.write_keymap();
            let _ = writeln!(t.log, "prompts skipped with {skip_name}: {}", t.skipped);
            if !written || t.events_dropped > 0 || (t.routing_recorded != cells() && !t.routing_skipped) {
                show_for("warning see log", 4000);
            }
            log = std::mem::take(&mut t.log);
        }
    }
    let _ = write!(log, "--- keytest messages\n{}", dumbfw::log_text());
    if let Some(kernel) = sys::kernel_log() {
        let _ = write!(log, "--- dmesg\n{}", String::from_utf8_lossy(&kernel));
    }
    save(&mut log);
    let _ = sys::unmount(STICK);
    sys::sync();
    show("done remove usb");
    while dumbfw::any_usb_disk() {
        msleep(200);
    }
    show("rebooting");
    sys::reboot();
    dumbfw::stop_here();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tester() -> Tester {
        Tester {
            keypad: File::open("/dev/null").unwrap(),
            pending: VecDeque::new(),
            buttons: None,
            show_buttons: false,
            keys: BTreeMap::new(),
            skip_name: "dot8",
            skip_scan: Some(48),
            skipped: 0,
            events_dropped: 0,
            routing_recorded: 0,
            routing_skipped: false,
            partial: false,
            log: String::new(),
        }
    }

    fn event(kind: u16, code: u16, value: i32) -> sys::InputEvent {
        sys::InputEvent { time: 1.5, kind, code, value }
    }

    fn press(t: &mut Tester, scans: impl IntoIterator<Item = i32>) {
        for scan in scans {
            t.pending.extend([event(EV_MSC, MSC_SCAN, scan | 0x80), event(EV_MSC, MSC_SCAN, scan)]);
        }
    }

    #[test]
    fn a_prompt_takes_a_new_key_or_is_skipped() {
        let mut t = tester();
        t.assign(41, 2, "dot1");
        press(&mut t, [41, 42]);
        t.ask("dot2", 3);
        assert_eq!((t.keys[&41].0, t.keys[&42].0), (2, 3));
        press(&mut t, [48]);
        t.ask("dot3", 4);
        assert_eq!((t.skipped, t.keys.len()), (1, 2));
    }

    #[test]
    fn a_swipe_over_the_routing_keys_becomes_a_key_map() {
        let mut t = tester();
        t.assign(60, 17, "thumb previous");
        t.pending.push_back(event(EV_SYN, SYN_DROPPED, 0));
        // Key 3 bounces, and a known key comes in between.
        press(&mut t, [1, 2, 3, 3, 60].into_iter().chain(4..=20));
        t.ask_routing();
        let text = t.keymap_text();
        let (map, n) = dumbfw::hid::parse_keymap(&text);
        assert_eq!((n, map[60]), (21, 17));
        assert!((1..=20).all(|s| map[s] == 79 + s as u8));
        assert!(text.contains("events were lost (1 times)") && !text.contains("routing keys recorded"));
        assert_eq!(t.keymap_name(), "dumbfw-keymap.txt");
        assert!(t.log.contains("raw 1.500 scan 20 down"), "the time of the key");
    }

    #[test]
    fn a_map_without_all_routing_keys_is_not_for_the_firmware() {
        let mut t = tester();
        press(&mut t, [1, 2, 48]);
        t.ask_routing();
        assert!(t.routing_skipped && t.keymap_text().contains("2 routing keys recorded for 20 cells"));
        assert_eq!(t.keymap_name(), "dumbfw-keymap-partial.txt");
        // Also when nobody pressed on.
        t.routing_skipped = false;
        assert_eq!(t.keymap_name(), "dumbfw-keymap-partial.txt");
        t.routing_recorded = cells();
        assert_eq!(t.keymap_name(), "dumbfw-keymap.txt");
        t.partial = true;
        assert_eq!(t.keymap_name(), "dumbfw-keymap-partial.txt");
    }
}
