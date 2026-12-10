// SPDX-License-Identifier: MIT
//! Dumb firmware: makes the reader a USB HID braille display speaking HumanWare's
//! HID protocol, as BRLTTY's "hw" driver and NVDA's brailliantB driver expect it.
//!
//! The HID function is implemented in userspace on FunctionFS, not with the kernel's
//! f_hid: both drivers send cells with a SET_REPORT control request and require an
//! OUT endpoint too, and f_hid (6.6) stalls SET_REPORT when an OUT endpoint exists.
//! FunctionFS also lets us answer GET_REPORT for the capabilities report.
//!
//! As PID 1 on the reader it also does the init duties (see reader_init). Run as a
//! normal program (the QEMU test), it only bridges the gadget.

use dumbfw::hid::{self, REP_CELLS, REP_KEEP_AWAKE};
use dumbfw::sys::{self, raw_read, raw_write, EV_KEY, EV_MSC, EV_SYN, KEY_BRL_DOT8, KEY_ENTER, KEY_POWER, KEY_VOLUMEDOWN, MSC_SCAN, SYN_DROPPED};
use dumbfw::bluetooth::{self, Chip};
use dumbfw::settings::{self, Settings};
use dumbfw::sleep::{HostOutput, Sleep};
use dumbfw::status::{self, Info, Link, Switch};
use dumbfw::{cells, clock, emmc, msleep, now, partition, say, sound, STICK};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::sync::{Condvar, Mutex, OnceLock};

const GADGET: &str = "/sys/kernel/config/usb_gadget/dumbfw";
const FFS: &str = "/dev/ffs-hid";
const KEYMAP_BUILTIN: &str = "/etc/dumbfw/keymap.txt";
/// Not a HumanWare key: Home switches to the status and back, or held, is our exit.
const HOME_CODE: u8 = 255;
/// Not a HumanWare key either: the BI 40X has volume down on the keypad, not on a GPIO.
const VOLUME_DOWN_CODE: u8 = 254;
/// HumanWare's Space. Both space bars have it.
const SPACE_CODE: u8 = 10;

/// HumanWare codes: previous, left, right, next.
const THUMB_KEYS: std::ops::RangeInclusive<u8> = 17..=20;
/// HumanWare codes of the routing keys, from the left.
const ROUTING_KEYS: std::ops::RangeInclusive<u8> = 80..=119;
/// On the cells while connected, until the screen reader sends braille.
const FALLBACK: &str = "braille display";

struct Model {
    eeprom: &'static str, // bread-model output
    pid: u16,
    product: &'static str, // Bluetooth product names NVDA matches; harmless over USB
    short: &'static str,   // on the status line: 3 cells on 20-cell models
}

const MODELS: &[Model] = &[
    Model { eeprom: "_HWBI40", pid: 0xc131, product: "Brailliant BI 40X", short: "BI 40X" },
    Model { eeprom: "_HWBI20", pid: 0xc141, product: "Brailliant BI 20X", short: "20X" },
    Model { eeprom: "_APHQT40", pid: 0xc111, product: "APH Mantis Q40", short: "Mantis Q40" },
    Model { eeprom: "_HWQT40", pid: 0xc111, product: "APH Mantis Q40", short: "Mantis Q40" }, // guess: no known PID of its own
    Model { eeprom: "_APHBT20", pid: 0xc101, product: "APH Chameleon 20", short: "C20" },
    Model { eeprom: "_HWBT20", pid: 0xc121, product: "Humanware BrailleOne", short: "ONE" },
    Model { eeprom: "_NLSBR20", pid: 0xce01, product: "NLS eReader Humanware", short: "NLS" },
];

struct Shared {
    pressed: [u8; 256], // scans held, by HumanWare code (two space bars share 10)
    keys_dirty: bool,
    connected: bool,   // a host has configured us, short drops ignored
    on_status: bool,   // Home: the status line, though connected
    line: usize,       // of the status lines
    cellbuf: [u8; 40], // the host's braille, or FALLBACK until it sends any
    host_wrote: bool,
    message: Option<(String, f64)>, // over everything else, until then
    shown: Option<[u8; 40]>,        // on the cells now
    display_failed: bool,           // the last write
    host_alive: bool,               // took or sent a report since the last disconnect
    info: Info,
    settings: Settings,
    bluetooth: Option<bool>, // whether the chip is on; None without one we know
    bluetooth_busy: Option<&'static str>, // what a thread is doing with the chip
    sleep: Sleep,
    host_output: HostOutput,
}

impl Shared {
    fn new(settings: Settings, sleep_after: Option<f64>) -> Shared {
        Shared {
            pressed: [0; 256],
            keys_dirty: false,
            connected: false,
            on_status: false,
            line: 0,
            cellbuf: dumbfw::text_cells(FALLBACK),
            host_wrote: false,
            message: None,
            shown: None,
            display_failed: false,
            host_alive: false,
            info: Info { perkins_off: settings.disable_perkins, ..Info::default() },
            settings,
            bluetooth: None,
            bluetooth_busy: None,
            sleep: Sleep::new(sleep_after, now()),
            host_output: HostOutput::new(dumbfw::text_cells(FALLBACK)),
        }
    }

    /// Keeps the cells awake, or wakes them unless the user turned them off; returns whether
    /// it woke them. If so they are still off, until the next refresh.
    fn activity(&mut self) -> bool {
        let woke = self.sleep.activity(now());
        self.woken(woke)
    }

    /// Wakes the cells whoever turned them off: for power, and before the reader stops.
    fn wake(&mut self) -> bool {
        let woke = self.sleep.wake(now());
        self.woken(woke)
    }

    fn woken(&mut self, woke: bool) -> bool {
        if woke {
            self.shown = None;
            say("cells: awake");
        }
        woke
    }

    /// After `Sleep` said so.
    fn cells_off(&mut self) {
        self.message = None;
        say("cells: asleep");
        if let Err(e) = dumbfw::write_file(&format!("{}cells_off", dumbfw::DISPLAY_DEV), "1") {
            // At least the pins down.
            say!("cells_off failed: {e}");
            if let Some(mut d) = fw().display.as_ref() {
                let _ = d.write_all(&[0; 40][..cells()]);
            }
        }
    }

    /// Whether the cells and keys are the host's, not the status line's.
    fn host_view(&self) -> bool {
        self.connected && !self.on_status
    }

    /// Switches between the host and the status, which always starts at its first line.
    /// The host sees all keys released: what is pressed on the status stays here.
    fn set_view(&mut self, connected: bool, on_status: bool) {
        self.activity();
        (self.connected, self.on_status, self.line, self.message) = (connected, on_status, 0, None);
        if !self.host_view() {
            self.pressed = [0; 256];
            self.keys_dirty = true;
        }
        if !connected {
            (self.cellbuf, self.host_wrote, self.host_alive) = (dumbfw::text_cells(FALLBACK), false, false);
        }
    }

    /// The switch right under a routing key, on the first status line.
    fn switch_at(&self, code: u8) -> Option<Switch> {
        if self.line != 0 || !ROUTING_KEYS.contains(&code) {
            return None;
        }
        self.info.switch_at((code - ROUTING_KEYS.start()) as usize, cells())
    }

    /// Any other key pressed on the status; returns whether that changed what it shows.
    fn status_key(&mut self, code: u8) -> bool {
        if !THUMB_KEYS.contains(&code) {
            return false;
        }
        self.line = (self.line + 1) % status::LINES;
        self.message = None;
        true
    }

    /// Puts on the cells what belongs there now, if that isn't there yet.
    fn refresh(&mut self) {
        if self.sleep.asleep() {
            return;
        }
        let cells = match &self.message {
            Some((text, _)) => dumbfw::text_cells(text),
            None if self.host_view() => self.cellbuf,
            None => dumbfw::text_cells(&self.info.line(self.line, cells())),
        };
        if self.shown == Some(cells) {
            return;
        }
        self.shown = Some(cells);
        if let Some(mut d) = fw().display.as_ref() {
            match d.write_all(&cells[..dumbfw::cells()]) {
                Ok(()) => self.display_failed = false,
                // Once more within a second; after that only when there is something else to show.
                Err(e) if !std::mem::replace(&mut self.display_failed, true) => {
                    say!("display write failed: {e}");
                    self.shown = None;
                }
                Err(_) => {}
            }
        }
    }
}

struct Fw {
    state: Mutex<Shared>,
    keys_changed: Condvar,
    display: Option<File>,
    report_desc: Vec<u8>,
}

static FW: OnceLock<Fw> = OnceLock::new();

fn fw() -> &'static Fw {
    FW.get().expect("firmware state")
}

/// Shown over everything else for 3 s.
fn notice(text: &str) {
    message(text, now() + 3.0);
}

/// Shown until something else replaces it: errors, installing, switching off.
fn announce(text: &str) {
    fw().state.lock().unwrap().wake();
    message(text, f64::INFINITY);
}

fn message(text: &str, until: f64) {
    let mut st = fw().state.lock().unwrap();
    st.activity();
    st.message = Some((text.into(), until));
    st.refresh();
    drop(st);
    say!("shown: {text}");
}

// ---- Switches ----
// Saving and the chip take a while, so they get a thread; the main loop never waits.

/// Saves a setting as it is by then, and says so when that fails: `text` still holds then.
fn save(name: &str, get: fn(&Settings) -> bool, text: &str) {
    if let Err(e) = settings::save(name, || get(&fw().state.lock().unwrap().settings)) {
        say!("settings: {name} not saved: {e}");
        notice(&format!("{text} unsaved"));
    }
}

fn toggle_perkins() {
    let text = {
        let mut st = fw().state.lock().unwrap();
        st.settings.disable_perkins ^= true;
        st.info.perkins_off = st.settings.disable_perkins;
        st.settings.perkins_text()
    };
    notice(text);
    std::thread::spawn(move || save(settings::DISABLE_PERKINS, |s| s.disable_perkins, text));
}

static CHIP: Mutex<Option<Chip>> = Mutex::new(None);

/// Starts or stops the chip itself; returns whether that worked.
fn switch_chip(on: bool, loading: impl FnOnce()) -> bool {
    let result = match CHIP.lock().unwrap().as_mut() {
        Some(chip) if on => chip.start(loading),
        Some(chip) => chip.stop(),
        None => Err("no chip".into()),
    };
    let ok = result.map_err(|e| say!("bluetooth: {}: {e}", if on { "start" } else { "stop" })).is_ok();
    if ok {
        let mut st = fw().state.lock().unwrap();
        (st.bluetooth, st.info.bluetooth) = (Some(on), on);
    }
    ok
}

/// Runs `work` with the chip, one at a time: `busy` is the answer to who presses meanwhile.
fn with_chip(st: &mut Shared, busy: &'static str, work: impl FnOnce() + Send + 'static) {
    st.bluetooth_busy = Some(busy);
    std::thread::spawn(move || {
        work();
        fw().state.lock().unwrap().bluetooth_busy = None;
    });
}

/// Takes the chip, which a reset leaves on, and brings it to what the settings say. Only a
/// failure gives a message: who always has Bluetooth on sees it on the status line.
fn set_up_bluetooth() {
    let mut st = fw().state.lock().unwrap();
    st.bluetooth = Some(false);
    let on = st.settings.bluetooth && !st.settings.airplane;
    with_chip(&mut st, if on { "bluetooth starting" } else { "bluetooth busy" }, move || {
        match Chip::open() {
            Ok(chip) => *CHIP.lock().unwrap() = Some(chip),
            Err(e) => say!("bluetooth: {e}"),
        }
        if on && !switch_chip(true, || ()) {
            notice("bluetooth failed");
        }
    });
}

fn toggle_bluetooth() {
    let mut st = fw().state.lock().unwrap();
    let refused = match (st.bluetooth, st.bluetooth_busy) {
        (None, _) => Some("no bluetooth yet"),
        (_, Some(busy)) => Some(busy),
        _ if st.settings.airplane => Some("airplane mode is on"),
        _ => None,
    };
    if let Some(text) = refused {
        drop(st);
        return notice(text);
    }
    let on = st.bluetooth != Some(true);
    with_chip(&mut st, if on { "bluetooth starting" } else { "bluetooth stopping" }, move || {
        // Replaced as soon as the chip runs, or has failed.
        if !switch_chip(on, || message("bluetooth starting", now() + 60.0)) {
            return notice("bluetooth failed");
        }
        fw().state.lock().unwrap().settings.bluetooth = on;
        let text = if on { "bluetooth on" } else { "bluetooth off" };
        notice(text);
        save(settings::BLUETOOTH, |s| s.bluetooth, text);
    });
}

/// Stock's Bluetooth setting stays as it is, so Bluetooth returns with airplane mode off.
fn toggle_airplane() {
    let mut st = fw().state.lock().unwrap();
    if let Some(busy) = st.bluetooth_busy {
        drop(st);
        return notice(busy);
    }
    let on = !st.settings.airplane;
    let chip_on = st.bluetooth == Some(true);
    let restart = !on && st.bluetooth.is_some() && st.settings.bluetooth;
    with_chip(&mut st, if restart { "bluetooth starting" } else { "airplane mode busy" }, move || {
        if on && chip_on && !switch_chip(false, || ()) {
            return notice("airplane mode failed");
        }
        fw().state.lock().unwrap().settings.airplane = on;
        let text = if on { "airplane mode on" } else { "airplane mode off" };
        notice(text);
        let shown_until = now() + 3.0;
        save(settings::AIRPLANE, |s| s.airplane, text);
        if !restart {
            return;
        }
        if !switch_chip(true, || ()) {
            return notice("bluetooth failed");
        }
        // After the message about airplane mode, and without keeping the chip busy.
        std::thread::spawn(move || {
            msleep(((shown_until - now()).max(0.0) * 1000.0) as u64);
            if fw().state.lock().unwrap().bluetooth == Some(true) {
                notice("bluetooth on");
            }
        });
    });
}

/// Before a reboot or power-off.
fn finish_up() {
    bluetooth::cut_power();
    if !partition::close(std::time::Duration::from_secs(5)) {
        say("a partition is still in use after 5 s");
    }
    msleep(100); // for the chip to lose its power
}

fn handle_output(r: &[u8]) {
    let n = cells();
    match r {
        [REP_CELLS, _, offset, count, data @ ..] => {
            let offset = *offset as usize;
            if offset >= n {
                return;
            }
            let count = (*count as usize).min(n - offset).min(data.len());
            let mut st = fw().state.lock().unwrap();
            st.host_alive = true;
            if !std::mem::replace(&mut st.host_wrote, true) {
                st.cellbuf = [0; 40];
            }
            st.cellbuf[offset..offset + count].copy_from_slice(&data[..count]);
            let cellbuf = st.cellbuf;
            let new = st.host_output.is_new(&cellbuf);
            if st.host_view() {
                if new {
                    st.activity();
                }
                st.refresh();
            }
        }
        [REP_KEEP_AWAKE, ..] | [] => {}
        [id, ..] => say!("ignored output report {id} ({} bytes)", r.len()),
    }
}

fn put(dir: &str, name: &str, value: &str) -> Option<()> {
    let path = format!("{dir}/{name}");
    dumbfw::write_file(&path, value).map_err(|e| say!("cannot write {path}: {e}")).ok()
}

fn setup_gadget(m: &Model) -> Option<File> {
    for dir in ["", "/strings/0x409", "/configs/c.1", "/configs/c.1/strings/0x409", "/functions/ffs.hid"] {
        let _ = fs::create_dir(format!("{GADGET}{dir}"));
    }
    let strings = format!("{GADGET}/strings/0x409");
    put(GADGET, "idVendor", "0x1c71")?;
    put(GADGET, "idProduct", &format!("0x{:04x}", m.pid))?;
    put(GADGET, "bcdDevice", "0x0100")?;
    put(GADGET, "bcdUSB", "0x0200")?;
    put(&strings, "manufacturer", "Humanware")?;
    put(&strings, "product", m.product)?;
    put(&strings, "serialnumber", hid::SERIAL)?;
    put(&format!("{GADGET}/configs/c.1"), "MaxPower", "500")?;
    put(&format!("{GADGET}/configs/c.1/strings/0x409"), "configuration", "HID")?;
    let link = format!("{GADGET}/configs/c.1/ffs.hid");
    if let Err(e) = std::os::unix::fs::symlink(format!("{GADGET}/functions/ffs.hid"), &link) {
        if e.kind() != std::io::ErrorKind::AlreadyExists {
            say!("cannot link function: {e}");
            return None;
        }
    }
    let _ = fs::create_dir(FFS);
    if let Err(e) = sys::mount("hid", FFS, "functionfs", 0, "") {
        if e.raw_os_error() != Some(libc::EBUSY) {
            say!("cannot mount functionfs: {e}");
            return None;
        }
    }
    let ep0 = OpenOptions::new().read(true).write(true).open(format!("{FFS}/ep0")).ok()?;
    let descs = hid::ffs_descriptors(fw().report_desc.len());
    let strs = hid::ffs_strings();
    if raw_write(&ep0, &descs).ok() != Some(descs.len()) || raw_write(&ep0, &strs).ok() != Some(strs.len()) {
        say!("FunctionFS descriptors rejected: {}", std::io::Error::last_os_error());
        return None;
    }
    let udc = fs::read_dir("/sys/class/udc")
        .ok()
        .and_then(|mut d| d.find_map(|e| e.ok()))
        .map(|e| e.file_name().to_string_lossy().into_owned());
    let Some(udc) = udc else {
        say("no USB device controller to bind");
        return None;
    };
    put(GADGET, "UDC", &udc)?;
    say!("gadget 1c71:{:04x} \"{}\" bound to {udc}", m.pid, m.product);
    Some(ep0)
}

fn handle_setup(ep0: &File, req: &[u8]) {
    let (kind, request) = (req[0], req[1]);
    let value = u16::from_le_bytes([req[2], req[3]]);
    let len = u16::from_le_bytes([req[6], req[7]]) as usize;
    let reply = |data: &[u8]| {
        if let Err(e) = raw_write(ep0, &data[..data.len().min(len)]) {
            say!("ep0 reply failed: {e}");
        }
    };
    match (kind, request) {
        (0x81, 0x06) if value >> 8 == 0x22 => return reply(&fw().report_desc), // GET_DESCRIPTOR(report)
        (0xa1, 0x01) => match value {
            // GET_REPORT
            0x0301 => return reply(&hid::caps_report(cells())),
            0x0104 => {
                let r = hid::keys_report(&fw().state.lock().unwrap().pressed);
                return reply(&r);
            }
            v => say!("GET_REPORT 0x{v:04x} not supported"),
        },
        (0x21, 0x09) if len <= 256 => {
            // SET_REPORT
            let mut buf = [0u8; 256];
            if let Ok(n) = raw_read(ep0, &mut buf[..len]) {
                handle_output(&buf[..n]);
            }
            return;
        }
        (0x21, 0x0a | 0x0b) => {
            // SET_IDLE, SET_PROTOCOL: acknowledge
            let _ = raw_read(ep0, &mut []);
            return;
        }
        _ => {}
    }
    // FunctionFS stalls when the data stage is driven the wrong way.
    if kind & 0x80 != 0 {
        let _ = raw_read(ep0, &mut []);
    } else {
        let _ = raw_write(ep0, &[]);
    }
}

fn open_ep(n: u32) -> Option<File> {
    OpenOptions::new().read(true).write(true).open(format!("{FFS}/ep{n}")).ok()
}

fn out_thread() {
    let ep = open_ep(2);
    let mut buf = [0u8; 64];
    loop {
        match ep.as_ref().map(|f| raw_read(f, &mut buf)) {
            Some(Ok(n)) if n > 0 => handle_output(&buf[..n]),
            _ => msleep(100), // endpoint not enabled: host not configured yet
        }
    }
}

/// Sends the latest key state whenever it changes. Writes block until the host
/// polls, so they live here and not in the main loop.
fn in_thread() {
    let ep = open_ep(1);
    loop {
        let r = {
            let mut st = fw().keys_changed.wait_while(fw().state.lock().unwrap(), |s| !s.keys_dirty).unwrap();
            st.keys_dirty = false;
            hid::keys_report(&st.pressed)
        };
        if ep.as_ref().and_then(|f| raw_write(f, &r).ok()) == Some(r.len()) {
            fw().state.lock().unwrap().host_alive = true;
        } else {
            msleep(100);
            fw().state.lock().unwrap().keys_dirty = true; // retry once the host is there
        }
    }
}

fn mark_keys_dirty() {
    fw().state.lock().unwrap().keys_dirty = true;
    fw().keys_changed.notify_one();
}

struct Keys {
    map: [u8; 128],
    scan_down: [bool; 128],
    sent: [bool; 128],  // the host knows it is down
    muted: [bool; 128], // pressed while the cells were off, or along with such a key
    reported: [bool; 128],
    woke_button: Option<u16>, // a button held since the cells were off
    home_down: bool,
    home_since: f64,
    airplane_since: Option<f64>, // both space bars were down along with Home, until its next press
    airplane_done: bool,         // a key of that chord was released
    view_changed: bool, // the main loop updates the cells
}

impl Keys {
    fn set_view(&mut self, connected: bool, on_status: bool) {
        let mut st = fw().state.lock().unwrap();
        st.set_view(connected, on_status);
        if !st.host_view() {
            self.sent = [false; 128];
        }
        self.view_changed = true;
        fw().keys_changed.notify_one();
        say!("view: {}", if st.host_view() { "host" } else { "status" });
    }

    /// Events were lost, perhaps releases: from here on all keys count as up.
    fn release_all(&mut self) {
        (self.scan_down, self.sent, self.muted, self.home_down) = ([false; 128], [false; 128], [false; 128], false);
        (self.airplane_since, self.airplane_done) = (None, true);
        let mut st = fw().state.lock().unwrap();
        (st.pressed, st.keys_dirty) = ([0; 256], true);
        fw().keys_changed.notify_one();
    }

    /// `time` is when it happened: a busy main loop may see it later.
    fn handle_scan(&mut self, raw: i32, time: f64) {
        let scan = (raw & 0x7f) as usize;
        let down = raw & 0x80 != 0;
        let code = self.map[scan];
        let asleep = down && {
            let mut st = fw().state.lock().unwrap();
            let asleep = st.sleep.asleep();
            self.view_changed |= st.activity();
            asleep
        };
        if self.scan_down[scan] == down {
            return;
        }
        self.scan_down[scan] = down;
        // With the cells off a key wakes them at most: the whole chord, until all its keys are up.
        let muted = if down { asleep || self.woke_button.is_some() || self.muted.contains(&true) } else { self.muted[scan] };
        self.muted[scan] = down && muted;
        if code == 0 {
            if !std::mem::replace(&mut self.reported[scan], true) {
                say!("unmapped scan code {scan}");
            }
            return;
        }
        if code == HOME_CODE && down {
            self.airplane_since = None;
        }
        // Home with both space bars, pressed shortly, switches airplane mode. Home then does nothing else.
        if code == HOME_CODE || code == SPACE_CODE {
            let spaces = (0..128).filter(|&s| self.map[s] == SPACE_CODE && self.scan_down[s]).count();
            if down && !muted && spaces == 2 && (code == HOME_CODE || self.home_down) {
                self.airplane_since = Some(time);
                self.airplane_done = false;
            } else if !down && !std::mem::replace(&mut self.airplane_done, true) && self.airplane_since.is_some_and(|t| time - t < 1.0) {
                toggle_airplane();
            }
        }
        if code == HOME_CODE {
            // Longer is an exit that was called off.
            if !down && !muted && self.airplane_since.is_none() && time - self.home_since < 1.0 {
                let (connected, on_status) = {
                    let st = fw().state.lock().unwrap();
                    (st.connected, st.on_status)
                };
                self.set_view(connected, connected && !on_status);
            }
            self.home_down = down;
            self.home_since = time;
            return;
        }
        if code == VOLUME_DOWN_CODE {
            if down {
                say!("button {}", sys::key_name(KEY_VOLUMEDOWN));
            }
            return;
        }
        if code == SPACE_CODE && down && self.home_down {
            return;
        }
        let mut st = fw().state.lock().unwrap();
        if down {
            if muted {
                return;
            }
            if !st.host_view() {
                if let Some(switch) = st.switch_at(code) {
                    drop(st);
                    return match switch {
                        Switch::Bluetooth => toggle_bluetooth(),
                        Switch::Keyboard => toggle_perkins(),
                    };
                }
                self.view_changed |= st.status_key(code);
                return;
            }
            if st.settings.blocks(code) {
                return;
            }
            self.sent[scan] = true;
        } else if !std::mem::take(&mut self.sent[scan]) {
            return; // the host never saw the press, or already saw it released
        }
        let held = &mut st.pressed[code as usize];
        let changed = if down {
            *held += 1;
            *held == 1
        } else {
            *held = held.saturating_sub(1);
            *held == 0
        };
        if changed {
            st.keys_dirty = true;
            fw().keys_changed.notify_one();
        }
    }
}

/// TUSB320 USB-C controller (I2C2, 0x60): register 9 bits 7:6 say which side we are.
fn tusb_attached(tusb: Option<&File>) -> i32 {
    tusb.and_then(|f| sys::i2c_read_byte(f, 9)).map_or(-1, |r| (r >> 6) as i32)
}

/// Charge in percent: the RT9428 fuel gauge works like a MAX17048, whole percent in the SOC register's high byte.
/// Scaled by 1.17 like stock's CapacityScaling, as stock stops charging at a raw 86%.
fn battery(gauge: Option<&File>) -> Option<u8> {
    gauge.and_then(|f| sys::i2c_read_byte(f, 4)).map(|raw| (raw as u32 * 117 / 100).min(100) as u8)
}

/// BQ25895 REG0B. CHRG_STAT: 0 not charging, 1 pre-charge, 2 fast charging, 3 done.
/// PG_STAT: whether there is external power.
fn charge_state(charger: Option<&File>) -> Option<(u8, bool)> {
    charger.and_then(|f| sys::i2c_read_byte(f, 0x0b)).map(|r| ((r >> 3) & 3, r & 4 != 0))
}

/// Plays a cue and waits for it, but no more than 3 s: a playback that never drains must not stall us.
fn play_and_wait(route: Option<sound::Route>, cue: sound::Cue) {
    let Some(r) = route else { return };
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        sound::play_now(r, cue);
        let _ = done.send(());
    });
    if finished.recv_timeout(std::time::Duration::from_secs(3)).is_err() {
        say!("sound: {cue:?} still playing after 3 s");
    }
}

fn power_off(why: &str, route: Option<sound::Route>) {
    announce(why);
    // Heard as soon as the hold counts, so the button can be let go.
    play_and_wait(route, sound::Cue::Disconnected);
    finish_up();
    let e = sys::power_off();
    say!("power off failed ({e}), rebooting instead");
    sys::reboot();
}

/// Installs or removes the eMMC boot, as asked by a file on the stick, which is deleted
/// once done so the next stick boot doesn't repeat it.
fn emmc_job(t: &str, model: &Model) {
    // shortcut: BI 40X only, until a tester's model has booted this way.
    if model.eeprom != "_HWBI40" {
        say!("emmc: {t} ignored: only tried on the BI 40X");
        announce("emmc: bi40x only");
        msleep(3000);
        return;
    }
    let install = t == emmc::ON_STICK_INSTALL;
    announce(if install { "emmc installing" } else { "emmc removing" });
    match if install { emmc::install(STICK) } else { emmc::uninstall() } {
        Ok(()) => {
            let _ = fs::remove_file(format!("{STICK}/{t}"));
            say!("emmc: {t} done");
            announce(if install { "emmc installed" } else { "emmc removed" });
        }
        Err(e) => {
            say!("emmc: {t} failed: {e}");
            announce("emmc failed");
        }
    }
    msleep(3000);
}

fn pick_model(forced: Option<&str>) -> &'static Model {
    let name = match forced {
        Some(f) => f.to_string(),
        None => dumbfw::run(&["/usr/sbin/bread-model"]).unwrap_or_else(|| {
            say("bread-model failed; choosing the model by cell count");
            String::new()
        }),
    };
    MODELS
        .iter()
        .find(|m| m.eeprom == name)
        .unwrap_or(&MODELS[if cells() == 40 { 0 } else { 1 }])
}

fn save_stick_log(path: &str, title: &str) {
    let _ = dumbfw::append_file(path, format!("\n==== dumbfw {title} ====\n").as_bytes());
    let _ = dumbfw::append_file(path, dumbfw::log_text().as_bytes());
    dumbfw::dump_kernel_log(path);
}

fn main() {
    let is_reader = std::process::id() == 1;
    dumbfw::log_to("dumbfw", !is_reader);
    dumbfw::install_panic_hook(bluetooth::cut_power);
    let args: Vec<String> = std::env::args().collect();
    let arg = |name: &str| args.windows(2).find(|w| w[0] == name).map(|w| w[1].clone());
    let mut keymap_path = arg("--keymap").unwrap_or_else(|| KEYMAP_BUILTIN.into());
    let forced_model = arg("--model");
    if is_reader {
        dumbfw::reader_init();
    }
    dumbfw::read_cells();
    let display = OpenOptions::new().write(true).open("/dev/brailledisplay").ok();

    // All stick I/O happens before the gadget is bound, so nothing on the USB side
    // changes while the stick is mounted. The boot-time tests saw the stick mounted
    // 1.9-4.3 s after init starts.
    let mut have_stick = false;
    let from_emmc = is_reader && emmc::booted_from_emmc(&fs::read_to_string("/proc/cmdline").unwrap_or_default());
    if from_emmc {
        // shortcut: from eMMC the built-in key map is used; a stick's map would need copying at install.
        say("booted from eMMC: no stick wait");
    } else if is_reader {
        for _ in 0..300 {
            have_stick = dumbfw::mount_stick();
            if have_stick {
                break;
            }
            msleep(50);
        }
        let stick_map = format!("{STICK}/dumbfw-keymap.txt");
        if !have_stick {
            say("no stick with the leaven marker: built-in key map, no log saved");
        } else if Path::new(&stick_map).exists() {
            keymap_path = stick_map;
        }
    }
    let mut keys = Keys {
        map: [0; 128],
        scan_down: [false; 128],
        sent: [false; 128],
        muted: [false; 128],
        reported: [false; 128],
        woke_button: None,
        home_down: false,
        home_since: 0.0,
        airplane_since: None,
        airplane_done: true,
        view_changed: false,
    };
    match fs::read_to_string(&keymap_path) {
        Ok(text) => {
            let (map, n) = hid::parse_keymap(&text);
            keys.map = map;
            say!("keymap {keymap_path}: {n} keys");
        }
        Err(_) => say!("no keymap at {keymap_path}: keys are not reported"),
    }
    let settings = if is_reader { settings::load() } else { Settings::default() };
    // --sleep SECONDS is for the VM test, which can't wait for minutes.
    let sleep_after = arg("--sleep").and_then(|s| s.parse().ok()).unwrap_or(settings.sleep_minutes as f64 * 60.0);
    let shared = Shared::new(settings, (sleep_after > 0.0).then_some(sleep_after));
    let _ = FW.set(Fw { state: Mutex::new(shared), keys_changed: Condvar::new(), display, report_desc: hid::report_descriptor(cells()) });
    let model = pick_model(forced_model.as_deref());
    fw().state.lock().unwrap().info.model = model.short;
    // Without a known Home key, leaven's own mapping of dot 8 (Enter on QWERTY models) is the way
    // back to stock. The built-in key map is only right for the BI 40X.
    let home_known = keys.map.contains(&HOME_CODE) && (keymap_path != KEYMAP_BUILTIN || model.eeprom == "_HWBI40");
    if !home_known {
        say("no key map with Home for this model: hold dot 8 or Enter for 5 s to leave");
    }
    let route = sound::route(model.eeprom);
    // Played before the stick log is saved, so its mixer and playback results land in it.
    play_and_wait(route, sound::Cue::Ready);
    let mut buttons = dumbfw::open_input(dumbfw::BUTTONS_NAME);
    say(if buttons.is_some() { "buttons opened" } else { "no buttons device yet" });
    if have_stick {
        if let Some(t) = emmc::trigger(STICK) {
            emmc_job(t, model);
        }
        save_stick_log(&format!("{STICK}/dumbfw-log.txt"), "boot");
        sys::umount(STICK);
        sys::sync();
    }

    let Some(ep0) = setup_gadget(model) else {
        announce("err usb");
        dumbfw::stop_here();
    };
    std::thread::spawn(out_thread);
    std::thread::spawn(in_thread);
    let tusb = if is_reader { sys::i2c_open("i2c@f801c000", 0x60) } else { None };
    let gauge = if is_reader { sys::i2c_open("i2c@f0014000", 0x36) } else { None };
    let (mut last_battery, mut empty_since) = (None, None);
    let charger = if is_reader { sys::i2c_open("i2c@f0014000", 0x6a) } else { None };
    // Stock's PowerManager.xml for the BI 40X: charging is enabled by PA2 low. Unset, the
    // pin's reset pull-up keeps the charger off. Other models have no such entry.
    let charge_off_pin = if is_reader && model.eeprom == "_HWBI40" { sys::GpioOut::request("fffff200.gpio", 2, true) } else { None };
    if is_reader && model.eeprom == "_HWBI40" && charge_off_pin.is_none() {
        say("cannot drive PA2: the battery won't charge");
    }
    let (mut charge_on, mut last_charge_state, mut last_power) = (false, None, None);
    let beeper = route.map(sound::start);
    fw().state.lock().unwrap().message = None;
    say("ready");
    // Other models have another chip, or other pins.
    if is_reader && model.eeprom == "_HWBI40" {
        set_up_bluetooth();
    }
    if have_stick {
        notice("log saved");
    }

    let mut keypad: Option<File> = None;
    let mut log_saved = have_stick;
    // BRLTTY resets the device right after finding it, so beep only once the USB
    // state has held for half a second.
    let (mut usb_up, mut beeped_up, mut usb_changed) = (false, false, 0.0);
    let mut last_attach = -2;
    let mut next_poll = 0.0;
    let (mut power_down, mut power_since) = (false, 0.0);
    let (mut confirm_down, mut confirm_since) = (false, 0.0);
    // Fed every loop pass: if the loop hangs, the reader resets (to stock) 15 s later.
    let mut watchdog = sys::open_watchdog();
    say(if watchdog.is_some() { "watchdog on" } else { "no watchdog" });
    let fd = |f: &Option<File>| f.as_ref().map_or(-1, |f| f.as_raw_fd());
    if from_emmc {
        std::thread::spawn(emmc::boot_succeeded);
    }
    loop {
        if let Some(w) = watchdog.as_mut() {
            let _ = w.write_all(b"\0");
        }
        let mut p = [
            libc::pollfd { fd: ep0.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: fd(&keypad), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: fd(&buttons), events: libc::POLLIN, revents: 0 },
        ];
        // Up to the next poll of the chips, so that the clock shows each second on time.
        let wait = ((next_poll - now()) * 1000.0).ceil().clamp(0.0, 250.0);
        unsafe { libc::poll(p.as_mut_ptr(), p.len() as libc::nfds_t, wait as libc::c_int) };
        if p[0].revents & libc::POLLIN != 0 {
            let mut buf = [0u8; 4 * 12]; // struct usb_functionfs_event: 8-byte setup, type, 3 pad
            let n = raw_read(&ep0, &mut buf).unwrap_or(0);
            for ev in buf[..n].chunks_exact(12) {
                match ev[8] {
                    4 => handle_setup(&ep0, &ev[..8]), // FUNCTIONFS_SETUP
                    2 => {
                        // FUNCTIONFS_ENABLE
                        say("usb connected");
                        if !fw().state.lock().unwrap().connected {
                            keys.set_view(true, false);
                        }
                        mark_keys_dirty(); // host sees the current state, even if empty
                        (usb_up, usb_changed) = (true, now());
                    }
                    3 => {
                        // FUNCTIONFS_DISABLE
                        say("usb disconnected");
                        (usb_up, usb_changed) = (false, now());
                    }
                    _ => {}
                }
            }
        }
        // Before the keypad: a button let go must not count as held along with a later key.
        if p[2].revents & (libc::POLLERR | libc::POLLHUP) != 0 {
            buttons = None;
        }
        if p[2].revents & libc::POLLIN != 0 {
            // shortcut: shown and logged only; volume is meant for switching hosts once Bluetooth exists.
            for ev in buttons.as_mut().map(|b| dumbfw::read_events(b).unwrap_or_default()).unwrap_or_default() {
                if ev.kind == EV_SYN && ev.code == SYN_DROPPED {
                    (power_down, keys.woke_button) = (false, None);
                }
                if ev.kind != EV_KEY {
                    continue;
                }
                if ev.value == 1 {
                    let mut st = fw().state.lock().unwrap();
                    if st.sleep.asleep() {
                        keys.woke_button = Some(ev.code);
                    }
                    keys.view_changed |= if ev.code == KEY_POWER { st.wake() } else { st.activity() };
                    drop(st);
                    say!("button {}", sys::key_name(ev.code));
                }
                let woke = keys.woke_button == Some(ev.code);
                if woke && ev.value == 0 {
                    keys.woke_button = None;
                }
                if ev.code == KEY_POWER {
                    // Longer is a power-off that was called off.
                    if ev.value == 0 && power_down && !woke && ev.time - power_since < 1.0 {
                        let mut st = fw().state.lock().unwrap();
                        if st.sleep.turn_off() {
                            st.cells_off();
                        }
                    }
                    power_down = ev.value != 0;
                    power_since = ev.time;
                }
            }
        }
        if p[1].revents & (libc::POLLERR | libc::POLLHUP) != 0 {
            keypad = None;
        }
        if p[1].revents & libc::POLLIN != 0 {
            for ev in keypad.as_mut().map(|k| dumbfw::read_events(k).unwrap_or_default()).unwrap_or_default() {
                match (ev.kind, ev.code) {
                    (EV_MSC, MSC_SCAN) => keys.handle_scan(ev.value, ev.time),
                    (EV_KEY, KEY_BRL_DOT8 | KEY_ENTER) => (confirm_down, confirm_since) = (ev.value != 0, ev.time),
                    (EV_SYN, SYN_DROPPED) => {
                        say("keypad events lost");
                        keys.release_all();
                        confirm_down = false;
                    }
                    _ => {}
                }
            }
        }
        {
            let mut st = fw().state.lock().unwrap();
            if st.message.as_ref().is_some_and(|m| now() >= m.1) {
                st.message = None;
                st.refresh();
            }
            if st.sleep.due(now()) {
                st.cells_off();
            }
        }
        let connected = fw().state.lock().unwrap().connected;
        if connected && !usb_up && now() - usb_changed >= 0.5 {
            keys.set_view(false, false);
        }
        if usb_up != beeped_up && now() - usb_changed >= 0.5 {
            beeped_up = usb_up;
            if let Some(b) = &beeper {
                let _ = b.send(if usb_up { sound::Cue::Connected } else { sound::Cue::Disconnected });
            }
        }
        // Exit: hold Home for 2 s to reboot to stock, as Home returns to the stock menu.
        let held = (keys.home_down && keys.airplane_since.is_none() && now() - keys.home_since >= 2.0)
            || (!home_known && confirm_down && now() - confirm_since >= 5.0);
        if is_reader && power_down && now() - power_since >= 3.0 {
            power_off("power off", route);
        }
        // With no keypad and no buttons there is no way to leave, so go back to stock.
        let no_input = keypad.is_none() && buttons.is_none() && now() >= 20.0;
        if no_input && is_reader {
            say("no keypad or buttons 20 s after boot");
            announce("err no keys");
            msleep(3000);
        }
        if is_reader && (held || no_input) {
            announce("rebooting");
            finish_up();
            sys::sync();
            sys::reboot();
        }
        // On every pass, to notice a quick change of cables.
        if is_reader {
            let a = tusb_attached(tusb.as_ref());
            if a != last_attach {
                say!("TUSB320 attached state {a} (0 none, 1 we are host, 2 we are device)");
                // The UDC has no VBUS line in our DT, so it never sees the cable go:
                // the USB-C controller reporting nothing attached is our disconnect.
                // The cable is gone, so no settling time: beep now.
                if a == 0 && usb_up {
                    (usb_up, usb_changed) = (false, 0.0);
                    keys.set_view(false, false);
                }
                last_attach = a;
            }
            // The PC never left: no new connection follows, but it still takes or sends reports.
            let alive = {
                let st = fw().state.lock().unwrap();
                !st.connected && st.host_alive
            };
            if a == 2 && alive {
                say("usb still connected");
                keys.set_view(true, false);
                mark_keys_dirty();
                (usb_up, usb_changed) = (true, now());
            }
        }
        // At each new second, and at once when another view or line is to be shown.
        if now() < next_poll && !std::mem::take(&mut keys.view_changed) {
            continue;
        }
        keys.view_changed = false;
        next_poll = now() + clock::until_next_second();
        if keypad.is_none() {
            keypad = dumbfw::open_input(dumbfw::KEYPAD_NAME);
            if keypad.is_some() {
                say("keypad opened");
                keys.release_all();
                confirm_down = false;
            }
        }
        if buttons.is_none() {
            buttons = dumbfw::open_input(dumbfw::BUTTONS_NAME);
            if buttons.is_some() {
                say("buttons opened");
                (power_down, keys.woke_button) = (false, None);
            }
        }
        let charge = battery(gauge.as_ref());
        if let Some(b) = charge {
            if last_battery != Some(b) {
                say!("battery {b}%");
                last_battery = Some(b);
            }
            // Stop cleanly before the battery's own protection cuts power; not while a cable may be charging it.
            empty_since = if b <= 2 && last_attach == 0 { empty_since.or(Some(now())) } else { None };
            if empty_since.is_some_and(|t| now() - t >= 10.0) {
                power_off("battery empty", route);
            }
            // Like stock, stop at 100%; start again below 95% so it doesn't cycle at the top.
            if let Some(pin) = &charge_off_pin {
                let want = if b >= 100 { false } else if b < 95 { true } else { charge_on };
                if want != charge_on && pin.set(!want) {
                    charge_on = want;
                    say!("charging {} at {b}%", if want { "enabled" } else { "disabled" });
                }
            }
        }
        let charger_now = charge_state(charger.as_ref());
        // Plugging in or unplugging a charger wakes the cells; an unreadable chip doesn't.
        if let Some((_, power)) = charger_now {
            if last_power.replace(power).is_some_and(|p| p != power) {
                say!("external power {}", if power { "on" } else { "off" });
                fw().state.lock().unwrap().activity();
            }
        }
        let cs = charger_now.map(|c| c.0);
        if cs != last_charge_state {
            const TEXT: [&str; 4] = ["not charging", "pre-charge", "fast charging", "charge done"];
            say!("charger: {}", cs.map_or("unreadable", |c| TEXT[c as usize]));
            last_charge_state = cs;
        }
        {
            let mut st = fw().state.lock().unwrap();
            st.info.link = match (st.connected, last_attach) {
                (true, _) => Link::Usb,
                (false, 1) if !dumbfw::any_usb_disk() => Link::WrongRole, // right for a stick
                _ => Link::None,
            };
            st.info.battery = charge;
            st.info.charging = matches!(cs, Some(1 | 2));
            st.info.clock = st.settings.utc_offset.and_then(clock::local);
            st.refresh();
        }
        // A stick plugged in later gets the whole session's log, so what happened
        // while a PC was connected can be read too.
        if is_reader {
            if !dumbfw::any_usb_disk() {
                log_saved = false;
            } else if !log_saved && dumbfw::mount_stick() {
                save_stick_log(&format!("{STICK}/dumbfw-log.txt"), "session");
                sys::umount(STICK);
                sys::sync();
                log_saved = true;
                notice("log saved");
            }
        }
    }
}
