// SPDX-License-Identifier: MIT
//! Key tester: PID 1 of a USB-booted image. Prompts for each key on the cells and
//! records the keypad controller's raw scan codes, so the dumb firmware gets a
//! complete key map without vendor files. Also records, read-only, the USB-C switch
//! state the bootloader leaves behind and which chips and revisions the reader has.
//!
//! Writes to the stick: dumbfw-keymap.txt (the firmware's format), keytest-log.txt.

use dumbfw::sys::{self, EV_KEY, EV_MSC, EV_SYN, MSC_SCAN, SYN_DROPPED};
use dumbfw::{cells, msleep, now, say, show, STICK};
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::fs::File;
use std::os::fd::AsRawFd;

const PROMPT_MS: u64 = 20000;
/// The one key leaven documents for the 40-cell braille keyboard.
const DOT8_SCAN: usize = 48;

/// HumanWare key codes from BRLTTY's brldefs-hw.h (HW_KEY_*).
const PROMPTS: &[(&str, u8)] = &[
    ("dot1", 2), ("dot2", 3), ("dot3", 4), ("dot4", 5), ("dot5", 6), ("dot6", 7),
    ("dot7", 8), ("dot8", 9), ("space", 10), ("space2", 10),
    ("command1", 11), ("command2", 12), ("command3", 13),
    ("command4", 14), ("command5", 15), ("command6", 16),
    ("thumb previous", 17), ("thumb left", 18), ("thumb right", 19), ("thumb next", 20),
    ("home", 255), // the firmware's exit key, not a HumanWare key
    ("volume down", 254), // not a HumanWare key; on the keypad only on the BI 40X
    ("joystick up", 21), ("joystick down", 22), ("joystick left", 23),
    ("joystick right", 24), ("joystick press", 25),
];

struct Tester {
    keypad: File,
    pending: VecDeque<sys::InputEvent>,
    buttons: Option<File>,
    show_buttons: bool,
    code_of_scan: [u8; 128], // 0: not assigned
    name_of_scan: Vec<String>,
    skipped_with_dot8: u32,
    dot8_scan: Option<usize>,
    events_dropped: u32,
    routing_recorded: usize,
    /// Routing skipped with dot 8: the key map lacks those keys, so it gets a name that dumbfw
    /// doesn't read, so that the built-in map stays in use.
    routing_skipped: bool,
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
    fn flush_log(&mut self) {
        if !self.log.is_empty() {
            if let Err(e) = dumbfw::append_file(&log_path(), self.log.as_bytes()) {
                say!("writing {} failed: {e}", log_path());
            }
            self.log.clear();
        }
    }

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
                let _ = writeln!(self.log, "raw {:.3} EVENTS DROPPED by the input buffer", now());
            }
            if ev.kind != EV_MSC || ev.code != MSC_SCAN {
                continue;
            }
            let raw = ev.value & 0xff;
            let scan = (raw & 0x7f) as usize;
            let down = raw & 0x80 != 0;
            let _ = writeln!(self.log, "raw {:.3} scan {scan} {}", now(), if down { "down" } else { "up" });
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
            let _ = writeln!(self.log, "raw {:.3} button {name} {}", now(), if ev.value != 0 { "down" } else { "up" });
            if self.show_buttons && ev.value == 1 {
                show(&format!("button {name}"));
            }
        }
    }

    fn assign(&mut self, scan: usize, code: u8, name: &str) {
        self.code_of_scan[scan] = code;
        self.name_of_scan[scan] = name.to_string();
        let _ = writeln!(self.log, "map scan {scan} = {name} (code {code})");
    }

    /// One prompt: the first press of a key not yet assigned. Dot 8 skips any other
    /// prompt, so keys the model lacks don't cost the full timeout.
    fn ask(&mut self, name: &str, code: u8) {
        show(&format!("press {name}"));
        let deadline = now() + PROMPT_MS as f64 / 1000.0;
        loop {
            let left = ((deadline - now()) * 1000.0).max(0.0) as u64;
            let Some(scan) = (left > 0).then(|| self.next_press(left)).flatten() else {
                let _ = writeln!(self.log, "prompt {name}: no key (timeout)");
                show_for("skipped", 600);
                return;
            };
            if Some(scan) == self.dot8_scan {
                self.skipped_with_dot8 += 1;
                let _ = writeln!(self.log, "prompt {name}: skipped with dot 8");
                show_for("skipped", 600);
                return;
            }
            if self.code_of_scan[scan] != 0 {
                show_for(&format!("taken by {}", self.name_of_scan[scan]), 1000);
                show(&format!("press {name}"));
                continue;
            }
            self.assign(scan, code, name);
            show_for(&format!("{name} {scan}"), 700);
            return;
        }
    }

    /// Routing keys: pressed left to right, one new scan code per cell, until all
    /// cells are done or 20 s pass without a new key. Dot 8 skips the whole run.
    fn ask_routing(&mut self) {
        show("routing left to right dot8 skips");
        let mut done = 0;
        while done < cells() {
            let Some(scan) = self.next_press(PROMPT_MS) else { break };
            if Some(scan) == self.dot8_scan {
                self.routing_skipped = true;
                let _ = writeln!(self.log, "routing keys: skipped with dot 8 after {done}");
                show_for("skipped", 600);
                break;
            }
            if self.code_of_scan[scan] != 0 {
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
            if self.code_of_scan[scan] != 0 || !self.name_of_scan[scan].is_empty() {
                continue;
            }
            n += 1;
            self.name_of_scan[scan] = format!("other{n}");
            let _ = writeln!(self.log, "unprompted key {n}: scan {scan}");
            show(&format!("other {scan}"));
        }
    }

    fn write_keymap(&mut self) {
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
        for s in 1..128 {
            if self.code_of_scan[s] != 0 {
                let _ = writeln!(text, "{s} {} {}", self.code_of_scan[s], self.name_of_scan[s]);
            } else if !self.name_of_scan[s].is_empty() {
                let _ = writeln!(text, "# {s} unassigned {}", self.name_of_scan[s]);
            }
        }
        let name = if self.routing_skipped { "dumbfw-keymap-partial.txt" } else { "dumbfw-keymap.txt" };
        let path = format!("{STICK}/{name}");
        let _ = std::fs::remove_file(&path);
        if let Err(e) = dumbfw::append_file(&path, text.as_bytes()) {
            let _ = writeln!(self.log, "writing {path} failed: {e}");
        }
    }
}

/// Read-only snapshot of the USB-C switching: TUSB320 registers and PIO A/B state
/// through /dev/mem (requesting the lines would turn them into inputs).
fn capture_usb_state(log: &mut String, label: &str) {
    let _ = writeln!(log, "--- usb state: {label}");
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
    let offsets = REGS.map(|r| r.1);
    // All five banks: which unused pins float, or pull against a level set from outside.
    for bank in 0..5 {
        match sys::read_pio(bank, &offsets) {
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
    match sys::read_soc_id() {
        Ok((cidr, exid)) => {
            let _ = writeln!(log, "soc: cidr {cidr:08x} exid {exid:08x} (SAMA5D31: exid 00444300), revision {}", cidr & 0x1f);
        }
        Err(e) => {
            let _ = writeln!(log, "soc: /dev/mem read failed: {e}");
        }
    }
    // Which low-power mode the DDR controller uses outside cpuidle, as the bootloader left
    // it: LPCB 0 none, 1 self-refresh (broken, SAMA5D3 erratum 59.4.3), 2 power-down.
    match sys::read_ddrc() {
        Ok((lpr, md, rtr)) => {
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

    // Same paths as bread-model. Byte 68 is the cell type, also when bread-model refuses it.
    let eeprom = ["/sys/bus/nvmem/devices/0-00500/nvmem", "/sys/bus/i2c/devices/0-0050/eeprom"]
        .iter()
        .find_map(|p| std::fs::read(p).ok());
    match eeprom {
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
    capture_usb_state(&mut log, "booted from the stick");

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
    match dumbfw::append_file(&log_path(), log.as_bytes()) {
        Ok(()) => log.clear(),
        Err(e) => say!("writing {} failed: {e}", log_path()),
    }
    match keypad {
        None => {
            show("err no keypad");
            say("keypad not found");
        }
        Some(keypad) => {
            let mut t = Tester {
                keypad,
                pending: VecDeque::new(),
                buttons: dumbfw::open_input(dumbfw::BUTTONS_NAME),
                show_buttons: false,
                code_of_scan: [0; 128],
                name_of_scan: vec![String::new(); 128],
                skipped_with_dot8: 0,
                dot8_scan: None,
                events_dropped: 0,
                routing_recorded: 0,
                routing_skipped: false,
                log,
            };
            // Dot 8 first: it is the only known key, and it skips prompts afterwards.
            show("press dot8");
            let scan = t.next_press(60000);
            if let Some(s) = scan {
                t.assign(s, 9, "dot8");
                t.dot8_scan = Some(s);
                show_for(&format!("dot8 {s}"), 800);
            }
            if scan != Some(DOT8_SCAN) {
                let _ = writeln!(t.log, "dot 8 is scan {}, leaven documents {DOT8_SCAN}", scan.map_or(0, |s| s));
            }
            show_for("dot8 skips a key", 2500);
            t.flush_log();
            for &(name, code) in PROMPTS.iter().filter(|p| p.1 != 9) {
                t.ask(name, code);
                t.flush_log();
            }
            t.ask_routing();
            t.flush_log();
            t.free_run();
            t.write_keymap();
            let _ = writeln!(t.log, "prompts skipped with dot 8: {}", t.skipped_with_dot8);
            if t.events_dropped > 0 || (t.routing_recorded != cells() && !t.routing_skipped) {
                show_for("warning see log", 4000);
            }
            log = std::mem::take(&mut t.log);
        }
    }
    let _ = write!(log, "--- keytest messages\n{}", dumbfw::log_text());
    if let Err(e) = dumbfw::append_file(&log_path(), log.as_bytes()) {
        say!("writing {} failed: {e}", log_path());
    }
    dumbfw::dump_kernel_log(&log_path());
    sys::umount(STICK);
    sys::sync();
    show("done remove usb");
    while dumbfw::any_usb_disk() {
        msleep(200);
    }
    show("rebooting");
    sys::reboot();
    dumbfw::stop_here();
}
