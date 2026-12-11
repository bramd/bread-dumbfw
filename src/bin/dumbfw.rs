// SPDX-License-Identifier: MIT
//! Dumb firmware: makes the reader a USB and Bluetooth HID braille display speaking HumanWare's
//! HID protocol, as BRLTTY's "hw" driver and NVDA's brailliantB driver expect it.
//!
//! The HID function is implemented in userspace on FunctionFS, not with the kernel's
//! f_hid: both drivers send cells with a SET_REPORT control request and require an
//! OUT endpoint too, and f_hid (6.6) stalls SET_REPORT when an OUT endpoint exists.
//! FunctionFS also lets us answer GET_REPORT for the capabilities report.
//!
//! As PID 1 on the reader it also does the init duties (see reader_init). Run as a
//! normal program (the QEMU test), it only bridges the gadget.

use dumbfw::hid::{self, Protocol, REP_CELLS, REP_KEEP_AWAKE, REP_STANDARD};
use dumbfw::sys::{self, raw_read, raw_write, EV_KEY, EV_MSC, EV_SYN, KEY_BRL_DOT8, KEY_ENTER, KEY_OK, KEY_POWER, KEY_VOLUMEDOWN, KEY_VOLUMEUP, MSC_SCAN, SYN_DROPPED};
use dumbfw::bluetooth::{self, Chip};
use dumbfw::usbc;
use dumbfw::bthid::{self, Service, Wanted};
use dumbfw::hosts::{self, Hosts, LinkKey, Target};
use dumbfw::settings::{self, Settings};
use dumbfw::sleep::Sleep;
use dumbfw::status::{self, Info, Link, Switch};
use dumbfw::{cells, clock, emmc, msleep, now, partition, say, say_seldom, sound, STICK};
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
/// The Mantis Q40's OK button as a keypad scan no keypad sends, so it can be Home.
const OK_SCAN: usize = 127;
/// Not a HumanWare key either: the BI 40X has volume down on the keypad, not on a GPIO.
const VOLUME_DOWN_CODE: u8 = 254;
/// HumanWare's Space. Both space bars have it.
const SPACE_CODE: u8 = 10;
/// HumanWare codes of command keys 1 to 6. With Home they choose the slot, or USB.
const COMMAND_KEYS: std::ops::RangeInclusive<u8> = 11..=16;
/// Keys that go down within this many seconds before Home belong to its chord.
const CHORD: f64 = 1.0;
/// Home with a command key, held this long, pairs instead.
const PAIRING_HOLD: f64 = 3.0;
/// How long a slot's name and similar notices show.
const NOTICE: f64 = 3.0;
/// This long after starting, a PC that was there all along doesn't take over from the
/// remembered slot.
const STARTING: f64 = 10.0;

/// HumanWare codes: previous, left, right, next.
const THUMB_KEYS: std::ops::RangeInclusive<u8> = 17..=20;
/// HumanWare codes of the routing keys, from the left.
const ROUTING_KEYS: std::ops::RangeInclusive<u8> = 80..=119;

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
    pressed: [u8; 256], // for the active host: scans held, by HumanWare code (two space bars share 10)
    keys_dirty: bool,   // there is a report to send over USB
    key_reports: Vec<(String, Vec<u8>)>, // to send over Bluetooth, with the device's address
    last_key_report: Option<(String, Vec<u8>)>, // the last of those
    holding: Option<String>,             // the Bluetooth device that knows of a key held down
    presses: u32,
    cue: Option<sound::Cue>, // for the main loop to play
    hosts: Hosts,       // USB is connected once a host has configured us, short drops ignored
    hosts_due: Option<f64>, // when to save the slots and which one is active
    hosts_on_disk: Option<String>, // as read at boot or last saved: the same again isn't written; None when unknown
    hosts_unsaved: bool,    // until the file is being written
    hosts_failures: u32,    // saves that failed in a row: only the first one shows
    hosts_unreadable: bool, // the file was there at boot but couldn't be read: never saved over
    on_status: bool,    // Home: the status line, though connected
    line: usize,        // of the status lines
    message: Option<(String, f64)>, // over everything else, until then
    shown: Option<[u8; 40]>,        // on the cells now
    display_failed: bool,           // the last write
    display_retry: (f64, f64),      // after a failed write: when to try again, and the wait after that
    host_alive: bool,               // on USB: took or sent a report since the last disconnect
    wrong_role: bool,               // of the USB-C port
    info: Info,
    settings: Settings,
    bluetooth: Option<bool>, // whether the chip is on; None without one we know
    bluetooth_busy: Option<&'static str>, // what a thread is doing with the chip
    sleep: Sleep,
}

impl Shared {
    fn new(settings: Settings, sleep_after: Option<f64>) -> Shared {
        Shared {
            pressed: [0; 256],
            keys_dirty: false,
            key_reports: Vec::new(),
            last_key_report: None,
            holding: None,
            presses: 0,
            cue: None,
            hosts: Hosts::default(),
            hosts_due: None,
            hosts_on_disk: Some(Hosts::default().to_text()),
            hosts_unsaved: false,
            hosts_failures: 0,
            hosts_unreadable: false,
            on_status: false,
            line: 0,
            message: None,
            shown: None,
            display_failed: false,
            display_retry: (0.0, 1.0),
            host_alive: false,
            wrong_role: false,
            info: Info { perkins_off: settings.disable_perkins, ..Info::default() },
            settings,
            bluetooth: None,
            bluetooth_busy: None,
            sleep: Sleep::new(sleep_after, now()),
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
        self.hosts.connected(self.hosts.active()) && !self.on_status
    }

    /// Another view: the active host's, or the status, which always starts at its first line.
    /// Every host sees all keys released: what is pressed on the status stays here.
    fn show(&mut self, on_status: bool) {
        self.activity();
        (self.on_status, self.line, self.message) = (on_status, 0, None);
        self.pressed = [0; 256];
        self.send_usb_keys();
        self.send_bluetooth_keys();
        say!("view: {} {}", self.hosts.active().name(), if self.host_view() { "host" } else { "status" });
    }

    /// The PC on USB gets the keys again.
    fn send_usb_keys(&mut self) {
        self.keys_dirty = true;
        fw().keys_changed.notify_one();
    }

    /// For the device that has the keys now, or the one that still thinks a key is down.
    fn send_bluetooth_keys(&mut self) {
        let to = if self.pressed == [0; 256] {
            self.holding.take()
        } else {
            self.holding = self.hosts.active_address().map(String::from);
            self.holding.clone()
        };
        if let Some(address) = to {
            let report = hid::keys_in(self.protocol_of(&address), &self.pressed, cells());
            // A key that isn't in the report changes nothing for the host: the same report
            // again isn't sent, as a host might take it for a new press.
            let entry = (address, report);
            if self.last_key_report.as_ref() == Some(&entry) {
                return;
            }
            self.last_key_report = Some(entry.clone());
            self.key_reports.push(entry);
            bthid::wake();
        }
    }

    /// The protocol a device's keys go out in: the one it used last, in any of its slots;
    /// HumanWare's until it used one.
    fn protocol_of(&self, address: &str) -> Protocol {
        self.hosts.slots_of(address).into_iter().find_map(|slot| self.hosts.protocol(slot)).unwrap_or(Protocol::HumanWare)
    }

    /// The keys report for the PC on USB, as it may know them, in its protocol.
    fn usb_keys_report(&self) -> Vec<u8> {
        hid::keys_in(self.hosts.protocol(Target::Usb).unwrap_or(Protocol::HumanWare), &self.usb_keys(), cells())
    }

    /// The keys as the PC on USB may know them.
    fn usb_keys(&self) -> [u8; 256] {
        if self.hosts.active() == Target::Usb { self.pressed } else { [0; 256] }
    }

    /// Why the Bluetooth chip can't be used now.
    fn no_bluetooth(&self) -> Option<&'static str> {
        match (self.bluetooth, self.bluetooth_busy) {
            (None, _) => Some("no bluetooth yet"),
            (_, Some(busy)) => Some(busy),
            _ if self.settings.airplane => Some("airplane mode is on"),
            _ => None,
        }
    }

    /// Soon, so that going past a few slots writes once. Without Bluetooth there is no choice.
    fn save_hosts(&mut self) {
        self.save_hosts_after(2.0);
    }

    fn save_hosts_after(&mut self, wait: f64) {
        if self.bluetooth.is_some() && !self.hosts_unreadable {
            (self.hosts_due, self.hosts_unsaved) = (Some(now() + wait), true);
        }
    }

    /// Returns whether that ended anything.
    fn stop_pairing(&mut self) -> bool {
        let stopped = self.hosts.stop_pairing();
        if stopped {
            self.notice("pairing stopped");
        }
        stopped
    }

    /// Shown over everything else for 3 s.
    fn notice(&mut self, text: &str) {
        self.message(text, now() + 3.0);
    }

    fn message(&mut self, text: &str, until: f64) {
        self.put_message(text, until);
        say!("shown: {text}");
    }

    fn put_message(&mut self, text: &str, until: f64) {
        self.activity();
        self.message = Some((text.into(), until));
        self.refresh();
    }

    /// The connection in use and its device. The log doesn't get names of devices.
    fn connection_notice(&mut self) {
        let target = self.hosts.active().name();
        let text = self.hosts.device_name().map_or(target.into(), |device| format!("{target}: {device}"));
        self.put_message(&text, now() + NOTICE);
        say!("shown: {target} and its device");
    }

    /// Only the device; nothing for USB.
    fn device_notice(&mut self) {
        if let Some(device) = self.hosts.device_name().map(String::from) {
            self.put_message(&device, now() + 3.0);
            say!("shown: the device of {}", self.hosts.active().name());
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
        self.info.link = match self.hosts.active() {
            slot @ Target::Slot(_) => Link::Slot(slot.name()),
            Target::Usb if self.hosts.connected(Target::Usb) => Link::Usb,
            Target::Usb if self.wrong_role => Link::WrongRole,
            Target::Usb => Link::None,
        };
        self.info.bluetooth = self.hosts.bluetooth(self.bluetooth == Some(true));
        let cells = match &self.message {
            Some((text, _)) => dumbfw::text_cells(text),
            None if self.host_view() => self.hosts.cells(),
            None => dumbfw::text_cells(&self.info.line(self.line, cells())),
        };
        if self.shown == Some(cells) || (self.display_failed && now() < self.display_retry.0) {
            return;
        }
        self.shown = Some(cells);
        if let Some(mut d) = fw().display.as_ref() {
            match d.write_all(&cells[..dumbfw::cells()]) {
                Ok(()) => (self.display_failed, self.display_retry.1) = (false, 1.0),
                // The driver switches the cells off then. Logged once, and tried again after
                // 1, 2, 4 s and so on up to 30: a driver that refuses all writes stays quiet.
                Err(e) => {
                    if !std::mem::replace(&mut self.display_failed, true) {
                        say!("display write failed: {e}");
                    }
                    self.shown = None;
                    let wait = self.display_retry.1;
                    self.display_retry = (now() + wait, (wait * 2.0).min(30.0));
                }
            }
        }
    }
}

struct Fw {
    state: Mutex<Shared>,
    keys_changed: Condvar,
    display: Option<File>,
    report_desc: Vec<u8>,
    product: &'static str,
}

static FW: OnceLock<Fw> = OnceLock::new();

fn fw() -> &'static Fw {
    FW.get().expect("firmware state")
}

fn notice(text: &str) {
    fw().state.lock().unwrap().notice(text);
}

/// Shown until something else replaces it: errors, installing, switching off.
fn announce(text: &str) {
    fw().state.lock().unwrap().wake();
    message(text, f64::INFINITY);
}

fn message(text: &str, until: f64) {
    fw().state.lock().unwrap().message(text, until);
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

const STARTING_TEXT: &str = "bluetooth starting";
static CHIP: Mutex<Option<Chip>> = Mutex::new(None);
static SERVICE: Mutex<Option<Service>> = Mutex::new(None);

/// Closes the connections properly, so that a PC knows at once.
fn stop_service() {
    if let Some(s) = SERVICE.lock().unwrap().take() {
        s.stop();
    }
}

/// Starts or stops the chip itself; returns whether that worked.
fn switch_chip(on: bool, loading: impl FnOnce()) -> bool {
    stop_service();
    let mut chip = CHIP.lock().unwrap();
    let result = match chip.as_mut() {
        Some(chip) if on => chip.start(loading),
        Some(chip) => chip.stop(),
        None => Err("no chip".into()),
    };
    let ok = result.map_err(|e| say!("bluetooth: {}: {e}", if on { "start" } else { "stop" })).is_ok();
    if ok {
        let mut st = fw().state.lock().unwrap();
        st.bluetooth = Some(on);
        if !on {
            st.hosts.radio_off();
        }
    }
    if let Some(number) = chip.as_ref().and_then(Chip::number).filter(|_| ok && on) {
        *SERVICE.lock().unwrap() = Some(Service::start(number, fw().product, &Bluetooth));
    }
    ok
}

/// Bluetooth on because the user wants that; returns whether it worked. The caller replaces
/// the message about starting, and saves the setting.
fn turn_on_bluetooth() -> bool {
    if !switch_chip(true, || message(STARTING_TEXT, now() + 60.0)) {
        notice("bluetooth failed");
        return false;
    }
    fw().state.lock().unwrap().settings.bluetooth = true;
    true
}

fn save_bluetooth_on() {
    save(settings::BLUETOOTH, |s| s.bluetooth, "bluetooth on");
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
    if let Some(text) = st.no_bluetooth() {
        return st.notice(text);
    }
    if st.bluetooth != Some(true) {
        return with_chip(&mut st, STARTING_TEXT, || {
            if turn_on_bluetooth() {
                notice("bluetooth on");
                save_bluetooth_on();
            }
        });
    }
    with_chip(&mut st, "bluetooth stopping", || {
        if !switch_chip(false, || ()) {
            return notice("bluetooth failed");
        }
        fw().state.lock().unwrap().settings.bluetooth = false;
        notice("bluetooth off");
        save(settings::BLUETOOTH, |s| s.bluetooth, "bluetooth off");
    });
}

// ---- Slots ----

/// What `bthid` asks and tells. It connects to the device in the active slot.
struct Bluetooth;

impl bthid::Reader for Bluetooth {
    fn wanted(&self) -> Wanted {
        let st = fw().state.lock().unwrap();
        Wanted {
            pairing: st.hosts.pairing(),
            keys: st.hosts.keys().to_vec(),
            connect: st.hosts.wanted_address(now()).map(String::from),
            presses: st.presses,
        }
    }

    fn reports(&self) -> Vec<(String, Vec<u8>)> {
        std::mem::take(&mut fw().state.lock().unwrap().key_reports)
    }

    fn report(&self, address: &str, kind: u8, id: u8) -> Option<Vec<u8>> {
        match (kind, id) {
            (3, hid::REP_CAPS) => Some(hid::caps_report(cells()).to_vec()),
            (1, hid::REP_KEYS | REP_STANDARD) => {
                let st = fw().state.lock().unwrap();
                let active = st.hosts.active_address() == Some(address);
                let protocol = Protocol::of(id).unwrap();
                Some(hid::keys_in(protocol, if active { &st.pressed } else { &[0; 256] }, cells()))
            }
            (3, REP_STANDARD) => Some(standard_feature()),
            _ => {
                say_seldom!("bluetooth: report {id} of kind {kind} not supported");
                None
            }
        }
    }

    fn output(&self, address: &str, feature: bool, report: &[u8]) {
        let slots = fw().state.lock().unwrap().hosts.slots_of(address);
        slots.into_iter().for_each(|slot| handle_output(slot, feature, report));
    }

    fn welcome(&self, address: &str) -> bool {
        fw().state.lock().unwrap().hosts.may_connect(address, now())
    }

    fn keep(&self, address: &str) -> u8 {
        fw().state.lock().unwrap().hosts.keep(address, now())
    }

    fn connected(&self, address: &str, connected: bool) {
        let mut st = fw().state.lock().unwrap();
        st.hosts.set_device_connected(address, connected, now());
        if st.holding.as_deref() == Some(address) {
            st.holding = None;
        }
        // A new link starts with nothing down: the next report goes, whatever the last was.
        if st.last_key_report.as_ref().is_some_and(|(a, _)| a == address) {
            st.last_key_report = None;
        }
        let taken_over = st.hosts.taken_over_by(address, now()).filter(|_| connected);
        if let Some(slot) = taken_over {
            st.hosts.select(slot);
            st.save_hosts();
        }
        if !st.hosts.slots_of(address).contains(&st.hosts.active()) {
            return;
        }
        st.cue = Some(if connected { sound::Cue::Connected } else { sound::Cue::Disconnected });
        // A message stays its 3 s, and the last one when the reader stops.
        let message = st.message.take();
        st.show(false);
        st.message = message;
        if taken_over.is_some() {
            st.connection_notice();
        }
        st.refresh();
    }

    fn paired(&self, address: &str, name: &str, key: LinkKey) -> bool {
        let mut st = fw().state.lock().unwrap();
        let wanted = st.hosts.paired(address, name, key);
        if wanted {
            st.save_hosts();
            let text = format!("paired: {}", st.hosts.device_name().unwrap_or_default());
            st.put_message(&text, now() + 3.0);
            say("shown: paired and the device");
        }
        wanted
    }

    fn named(&self, address: &str, name: &str) {
        let mut st = fw().state.lock().unwrap();
        if st.hosts.set_name(address, name) {
            st.save_hosts();
        }
    }

    fn unplugged(&self, address: &str) {
        let mut st = fw().state.lock().unwrap();
        st.hosts.remove_device(address);
        st.save_hosts();
        st.refresh();
    }

    fn failed(&self) {
        notice("bluetooth failed");
    }

    fn label(&self, address: &str) -> String {
        let slots = fw().state.lock().unwrap().hosts.slots_of(address);
        let names: Vec<_> = slots.into_iter().map(Target::name).collect();
        if names.is_empty() { "an unknown device".into() } else { names.join("+") }
    }
}

/// Goes to a slot or USB: its braille if it is connected, otherwise the status line. Only the
/// user switches Bluetooth on. `look_after`: seconds before looking for the slot's device.
fn select(target: Target, look_after: f64) {
    let mut st = fw().state.lock().unwrap();
    let slot = target != Target::Usb;
    if slot && st.bluetooth.is_none() {
        return st.notice("no bluetooth yet");
    }
    if st.hosts.active() != target {
        // Once settled: going past slots and back writes nothing.
        st.save_hosts_after(look_after + 2.0);
    }
    st.hosts.select_from(target, now() + look_after);
    st.show(false);
    let airplane = slot && st.settings.airplane;
    if airplane {
        st.notice("airplane mode is on");
    } else {
        st.connection_notice();
    }
}

/// Empties the slot and waits for a device to pair with it. Bluetooth must be on.
fn pair(slot: usize) {
    let mut st = fw().state.lock().unwrap();
    if let Some(text) = st.no_bluetooth() {
        return st.notice(text);
    }
    let start = move |st: &mut Shared| {
        say!("pairing {}", Target::Slot(slot).name());
        st.hosts.start_pairing(slot, now());
        st.show(false);
        st.save_hosts();
        st.notice("pairing");
    };
    if st.bluetooth == Some(true) {
        start(&mut st);
    } else {
        st.notice("bluetooth off");
    }
}

fn save_hosts() {
    let name = {
        let mut st = fw().state.lock().unwrap();
        if st.hosts_unreadable {
            return say("slots: not saved, the file couldn't be read at boot");
        }
        // Back where it was, as after going round with the volume keys: no write at all,
        // which would also replay the journal of a partition stock left unclean.
        if st.hosts_on_disk.as_ref() == Some(&st.hosts.to_text()) {
            (st.hosts_unsaved, st.hosts_failures) = (false, 0);
            return say("slots: unchanged");
        }
        st.hosts.active().name()
    };
    let mut written = String::new();
    let saved = hosts::save(settings::PART, || {
        let mut st = fw().state.lock().unwrap();
        st.hosts_unsaved = false;
        written = st.hosts.to_text();
        written.clone()
    });
    match saved {
        Ok(()) => {
            say!("slots: saved, {name} active");
            let mut st = fw().state.lock().unwrap();
            (st.hosts_on_disk, st.hosts_failures) = (Some(written), 0);
        }
        Err(e) => {
            // Again later, less and less often, and at the latest before a reboot or power-off.
            // Shown once: a message every time would cover the braille and keep the cells awake.
            let mut st = fw().state.lock().unwrap();
            // The new file may already be in place: the read-back or a sync failed after the rename.
            st.hosts_on_disk = None;
            st.hosts_failures += 1;
            let wait = 30.0 * f64::from(1u32 << st.hosts_failures.min(5).saturating_sub(1));
            say!("slots: not saved: {e}; again in {wait} s");
            if st.hosts_failures == 1 {
                st.notice(&format!("{name} unsaved"));
            }
            st.hosts_unsaved = true;
            st.hosts_due.get_or_insert(now() + wait);
        }
    }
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
/// The watchdog is fed between the steps: together they can take longer than its 15 s.
fn finish_up() {
    feed_watchdog();
    within(2, "disconnecting", || {
        stop_service();
        msleep(100);
    });
    bluetooth::cut_power();
    feed_watchdog();
    if fw().state.lock().unwrap().hosts_unsaved {
        within(5, "saving the slots", save_hosts);
    }
    feed_watchdog();
    if !partition::close(std::time::Duration::from_secs(5)) {
        say("a partition is still in use after 5 s");
    }
    feed_watchdog();
    msleep(100); // for the chip to lose its power
}

/// Fed every main loop pass: if the loop hangs, the reader resets (to stock) 15 s later.
static WATCHDOG: Mutex<Option<File>> = Mutex::new(None);

fn feed_watchdog() {
    if let Some(w) = WATCHDOG.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        let _ = w.write_all(b"\0");
    }
}

/// The host sent a report in a protocol. Its keys go out in that one from now on. Reading a
/// report doesn't count: a host may read all of them, whatever it speaks.
fn heard(from: Target, protocol: Protocol) {
    let changed = fw().state.lock().unwrap().hosts.heard(from, protocol);
    if changed {
        say!("{}: the host speaks {}", from.name(), protocol.name());
        // Keys that are down go again, in this protocol.
        let mut st = fw().state.lock().unwrap();
        if from == Target::Usb {
            st.send_usb_keys();
        } else {
            st.send_bluetooth_keys();
        }
    }
}

/// The standard protocol's feature report as a host may read it back: nothing known.
fn standard_feature() -> Vec<u8> {
    [&[REP_STANDARD][..], &[0; hid::IDENTIFIER_SIZE]].concat()
}

fn handle_output(from: Target, feature: bool, r: &[u8]) {
    if let Some(protocol) = r.first().copied().and_then(Protocol::of) {
        heard(from, protocol);
    }
    let n = cells();
    let cells = match (feature, r) {
        (false, [REP_CELLS, _, offset, count, data @ ..]) => {
            let offset = *offset as usize;
            if offset >= n {
                return;
            }
            let count = (*count as usize).min(n - offset).min(data.len());
            (offset, &data[..count])
        }
        (false, [REP_STANDARD, data @ ..]) => (0, &data[..data.len().min(n)]),
        (true, [REP_STANDARD, identifier @ ..]) => {
            // Only for the log: what the host does doesn't depend on which screen reader it is.
            return say!("{}: {}", from.name(), hid::screen_reader(identifier));
        }
        (_, [REP_KEEP_AWAKE, ..] | []) => return,
        (_, [id, ..]) => return say_seldom!("ignored {} report {id} ({} bytes)", if feature { "feature" } else { "output" }, r.len()),
    };
    let mut st = fw().state.lock().unwrap();
    st.host_alive |= from == Target::Usb;
    let new = st.hosts.write(from, cells.0, cells.1);
    if st.host_view() && st.hosts.active() == from {
        if new {
            st.activity();
        }
        st.refresh();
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
            0x0104 | 0x0120 => {
                let protocol = Protocol::of(value as u8).unwrap();
                let r = hid::keys_in(protocol, &fw().state.lock().unwrap().usb_keys(), cells());
                return reply(&r);
            }
            0x0320 => return reply(&standard_feature()),
            v => say_seldom!("GET_REPORT 0x{v:04x} not supported"),
        },
        // SET_REPORT of an output or feature report of ours; others stall.
        (0x21, 0x09) if len <= 256 && matches!(value >> 8, 2 | 3) && Protocol::of(value as u8).is_some() => {
            let mut buf = [0u8; 256];
            if let Ok(n) = raw_read(ep0, &mut buf[..len]) {
                handle_output(Target::Usb, value >> 8 == 3, &buf[..n]);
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
            Some(Ok(n)) if n > 0 => handle_output(Target::Usb, false, &buf[..n]),
            _ => msleep(100), // endpoint not enabled: host not configured yet
        }
    }
}

/// Sends the latest key state whenever it changes. Writes block until the host
/// polls, so they live here and not in the main loop.
fn in_thread() {
    let ep = open_ep(1);
    let mut last: Option<Vec<u8>> = None;
    loop {
        let r = {
            let mut st = fw().keys_changed.wait_while(fw().state.lock().unwrap(), |s| !s.keys_dirty).unwrap();
            st.keys_dirty = false;
            st.usb_keys_report()
        };
        // The same standard report again isn't sent, as over Bluetooth. HumanWare's goes as
        // always: it is how we notice the host is there.
        if r[0] == REP_STANDARD && last.as_ref() == Some(&r) {
            continue;
        }
        if ep.as_ref().and_then(|f| raw_write(f, &r).ok()) == Some(r.len()) {
            fw().state.lock().unwrap().host_alive = true;
            last = Some(r);
        } else {
            last = None;
            msleep(100);
            fw().state.lock().unwrap().keys_dirty = true; // retry once the host is there
        }
    }
}

fn mark_keys_dirty() {
    fw().state.lock().unwrap().send_usb_keys();
}

struct Keys {
    map: [u8; 128],
    scan_down: [bool; 128],
    down_since: [f64; 128],
    sent: [bool; 128],  // the host knows it is down
    muted: [bool; 128], // pressed while the cells were off, or along with such a key
    reported: [bool; 128],
    woke_button: Option<u16>, // a button held since the cells were off
    home_down: bool,
    home_since: f64,
    home_alone: bool,    // no other key since its last press: held, it is the exit
    home_used: bool,     // in a chord since its last press, so it does nothing by itself
    space_chord: Option<(bool, f64)>, // Home with a space bar: whether with both, and since when
    volume_down: bool, // held, and not with Home: it works when released
    bluetooth_chord: Option<f64>, // Home with volume down, since when: briefly switches, held pairs
    upgrade_chord: Option<f64>,   // Home with volume up, since when: held, upgrades from the stick
    slot_key: Option<(Target, f64)>, // the command key held along with Home, and since when
    view_changed: bool, // the main loop updates the cells
}

impl Keys {
    /// The main loop updates the cells, and no host knows of a key that is down: also when the
    /// view didn't change after all, as when a chord was refused.
    fn other_view(&mut self) {
        (self.sent, self.view_changed) = ([false; 128], true);
        let mut st = fw().state.lock().unwrap();
        if st.pressed != [0; 256] {
            st.pressed = [0; 256];
            st.send_usb_keys();
            st.send_bluetooth_keys();
        }
    }

    fn show(&mut self, on_status: bool) {
        fw().state.lock().unwrap().show(on_status);
        self.other_view();
    }

    fn select(&mut self, target: Target) {
        select(target, 0.0);
        self.other_view();
    }

    /// Looks for the device once the slot's name has gone, so passing a slot wakes nothing.
    fn volume(&mut self, up: bool) {
        let target = {
            let st = fw().state.lock().unwrap();
            // Without Bluetooth only USB is there.
            if st.bluetooth.is_none() { Target::Usb } else { st.hosts.step(up) }
        };
        select(target, NOTICE);
        self.other_view();
    }

    /// A PC came or left. It takes over from a slot without a connection.
    fn set_usb(&mut self, connected: bool, may_take_over: bool) {
        let (active, take_over) = {
            let mut st = fw().state.lock().unwrap();
            st.hosts.set_connected(Target::Usb, connected);
            st.host_alive &= connected;
            (st.hosts.active() == Target::Usb, connected && may_take_over && st.hosts.usb_may_take_over())
        };
        if take_over {
            self.select(Target::Usb);
        } else if active {
            self.show(false);
        }
    }

    /// A key of the chord was released, or it was held long enough to pair.
    fn slot_chord(&mut self, time: f64) {
        match self.slot_key.take() {
            Some((Target::Slot(slot), since)) if time - since >= PAIRING_HOLD => {
                pair(slot);
                self.other_view();
            }
            Some((target, _)) => self.select(target),
            None => {}
        }
    }

    /// Home or volume down was released: briefly together they switch Bluetooth, held they pair
    /// the active slot. On USB there is nothing to pair.
    fn bluetooth_chord_done(&mut self, time: f64) {
        match self.bluetooth_chord.take() {
            Some(since) if time - since >= PAIRING_HOLD => {
                let active = fw().state.lock().unwrap().hosts.active();
                if let Target::Slot(slot) = active {
                    pair(slot);
                    self.other_view();
                }
            }
            Some(_) => toggle_bluetooth(),
            None => {}
        }
    }

    /// Events were lost, perhaps releases: from here on all keys count as up.
    fn release_all(&mut self) {
        (self.scan_down, self.sent, self.muted, self.home_down) = ([false; 128], [false; 128], [false; 128], false);
        (self.space_chord, self.slot_key, self.volume_down, self.bluetooth_chord) = (None, None, false, None);
        let mut st = fw().state.lock().unwrap();
        st.pressed = [0; 256];
        st.send_usb_keys();
        st.send_bluetooth_keys();
    }

    /// `time` is when it happened: a busy main loop may see it later.
    fn handle_scan(&mut self, raw: i32, time: f64) {
        let scan = (raw & 0x7f) as usize;
        let down = raw & 0x80 != 0;
        let code = self.map[scan];
        let asleep = down && {
            let mut st = fw().state.lock().unwrap();
            let asleep = st.sleep.asleep();
            st.presses = st.presses.wrapping_add(1);
            self.view_changed |= st.activity();
            asleep
        };
        if self.scan_down[scan] == down {
            return;
        }
        self.scan_down[scan] = down;
        if down {
            self.down_since[scan] = time;
            self.home_alone = false;
        }
        // With the cells off a key wakes them at most, and while pairing it only stops that: the
        // whole chord, until all its keys are up.
        let stopped = down && fw().state.lock().unwrap().stop_pairing();
        let muted = if down { asleep || stopped || self.woke_button.is_some() || self.muted.contains(&true) } else { self.muted[scan] };
        self.muted[scan] = down && muted;
        if code == 0 {
            if !std::mem::replace(&mut self.reported[scan], true) {
                say!("unmapped scan code {scan}");
            }
            return;
        }
        if code == HOME_CODE && down {
            // Not a key that has been down for long: if it is stuck, there must still be an exit.
            let chord: Vec<usize> = (0..128).filter(|&s| s != scan && self.scan_down[s] && time - self.down_since[s] < CHORD).collect();
            (self.home_alone, self.home_used) = (chord.is_empty(), false);
            // Nobody presses two keys at exactly the same time, so a command key may come first.
            // The host has seen it then.
            let mut commands = chord.iter().map(|&s| self.map[s]).filter(|c| COMMAND_KEYS.contains(c));
            if let (Some(c), None, false) = (commands.next(), commands.next(), muted) {
                self.slot_key = Target::nth((c - COMMAND_KEYS.start()) as usize).map(|t| (t, time));
                self.home_used = true;
            }
            if !muted && self.volume_down && chord.iter().any(|&s| self.map[s] == VOLUME_DOWN_CODE) {
                (self.home_used, self.volume_down, self.bluetooth_chord) = (true, false, Some(time));
            }
        }
        // Home with one space bar, pressed shortly, switches the braille keyboard, with both
        // airplane mode. Home then does nothing else.
        if code == HOME_CODE || code == SPACE_CODE {
            let spaces = (0..128).filter(|&s| self.map[s] == SPACE_CODE && self.scan_down[s]).count();
            // One that was down before Home is the host's.
            if down && !muted && (spaces == 2 || code == SPACE_CODE) && (code == HOME_CODE || self.home_down) {
                (self.space_chord, self.home_used) = (Some((spaces == 2, time)), true);
            } else if !down {
                match self.space_chord.take() {
                    Some((both, since)) if time - since < 1.0 => if both { toggle_airplane() } else { toggle_perkins() },
                    _ => {}
                }
            }
        }
        // Home with a command key: a slot or USB.
        if COMMAND_KEYS.contains(&code) && down && self.home_down && !muted {
            self.home_used = true;
            let target = Target::nth((code - COMMAND_KEYS.start()) as usize);
            // Two of them are a mistake.
            self.slot_key = if self.slot_key.is_none() { target.map(|t| (t, time)) } else { None };
            return;
        }
        if !down && (code == HOME_CODE || COMMAND_KEYS.contains(&code)) {
            self.slot_chord(time);
        }
        if !down && (code == HOME_CODE || code == VOLUME_DOWN_CODE) {
            self.bluetooth_chord_done(time);
        }
        if code == HOME_CODE {
            // Longer is an exit that was called off.
            if !down && !muted && !self.home_used && time - self.home_since < 1.0 {
                let host_view = fw().state.lock().unwrap().host_view();
                self.show(host_view);
            }
            self.home_down = down;
            self.home_since = time;
            return;
        }
        if code == VOLUME_DOWN_CODE {
            if down {
                say!("button {}", sys::key_name(KEY_VOLUMEDOWN));
                // With Home, in either order, it switches Bluetooth.
                if !muted && self.home_down {
                    (self.home_used, self.bluetooth_chord) = (true, Some(time));
                } else {
                    self.volume_down = !muted;
                }
            } else if std::mem::take(&mut self.volume_down) {
                self.volume(false);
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
            // What is under a message can't be seen: a routing key only takes it away, and
            // other keys go nowhere while it is there.
            if st.message.as_ref().is_some_and(|m| now() < m.1) {
                if ROUTING_KEYS.contains(&code) {
                    st.message = None;
                    self.view_changed = true;
                }
                return;
            }
            if !st.host_view() {
                if let Some(switch) = st.switch_at(code) {
                    drop(st);
                    return match switch {
                        Switch::Connection => fw().state.lock().unwrap().device_notice(),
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
            if st.hosts.active() == Target::Usb { st.send_usb_keys() } else { st.send_bluetooth_keys() }
        }
    }
}

/// Whether a PC that connects takes over from a Bluetooth slot that isn't connected. One
/// that was plugged in at the start waits 10 s for the slot's device, but only if that can
/// come: Bluetooth is on. `cable_at_start` is unknown without the USB-C controller.
fn usb_takes_over(since_ready: f64, cable_at_start: Option<bool>) -> bool {
    let bluetooth = {
        let st = fw().state.lock().unwrap();
        st.settings.bluetooth && !st.settings.airplane
    };
    may_take_over(since_ready, cable_at_start, bluetooth)
}

fn may_take_over(since_ready: f64, cable_at_start: Option<bool>, bluetooth: bool) -> bool {
    !bluetooth || cable_at_start == Some(false) || since_ready >= STARTING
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
    if let Some(r) = route {
        within(3, "a sound", move || sound::play_now(r, cue));
    }
}

/// Runs `work` and waits for it, but no longer than that.
fn within(seconds: u64, what: &str, work: impl FnOnce() + Send + 'static) {
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        work();
        let _ = done.send(());
    });
    if finished.recv_timeout(std::time::Duration::from_secs(seconds)).is_err() {
        say!("{what} takes more than {seconds} s");
    }
}

fn power_off(why: &str, route: Option<sound::Route>) {
    announce(why);
    // Heard as soon as the hold counts, so the button can be let go.
    play_and_wait(route, sound::Cue::Disconnected);
    finish_up();
    feed_watchdog();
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
    match if install { emmc::install(STICK, &feed_watchdog) } else { emmc::uninstall() } {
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

/// Home with volume up, held: the image on the stick replaces the one on the eMMC (or is
/// installed there), the same way as `dumbfw-emmc-install`, and the reader turns off so
/// that the next power-on starts it.
fn upgrade(model: &Model, route: Option<sound::Route>) {
    say("emmc: upgrade asked");
    if model.eeprom != "_HWBI40" {
        return notice("emmc: bi40x only");
    }
    if !dumbfw::any_usb_disk() || !dumbfw::mount_stick() {
        return notice("no stick");
    }
    announce("checking");
    let result = emmc::check_image(STICK, &feed_watchdog).map_err(|e| (e, "no firmware")).and_then(|_| {
        announce("upgrading");
        emmc::install(STICK, &feed_watchdog).map_err(|e| (e, "upgrade failed"))
    });
    sys::umount(STICK);
    sys::sync();
    match result {
        Ok(()) => {
            say("emmc: upgraded");
            announce("upgraded: press power");
            for _ in 0..3 {
                feed_watchdog();
                msleep(1000);
            }
            power_off("upgraded: press power", route);
        }
        Err((e, shown)) => {
            say!("emmc: upgrade: {e}");
            notice(shown);
        }
    }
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
    // Every Bluetooth packet of the session, for Wireshark; a new one each time.
    let _ = dumbfw::linklog::write_trace(&format!("{STICK}/dumbfw-hci.btsnoop"));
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
        // The BI 40X's codec driver needs 0.4 s to start, so it is a module: loading it
        // here, in the background, means the kernel didn't wait for it before init.
        std::thread::spawn(sound::load_drivers);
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
        down_since: [0.0; 128],
        sent: [false; 128],
        muted: [false; 128],
        reported: [false; 128],
        woke_button: None,
        home_down: false,
        home_since: 0.0,
        home_alone: false,
        home_used: false,
        space_chord: None,
        volume_down: false,
        bluetooth_chord: None,
        upgrade_chord: None,
        slot_key: None,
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
    let model = pick_model(forced_model.as_deref());
    let _ = FW.set(Fw { state: Mutex::new(shared), keys_changed: Condvar::new(), display, report_desc: hid::report_descriptor(cells()), product: model.product });
    fw().state.lock().unwrap().info.model = model.short;
    // Without a known Home key, leaven's own mapping of dot 8 (Enter on QWERTY models) is the way
    // back to stock. The built-in key map is only right for the BI 40X.
    let home_known = keys.map.contains(&HOME_CODE) && (keymap_path != KEYMAP_BUILTIN || model.eeprom == "_HWBI40");
    if !home_known {
        say("no key map with Home for this model: hold dot 8 or Enter for 5 s to leave");
    }
    // The Mantis Q40's Home is the OK button (PE24, stock U-Boot's gpioQT40HomeButton), not a
    // keypad key. Untested there, so the dot 8 or Enter hold above stays as well.
    let ok_is_home = model.short == "Mantis Q40";
    if ok_is_home {
        keys.map[OK_SCAN] = HOME_CODE;
    }
    let route = sound::route(model.eeprom);
    // In the background: USB doesn't wait for it. No sound at start-up, only for connections.
    let beeper = route.map(sound::start);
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
    fw().state.lock().unwrap().message = None;
    say("ready");
    say!("boot: {}", dumbfw::boot_stats());
    let ready = now();
    // Other models have another chip, or other pins.
    if is_reader && model.eeprom == "_HWBI40" {
        let mut st = fw().state.lock().unwrap();
        match Hosts::load(settings::PART) {
            Ok(hosts) => {
                say!("slots: {} active", hosts.active().name());
                st.hosts_on_disk = Some(hosts.to_text());
                st.hosts = hosts;
            }
            Err(e) => {
                say!("slots: not read: {e}; nothing is saved over them until a restart");
                st.hosts_unreadable = true;
            }
        }
        drop(st);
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
    let mut role_check = usbc::RoleCheck::default();
    let mut cable_at_start = None;
    let mut next_poll = 0.0;
    // Once more when Bluetooth has started too.
    let mut boot_stats_due = true;
    let (mut power_down, mut power_since) = (false, 0.0);
    let (mut confirm_down, mut confirm_since) = (false, 0.0);
    let watchdog = sys::open_watchdog();
    say(if watchdog.is_some() { "watchdog on" } else { "no watchdog" });
    *WATCHDOG.lock().unwrap() = watchdog;
    let fd = |f: &Option<File>| f.as_ref().map_or(-1, |f| f.as_raw_fd());
    if from_emmc {
        std::thread::spawn(emmc::boot_succeeded);
    }
    loop {
        feed_watchdog();
        if boot_stats_due && now() >= 20.0 {
            boot_stats_due = false;
            say!("boot: {}", dumbfw::boot_stats());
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
                        if !fw().state.lock().unwrap().hosts.connected(Target::Usb) {
                            keys.set_usb(true, usb_takes_over(now() - ready, cable_at_start));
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
            // shortcut: OK is only logged.
            for ev in buttons.as_mut().map(|b| dumbfw::read_events(b).unwrap_or_default()).unwrap_or_default() {
                if ev.kind == EV_SYN && ev.code == SYN_DROPPED {
                    (power_down, keys.woke_button) = (false, None);
                }
                if ev.kind != EV_KEY {
                    continue;
                }
                if ok_is_home && ev.code == KEY_OK {
                    keys.handle_scan(OK_SCAN as i32 | if ev.value != 0 { 0x80 } else { 0 }, ev.time);
                    continue;
                }
                if ev.value == 1 {
                    let mut st = fw().state.lock().unwrap();
                    // A button that stops pairing does nothing else either.
                    if st.stop_pairing() || st.sleep.asleep() {
                        keys.woke_button = Some(ev.code);
                    }
                    keys.view_changed |= if ev.code == KEY_POWER { st.wake() } else { st.activity() };
                    drop(st);
                    say!("button {}", sys::key_name(ev.code));
                    // Home held with a button is no exit, as with a key.
                    keys.home_alone = false;
                }
                let woke = keys.woke_button == Some(ev.code);
                if ev.code == KEY_VOLUMEUP && ev.value != 2 {
                    // With Home it is the upgrade chord, and no slot step.
                    keys.upgrade_chord = (ev.value == 1 && keys.home_down && !woke).then_some(ev.time);
                    keys.home_used |= keys.upgrade_chord.is_some();
                }
                if matches!(ev.code, KEY_VOLUMEUP | KEY_VOLUMEDOWN) && ev.value == 1 && !woke && keys.upgrade_chord.is_none() {
                    keys.volume(ev.code == KEY_VOLUMEUP);
                }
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
        if keys.slot_key.is_some_and(|(t, since)| t != Target::Usb && now() - since >= PAIRING_HOLD) {
            keys.slot_chord(now());
        }
        if !keys.home_down {
            keys.upgrade_chord = None;
        }
        if keys.upgrade_chord.is_some_and(|since| now() - since >= PAIRING_HOLD) {
            keys.upgrade_chord = None;
            upgrade(model, route);
        }
        {
            let mut st = fw().state.lock().unwrap();
            if st.message.as_ref().is_some_and(|m| now() >= m.1) {
                st.message = None;
                st.refresh();
            }
            if st.hosts.pairing_due(now()) {
                st.stop_pairing();
            }
            if st.hosts.pairing() {
                st.activity();
            }
            if st.hosts_due.is_some_and(|t| now() >= t) {
                st.hosts_due = None;
                std::thread::spawn(save_hosts);
            }
            if st.sleep.due(now()) {
                st.cells_off();
            }
        }
        let connected = fw().state.lock().unwrap().hosts.connected(Target::Usb);
        if connected && !usb_up && now() - usb_changed >= 0.5 {
            keys.set_usb(false, false);
        }
        if usb_up != beeped_up && now() - usb_changed >= 0.5 {
            beeped_up = usb_up;
            if let Some(b) = &beeper {
                let _ = b.send(if usb_up { sound::Cue::Connected } else { sound::Cue::Disconnected });
            }
        }
        if let (Some(b), Some(cue)) = (&beeper, fw().state.lock().unwrap().cue.take()) {
            let _ = b.send(cue);
        }
        // Exit: hold Home for 2 s to reboot to stock, as Home returns to the stock menu.
        let held = (keys.home_down && keys.home_alone && !keys.home_used && now() - keys.home_since >= 2.0)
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
            if let Some(chip) = tusb.as_ref().filter(|_| role_check.step(now(), a, Path::new(usbc::HOST_PORT).exists())) {
                // Twice with a pause, as stock does.
                let reset = sys::i2c_write_byte(chip, usbc::REG_CONTROL, usbc::SOFT_RESET)
                    .and_then(|_| { msleep(5); sys::i2c_write_byte(chip, usbc::REG_CONTROL, usbc::SOFT_RESET) });
                let ports: Vec<String> = fs::read_dir("/sys/bus/usb/devices").map_or(Vec::new(), |d| d.filter_map(|e| e.ok()?.file_name().into_string().ok()).filter(|n| n.starts_with("1-") && !n.contains(':')).collect());
                say!("USB-C: host without a device, the chip chooses again (try {}): {reset:?}; devices on {ports:?}", role_check.tries());
            }
            if last_attach == -2 && a >= 0 {
                cable_at_start = Some(a == 2);
            }
            if a != last_attach {
                say!("TUSB320 attached state {a} (0 none, 1 we are host, 2 we are device)");
                // The UDC has no VBUS line in our DT, so it never sees the cable go:
                // the USB-C controller reporting nothing attached is our disconnect.
                // The cable is gone, so no settling time: beep now.
                if a == 0 && usb_up {
                    (usb_up, usb_changed) = (false, 0.0);
                    keys.set_usb(false, false);
                }
                last_attach = a;
            }
            // The PC never left: no new connection follows, but it still takes or sends reports.
            let alive = {
                let st = fw().state.lock().unwrap();
                !st.hosts.connected(Target::Usb) && st.host_alive
            };
            if a == 2 && alive {
                say("usb still connected");
                keys.set_usb(true, usb_takes_over(now() - ready, cable_at_start));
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
            st.wrong_role = last_attach == 1 && !dumbfw::any_usb_disk(); // right for a stick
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usb_take_over() {
        // Bluetooth on: a PC there from the start waits for the slot's device.
        assert!(!may_take_over(3.0, Some(true), true));
        assert!(!may_take_over(3.0, None, true));
        assert!(may_take_over(11.0, Some(true), true));
        // Plugged in later, or with Bluetooth off: at once.
        assert!(may_take_over(3.0, Some(false), true));
        assert!(may_take_over(3.0, Some(true), false));
    }
}
