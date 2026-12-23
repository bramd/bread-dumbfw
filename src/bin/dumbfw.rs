// SPDX-License-Identifier: MIT
//! Dumb firmware: makes the reader a USB and Bluetooth HID braille display speaking HumanWare's
//! HID protocol, as BRLTTY's "hw" driver and NVDA's brailliantB driver expect it.
//!
//! The HID function is on FunctionFS, not the kernel's f_hid: the drivers send cells with
//! SET_REPORT and need an OUT endpoint, and f_hid (6.6) stalls SET_REPORT when there is one.
//!
//! As PID 1 on the reader it also does the init duties; as a normal program (the QEMU test)
//! it only bridges the gadget.

use dumbfw::hid::{self, Protocol, REP_CELLS, REP_KEEP_AWAKE, REP_KEYBOARD, REP_STANDARD};
use dumbfw::sys::{self, raw_read, EV_KEY, EV_MSC, EV_SYN, KEY_BRL_DOT8, KEY_ENTER, KEY_OK, KEY_POWER, KEY_VOLUMEDOWN, KEY_VOLUMEUP, MSC_SCAN, SYN_DROPPED};
use dumbfw::bluetooth::{self, Chip};
use dumbfw::bluez;
use dumbfw::usbc;
use dumbfw::charger::{self, Charger};
use dumbfw::bthid::{self, Service, Wanted};
use dumbfw::hosts::{self, Hosts, LinkKey, Target};
use dumbfw::keys::{thumb_forward, Firmware, Held, Keys, Press, HOME_CODE, KEYBOARD, KEYPAD_SCANS, MODIFIERS, POWER_CODE, ROUTING_KEYS, VOLUME_DOWN_CODE, VOLUME_UP_CODE};
use dumbfw::messages::{self, Message};
use dumbfw::power_test::{self, PowerTest};
use dumbfw::settings::{self, Settings};
use dumbfw::sleep::Sleep;
use dumbfw::status::{self, Info, Link, Power, Switch};
use dumbfw::{cells, clock, emmc, msleep, now, partition, say, say_seldom, sound, suspend, STICK};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};

#[path = "dumbfw/usb.rs"]
mod usb;

const KEYMAP_BI40: &str = "/etc/dumbfw/keymap-bi40.txt";
const KEYMAP_BI20: &str = "/etc/dumbfw/keymap-bi20.txt";
const KEYMAP_QT40: &str = "/etc/dumbfw/keymap-qt40.txt";
/// The buttons as scan codes, so that they go through the same chords as the keypad's keys.
const BUTTONS: [(u16, usize); 4] = [(KEY_OK, KEYPAD_SCANS), (KEY_VOLUMEUP, KEYPAD_SCANS + 1), (KEY_VOLUMEDOWN, KEYPAD_SCANS + 2), (KEY_POWER, KEYPAD_SCANS + 3)];
/// This long after starting, a PC that was there all along doesn't take over from the
/// remembered slot.
const STARTING: f64 = 10.0;
/// On the stick: try deep sleep, once, this long after starting.
const SLEEP_TEST: &str = "dumbfw-sleep-test";
const SLEEP_TEST_AFTER: f64 = 20.0;
/// An empty battery is read again this much later, and the reader switches off if it still is.
const EMPTY_AGAIN: f64 = 10.0;


struct Model {
    eeprom: &'static str, // the name in model.rs
    pid: u16,
    product: &'static str, // Bluetooth product names NVDA matches; harmless over USB
    short: &'static str,   // on the first status line of 40-cell models
}

impl Model {
    fn is_bi40x(&self) -> bool {
        self.eeprom == "_HWBI40"
    }
}

const MODELS: &[Model] = &[
    Model { eeprom: "_HWBI40", pid: 0xc131, product: "Brailliant BI 40X", short: "BI 40X" },
    Model { eeprom: "_HWBI20", pid: 0xc141, product: "Brailliant BI 20X", short: "" },
    Model { eeprom: "_APHQT40", pid: 0xc111, product: "APH Mantis Q40", short: "Mantis" },
    Model { eeprom: "_HWQT40", pid: 0xc111, product: "APH Mantis Q40", short: "Mantis" }, // the PID that NVDA and BRLTTY know
    Model { eeprom: "_APHBT20", pid: 0xc101, product: "APH Chameleon 20", short: "" },
    Model { eeprom: "_HWBT20", pid: 0xc121, product: "Humanware BrailleOne", short: "" },
    Model { eeprom: "_NLSBR20", pid: 0xce01, product: "NLS eReader Humanware", short: "" },
];

struct Shared {
    pressed: [u8; 256], // for the active host: scans held, by the key map's code (two space bars share 10)
    usb_asleep: bool,   // the host suspended the bus
    key_reports: Vec<(String, Vec<u8>)>, // to send over Bluetooth, with the device's address
    last_key_reports: Vec<(String, Vec<u8>)>, // the last of those: braille, then keyboard
    holding: Option<String>,             // the Bluetooth device that knows of a key held down
    presses: u32,
    cues: Vec<sound::Cue>, // for the main loop to play
    pairing_echo: f64,     // while pairing, when its sound comes again
    hosts: Hosts,       // USB is connected once a host has configured us, short drops ignored
    hosts_due: Option<f64>, // when to save the slots and which one is active
    hosts_on_disk: Option<String>, // as read at boot or last saved: the same again isn't written; None when unknown
    hosts_unsaved: bool,    // until the file is being written
    hosts_failures: u32,    // saves that failed in a row: only the first one shows
    hosts_unreadable: bool, // the file was there at boot but couldn't be read: never saved over
    on_status: bool,    // Home: the status line, though connected
    line: usize,        // of the status lines
    message: Option<Message>,
    asked: Option<Switch>,          // the main loop has the chips that know the details
    shown: Option<[u8; 40]>,        // on the cells now
    display_failed: bool,           // the last write
    display_retry: (f64, f64),      // after a failed write: when to try again, and the wait after that
    wrong_role: bool,               // of the USB-C port
    info: Info,
    settings: Settings,
    bluetooth: Option<bool>, // whether the chip is on; None without one we know
    bluetooth_busy: Option<ChipWork>, // what a thread is doing with the chip
    bluetooth_after_sleep: bool, // it goes on again when the cells wake from deep sleep
    sleep: Sleep,
}

impl Shared {
    fn new(settings: Settings, sleep: Sleep) -> Shared {
        Shared {
            pressed: [0; 256],
            usb_asleep: false,
            key_reports: Vec::new(),
            last_key_reports: Vec::new(),
            holding: None,
            presses: 0,
            cues: Vec::new(),
            pairing_echo: f64::INFINITY,
            hosts: Hosts::default(),
            hosts_due: None,
            hosts_on_disk: Some(Hosts::default().to_text()),
            hosts_unsaved: false,
            hosts_failures: 0,
            hosts_unreadable: false,
            on_status: false,
            line: 0,
            message: None,
            asked: None,
            shown: None,
            display_failed: false,
            display_retry: (0.0, 1.0),
            wrong_role: false,
            info: Info { sound: settings.sound, perkins_off: settings.disable_perkins, ..Info::default() },
            settings,
            bluetooth: None,
            bluetooth_busy: None,
            bluetooth_after_sleep: false,
            sleep,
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
            wake_main(); // to refresh them
        }
        woke
    }

    /// The next time the main loop has something to do for this state.
    fn due(&self) -> f64 {
        // Asleep, the cells aren't written, so no retry either.
        let retry = if self.display_failed && !self.sleep.asleep() { self.display_retry.0 } else { f64::INFINITY };
        let message = self.message.as_ref().map_or(f64::INFINITY, Message::until);
        let echo = if self.hosts.pairing() { self.pairing_echo } else { f64::INFINITY };
        [self.sleep.due_at(now()), self.hosts.look_at(now()), self.hosts.pairing_ends(), echo, self.hosts_due.unwrap_or(f64::INFINITY), retry, message].into_iter().fold(f64::INFINITY, f64::min)
    }

    /// Whether the cells show this status line.
    fn shows(&self, line: usize) -> bool {
        !self.sleep.asleep() && self.message.is_none() && !self.host_view() && self.line == line
    }

    /// Whether they need a refresh each second: for the running clock, or the symbol while pairing.
    fn ticks(&self) -> bool {
        self.shows(status::CLOCK_LINE) || (self.shows(0) && self.hosts.pairing())
    }

    /// After `Sleep` said so.
    fn cells_off(&mut self) {
        self.message = None;
        say("cells: asleep");
        if let Err(e) = cells_power_off() {
            // At least the pins down.
            say!("cells_off failed: {e}");
            if let Some(mut d) = fw().display.as_ref() {
                let _ = d.write_all(&[0; 40][..cells()]);
            }
        }
    }

    /// Bluetooth on again if deep sleep turned it off.
    fn bluetooth_back(&mut self) {
        if self.bluetooth_busy.is_none() && std::mem::take(&mut self.bluetooth_after_sleep) {
            with_chip(self, messages::BLUETOOTH_STARTING, By::Firmware, || {
                if !switch_chip(true) {
                    notice(messages::BLUETOOTH_FAILED);
                }
            });
        }
    }

    /// Whether the cells and keys are the host's, not the status line's.
    fn host_view(&self) -> bool {
        self.hosts.connected(self.hosts.active()) && !self.on_status && !self.hosts.pairing()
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

    /// A key the host may know went down or up. Two keys share Space, so it counts presses.
    fn count_key(&mut self, code: u8, down: bool) {
        let held = &mut self.pressed[code as usize];
        let changed = if down {
            *held += 1;
            *held == 1
        } else {
            *held = held.saturating_sub(1);
            *held == 0
        };
        if changed {
            if self.hosts.active() == Target::Usb { self.send_usb_keys() } else { self.send_bluetooth_keys() }
        }
    }

    /// For the PC on USB; with a slot in use that all are up. Nothing while the bus is suspended:
    /// the kernel would take the report but might never send it, nor any later.
    fn send_usb_keys(&mut self) {
        if self.hosts.connected(Target::Usb) && !self.usb_asleep {
            let _ = fw().braille.send(self.usb_keys_report());
            if let Some(keyboard) = &fw().keyboard {
                let _ = keyboard.send(hid::keyboard_report(&self.usb_keys()));
            }
        }
    }

    fn note_usb_asleep(&mut self, asleep: bool) {
        if std::mem::replace(&mut self.usb_asleep, asleep) != asleep {
            say_seldom!("usb: bus {}", if asleep { "suspended" } else { "resumed" });
            self.send_usb_keys(); // a key released meanwhile
        }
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
            let mut reports = vec![(address.clone(), hid::keys_in(self.protocol_of(&address), &self.pressed, cells()))];
            if fw().keyboard.is_some() {
                reports.push((address, hid::keyboard_report(&self.pressed)));
            }
            // A key that isn't in a report changes nothing for the host: the same report
            // again isn't sent, as a host might take it for a new press.
            for (i, report) in reports.iter().enumerate() {
                if self.last_key_reports.get(i) != Some(report) {
                    self.key_reports.push(report.clone());
                    bthid::wake();
                }
            }
            self.last_key_reports = reports;
        }
    }

    /// The protocol a device's keys go out in: the one it used last; HumanWare's until it
    /// used one.
    fn protocol_of(&self, address: &str) -> Protocol {
        self.hosts.slot_of(address).and_then(|slot| self.hosts.protocol(slot)).unwrap_or(Protocol::HumanWare)
    }

    /// The keys report for the PC on USB, as it may know them, in its protocol.
    fn usb_keys_report(&self) -> Vec<u8> {
        hid::keys_in(self.hosts.protocol(Target::Usb).unwrap_or(Protocol::HumanWare), &self.usb_keys(), cells())
    }

    /// The keys as the PC on USB may know them.
    fn usb_keys(&self) -> [u8; 256] {
        if self.hosts.active() == Target::Usb { self.pressed } else { [0; 256] }
    }

    /// The same for a Bluetooth device.
    fn bluetooth_keys(&self, address: &str) -> [u8; 256] {
        if self.hosts.active_address() == Some(address) { self.pressed } else { [0; 256] }
    }

    /// Why the Bluetooth chip can't be used now.
    fn no_bluetooth(&self) -> Option<&'static str> {
        match (self.bluetooth, self.bluetooth_busy) {
            (None, _) => Some(messages::NO_BLUETOOTH_YET),
            (_, Some(busy)) => Some(busy.text),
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
            self.notice(messages::PAIRING_STOPPED);
            self.cues.push(sound::Cue::PairingEnded);
        }
        stopped
    }

    /// Bluetooth is off, and so is a pairing that was waiting.
    fn radio_off(&mut self) {
        if self.hosts.pairing() {
            self.cues.push(sound::Cue::PairingEnded);
        }
        self.hosts.radio_off();
    }

    fn notice(&mut self, text: &str) {
        self.put_message(Message::notice(text, now()));
        say!("shown: {text}");
    }

    /// Not logged, as it can have the name of a device or the serial number.
    fn put_message(&mut self, message: Message) {
        self.activity();
        self.message = Some(message);
        self.refresh();
        wake_main(); // for the time it ends
    }

    /// Facts about the reader.
    fn details(&mut self, facts: &[String]) {
        if let Some(message) = Message::details(status::pages(facts, cells()), now()) {
            self.put_message(message);
        }
    }

    /// The connection in use and its device.
    fn connection_notice(&mut self) {
        let target = self.hosts.active().name();
        let text = self.hosts.device_name().map_or(target.into(), |device| messages::slot_device(target, device));
        self.put_message(Message::notice(&text, now()));
        say!("shown: {target} and its device");
    }

    /// The switch right under a routing key.
    fn switch_at(&self, code: u8) -> Option<Switch> {
        if !ROUTING_KEYS.contains(&code) {
            return None;
        }
        self.info.switch_at(self.line, (code - ROUTING_KEYS.start()) as usize, cells())
    }

    /// Any other key pressed on the status; returns whether that changed what it shows.
    fn status_key(&mut self, code: u8) -> bool {
        let Some(forward) = thumb_forward(code) else { return false };
        self.line = (self.line + if forward { 1 } else { status::LINES - 1 }) % status::LINES;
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
            Some(message) => dumbfw::text_cells(message.text()),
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
                    wake_main(); // for the next try: this may be another thread
                }
            }
        }
    }
}

struct Fw {
    state: Mutex<Shared>,
    display: Option<File>,
    report_desc: Vec<u8>,
    // The reports for USB. No keyboard if the key map has none.
    braille: mpsc::Sender<Vec<u8>>,
    keyboard: Option<mpsc::Sender<Vec<u8>>>,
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

fn message(text: &str, seconds: f64) {
    fw().state.lock().unwrap().put_message(Message::new(text, seconds, now()));
    say!("shown: {text}");
}

// ---- Switches ----
// Saving and the chip take a while, so they get a thread; the main loop never waits.

/// Saves a setting as it is by then, and says so when that fails: it still holds then.
fn save(name: &str, get: fn(&Settings) -> bool) {
    if let Err(e) = settings::save(name, || get(&fw().state.lock().unwrap().settings)) {
        say!("settings: {name} not saved: {e}");
        notice(messages::SETTING_NOT_SAVED);
    }
}

static CHIP: Mutex<Option<Chip>> = Mutex::new(None);
static SERVICE: Mutex<Option<Service>> = Mutex::new(None);

/// Closes the connections properly, so that a PC knows at once.
fn stop_service() {
    if let Some(s) = SERVICE.lock().unwrap().take() {
        s.stop();
    }
}

/// Starts or stops the chip itself; returns whether that worked.
fn switch_chip(on: bool) -> bool {
    stop_service();
    let mut chip = CHIP.lock().unwrap();
    let result = match chip.as_mut() {
        Some(chip) if on => chip.start().and_then(|()| start_service(chip)),
        Some(chip) => chip.stop(),
        None => Err("no chip".into()),
    };
    let ok = result.map_err(|e| say!("bluetooth: {}: {e}", if on { "start" } else { "stop" })).is_ok();
    if ok {
        let mut st = fw().state.lock().unwrap();
        st.bluetooth = Some(on);
        if !on {
            st.radio_off();
        }
    }
    ok
}

/// Without it nothing can connect, so the chip goes off again when it fails.
fn start_service(chip: &mut Chip) -> Result<(), String> {
    let number = chip.number().ok_or("no chip number")?;
    match Service::start(number, fw().product, fw().keyboard.is_some(), &Bluetooth) {
        Ok(service) => {
            *SERVICE.lock().unwrap() = Some(service);
            Ok(())
        }
        Err(e) => {
            let _ = chip.stop();
            Err(format!("no hid: {e}"))
        }
    }
}

/// Bluetooth on because the user wants that; returns whether it worked. The caller replaces
/// the message about starting, and saves the setting.
fn turn_on_bluetooth() -> bool {
    message(messages::BLUETOOTH_STARTING, 60.0);
    if !switch_chip(true) {
        notice(messages::BLUETOOTH_FAILED);
        return false;
    }
    fw().state.lock().unwrap().settings.bluetooth = true;
    true
}

fn save_bluetooth_on() {
    save(settings::BLUETOOTH, |s| s.bluetooth);
}

/// Who switches the chip: what that does to connections is only told to the user when they
/// asked for it. Hosts leaving by themselves are always told.
#[derive(Clone, Copy, PartialEq)]
enum By {
    User,
    /// For itself: deep sleep, coming back from it, a failure, a test.
    Firmware,
}

#[derive(Clone, Copy)]
struct ChipWork {
    /// The answer to who presses meanwhile.
    text: &'static str,
    by: By,
}

/// Whether a connection that comes or goes is told: with a sound, and the view, which wakes
/// the cells. Not when the firmware switches the chip for itself: going into deep sleep that
/// woke the cells, and power then turned them off instead of on.
fn tells_user(work: Option<ChipWork>) -> bool {
    work.is_none_or(|w| w.by == By::User)
}

/// Runs `work` with the chip, one at a time.
fn with_chip(st: &mut Shared, busy: &'static str, by: By, work: impl FnOnce() + Send + 'static) {
    st.bluetooth_busy = Some(ChipWork { text: busy, by });
    std::thread::spawn(move || {
        work();
        fw().state.lock().unwrap().bluetooth_busy = None;
        // For the status line, and a deep sleep that waited for it.
        wake_main();
    });
}

/// Takes the chip, which a reset leaves on, and brings it to what the settings say. Only a
/// failure gives a message: who always has Bluetooth on sees it on the status line.
fn set_up_bluetooth() {
    let mut st = fw().state.lock().unwrap();
    st.bluetooth = Some(false);
    let on = st.settings.bluetooth;
    with_chip(&mut st, if on { messages::BLUETOOTH_STARTING } else { messages::BLUETOOTH_BUSY }, By::Firmware, move || {
        match Chip::open() {
            Ok(chip) => *CHIP.lock().unwrap() = Some(chip),
            Err(e) => say!("bluetooth: {e}"),
        }
        if on && !switch_chip(true) {
            notice(messages::BLUETOOTH_FAILED);
        }
    });
}

/// Puts the reader in the state for a step of the power test, without saving any setting.
/// None ends the test.
fn power_test_state(wanted: Option<&power_test::Wanted>) {
    let mut st = fw().state.lock().unwrap();
    let (cells, bt) = match wanted {
        Some(w) => (w.cells, w.bluetooth),
        None => (true, st.settings.bluetooth),
    };
    if cells {
        st.wake();
    } else if st.sleep.turn_off(now()) {
        st.cells_off();
    }
    if st.bluetooth.is_some_and(|on| on != bt) {
        with_chip(&mut st, messages::BLUETOOTH_BUSY, By::Firmware, move || {
            switch_chip(bt);
        });
    }
}

/// Heard only when the user switches Bluetooth, not at the start or around deep sleep.
fn bluetooth_cue(on: bool) {
    fw().state.lock().unwrap().cues.push(if on { sound::Cue::BluetoothOn } else { sound::Cue::BluetoothOff });
    wake_main();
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
                let protocol = Protocol::of(id).unwrap();
                Some(hid::keys_in(protocol, &fw().state.lock().unwrap().bluetooth_keys(address), cells()))
            }
            (1, REP_KEYBOARD) if fw().keyboard.is_some() => Some(hid::keyboard_report(&fw().state.lock().unwrap().bluetooth_keys(address))),
            (3, REP_STANDARD) => Some(standard_feature()),
            _ => {
                say_seldom!("bluetooth: report {id} of kind {kind} not supported");
                None
            }
        }
    }

    fn output(&self, address: &str, feature: bool, report: &[u8]) {
        let slot = fw().state.lock().unwrap().hosts.slot_of(address);
        if let Some(slot) = slot {
            handle_output(slot, feature, report);
        }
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
        st.last_key_reports.retain(|(a, _)| a != address);
        let taken_over = st.hosts.taken_over_by(address, now()).filter(|_| connected);
        if let Some(slot) = taken_over {
            st.hosts.select(slot);
            st.save_hosts();
        }
        if st.hosts.slot_of(address) != Some(st.hosts.active()) || !tells_user(st.bluetooth_busy) {
            return;
        }
        st.cues.push(if connected { sound::Cue::BluetoothConnected } else { sound::Cue::BluetoothDisconnected });
        wake_main();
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
            let text = messages::paired(st.hosts.device_name().unwrap_or_default());
            st.put_message(Message::notice(&text, now()));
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

    fn refused(&self, address: &str, forgotten: bool) {
        let mut st = fw().state.lock().unwrap();
        let Some(slot) = st.hosts.slot_of(address) else { return };
        if forgotten {
            st.hosts.remove_device(address);
            st.save_hosts();
        }
        st.notice(&messages::slot(slot.name(), if forgotten { messages::UNPAIRED } else { messages::KEY_CHECK_FAILED }));
    }

    fn failed(&self) {
        // This is the service's own thread, and switching off waits for that to end.
        std::thread::spawn(|| loop {
            let mut st = fw().state.lock().unwrap();
            if st.bluetooth_busy.is_none() {
                // Who stops the service holds this, and may need the state for it.
                match SERVICE.try_lock().map(|s| s.as_ref().is_some_and(Service::gave_up)) {
                    Ok(true) => {
                        return with_chip(&mut st, messages::BLUETOOTH_STOPPING, By::Firmware, || {
                            switch_chip(false);
                            notice(messages::BLUETOOTH_FAILED);
                        })
                    }
                    Ok(false) => return, // stopped or started again meanwhile
                    Err(_) => {}
                }
            }
            drop(st);
            msleep(100);
        });
    }

    fn label(&self, address: &str) -> String {
        let slot = fw().state.lock().unwrap().hosts.slot_of(address);
        slot.map_or("an unknown device".into(), |s| s.name().into())
    }
}

/// Goes to a slot or USB: its braille if it is connected, otherwise the status line. Only the
/// user switches Bluetooth on. `look_after`: seconds before looking for the slot's device.
fn select(target: Target, look_after: f64) {
    let mut st = fw().state.lock().unwrap();
    let slot = target != Target::Usb;
    if slot && st.bluetooth.is_none() {
        return st.notice(messages::NO_BLUETOOTH_YET);
    }
    if st.hosts.active() != target {
        // Once settled: going past slots and back writes nothing.
        st.save_hosts_after(look_after + 2.0);
    } else {
        // Chosen again: its device is called again, as after a key.
        st.presses = st.presses.wrapping_add(1);
    }
    st.hosts.select_from(target, now() + look_after);
    st.show(false);
    st.connection_notice();
}

/// With Bluetooth gone, a slot can't be in use: USB is. The caller's message comes after.
fn to_usb() {
    if fw().state.lock().unwrap().hosts.active() != Target::Usb {
        select(Target::Usb, 0.0);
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
                st.notice(messages::SLOTS_NOT_SAVED);
            }
            st.hosts_unsaved = true;
            st.hosts_due.get_or_insert(now() + wait);
        }
    }
}

/// Rd and Rp of the USB-C chip off (it lets go of the cable) or on again.
fn usbc_termination(chip: &File, off: bool) -> io::Result<()> {
    let t = sys::i2c_read_byte(chip, usbc::REG_TERMINATION).ok_or_else(|| io::Error::other("unreadable"))?;
    let t = if off { t | usbc::DISABLE_RD_RP } else { t & !usbc::DISABLE_RD_RP };
    sys::i2c_write_byte(chip, usbc::REG_TERMINATION, t)
}

/// Rd and Rp on, if they were off; returns whether they were. The chip keeps them off
/// until it loses power, so after a crash while letting go of a cable no cable attaches.
fn usbc_rd_rp_on(chip: &File) -> bool {
    let off = sys::i2c_read_byte(chip, usbc::REG_TERMINATION).is_some_and(|t| t & usbc::DISABLE_RD_RP != 0);
    off && usbc_termination(chip, false).is_ok()
}

/// The USB-C chip back to its PORT pin, as stock finds it after power-on: it keeps its
/// mode until it loses power. With a cable in, it lets go of it for the write.
fn usbc_back_to_port_pin() {
    let Some(chip) = sys::i2c_open("i2c@f801c000", 0x60) else { return };
    if let Some(control) = sys::i2c_read_byte(&chip, usbc::REG_CONTROL).filter(|&c| usbc::is_device_only(c)) {
        if tusb_attached(Some(&chip)) > 0 && usbc_termination(&chip, true).is_ok() {
            for _ in 0..20 {
                if tusb_attached(Some(&chip)) == 0 {
                    break;
                }
                msleep(50);
            }
        }
        let r = sys::i2c_write_byte(&chip, usbc::REG_CONTROL, usbc::port_mode(control));
        say!("USB-C: back to its PORT pin: {r:?}");
    }
    // Also if the main loop had them off to let go of a cable.
    usbc_rd_rp_on(&chip);
}

/// Before a reboot or power-off.
/// The watchdog is fed between the steps: together they can take longer than its 30 s.
fn finish_up() {
    feed_watchdog();
    within(2, "USB-C", usbc_back_to_port_pin);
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

/// Fed every main loop pass: if the loop hangs, the reader resets (to stock) 30 s later.
static WATCHDOG: Mutex<Option<File>> = Mutex::new(None);

/// The main loop sleeps until its next timer, at most the beat: other threads wake it for
/// what it must do sooner.
static MAIN_WAKE: OnceLock<Option<(File, File)>> = OnceLock::new();

fn main_wake_pipe() -> Option<&'static (File, File)> {
    MAIN_WAKE.get_or_init(|| sys::wake_pipe().map_err(|e| say!("main loop: no wake pipe: {e}")).ok()).as_ref()
}

fn wake_main() {
    if let Some((_, f)) = main_wake_pipe() {
        let _ = sys::raw_write(f, &[0]);
    }
}

/// Seconds between reads of the battery, the charger and the USB-C chip, besides their
/// interrupts.
const MINUTE: f64 = 60.0;
/// Seconds between passes for what needs no hurry (the shared beat); the watchdog's 30 s
/// leave room for two missed.
const HOUSEKEEPING: f64 = dumbfw::BEAT;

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
        say!("{}: the host speaks the {} protocol", from.name(), protocol.name());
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
    if from == Target::Usb {
        st.note_usb_asleep(false); // in case the resume event was missed
    }
    let new = st.hosts.write(from, cells.0, cells.1);
    if st.host_view() && st.hosts.active() == from {
        if new {
            st.activity();
        }
        st.refresh();
    }
}

/// The keys' way into the firmware: each call takes the lock once, as before the keys
/// had their own file, and none is held across another call.
struct Real;

impl Firmware for Real {
    fn key_down(&mut self, calls: bool) -> (bool, bool) {
        let mut st = fw().state.lock().unwrap();
        st.presses = st.presses.wrapping_add(calls as u32);
        (st.sleep.asleep(), st.activity())
    }

    fn power_key_down(&mut self, time: f64) -> (bool, bool, f64) {
        let mut st = fw().state.lock().unwrap();
        (st.sleep.asleep() || st.sleep.while_waking(time), st.wake(), st.sleep.held_from(time))
    }

    fn stop_pairing(&mut self) -> bool {
        fw().state.lock().unwrap().stop_pairing()
    }

    fn release_host_keys(&mut self, always: bool) {
        let mut st = fw().state.lock().unwrap();
        if always || st.pressed != [0; 256] {
            st.pressed = [0; 256];
            st.send_usb_keys();
            st.send_bluetooth_keys();
        }
    }

    fn show(&mut self, on_status: bool) {
        fw().state.lock().unwrap().show(on_status);
    }

    fn host_view(&mut self) -> bool {
        fw().state.lock().unwrap().host_view()
    }

    fn select(&mut self, target: Target, settle: bool) {
        select(target, if settle { messages::NOTICE } else { 0.0 });
    }

    fn step(&mut self, up: bool) -> Target {
        let st = fw().state.lock().unwrap();
        // Without Bluetooth only USB is there.
        if st.bluetooth.is_none() { Target::Usb } else { st.hosts.step(up) }
    }

    fn usb_connected(&mut self, connected: bool, may_take_over: bool) -> (bool, bool) {
        let mut st = fw().state.lock().unwrap();
        st.hosts.set_connected(Target::Usb, connected);
        (st.hosts.active() == Target::Usb, connected && may_take_over && st.hosts.usb_may_take_over())
    }

    /// Waits for a device to pair with the slot. Bluetooth must be on.
    fn pair(&mut self, slot: usize) {
        let mut st = fw().state.lock().unwrap();
        if let Some(text) = st.no_bluetooth() {
            return st.notice(text);
        }
        if st.bluetooth != Some(true) {
            return st.notice(messages::BLUETOOTH_OFF);
        }
        let name = Target::Slot(slot).name();
        say!("pairing {name}");
        st.hosts.start_pairing(slot, now());
        st.show(false);
        st.notice(&messages::slot(name, messages::PAIRING));
        st.cues.push(sound::Cue::PairingStarted);
        st.pairing_echo = now() + sound::PAIRING_ECHO;
    }

    fn empty_slot(&mut self) {
        let mut st = fw().state.lock().unwrap();
        let active = st.hosts.active();
        let Target::Slot(slot) = active else { return st.notice(messages::NO_SLOT) };
        if !st.hosts.empty(slot) {
            return st.notice(&messages::slot(active.name(), messages::ALREADY_EMPTY));
        }
        st.save_hosts();
        st.show(false);
        st.connection_notice();
    }

    fn set_bluetooth(&mut self, on: bool) {
        let mut st = fw().state.lock().unwrap();
        if let Some(text) = st.no_bluetooth() {
            return st.notice(text);
        }
        if st.bluetooth == Some(on) {
            return st.notice(if on { messages::BLUETOOTH_ON } else { messages::BLUETOOTH_OFF });
        }
        if on {
            return with_chip(&mut st, messages::BLUETOOTH_STARTING, By::User, || {
                if turn_on_bluetooth() {
                    notice(messages::BLUETOOTH_ON);
                    bluetooth_cue(true);
                    save_bluetooth_on();
                }
            });
        }
        with_chip(&mut st, messages::BLUETOOTH_STOPPING, By::User, || {
            if !switch_chip(false) {
                return notice(messages::BLUETOOTH_FAILED);
            }
            fw().state.lock().unwrap().settings.bluetooth = false;
            to_usb();
            notice(messages::BLUETOOTH_OFF);
            bluetooth_cue(false);
            save(settings::BLUETOOTH, |s| s.bluetooth);
        });
    }

    fn set_sound(&mut self, on: bool) {
        let text = {
            let mut st = fw().state.lock().unwrap();
            (st.settings.sound, st.info.sound) = (on, on);
            st.cues.push(sound::Cue::SoundOn); // silent when it is off now
            st.settings.sound_text()
        };
        notice(text);
        std::thread::spawn(|| save(settings::SOUND, |s| s.sound));
    }

    fn toggle_perkins(&mut self) {
        let text = {
            let mut st = fw().state.lock().unwrap();
            st.settings.disable_perkins ^= true;
            st.info.perkins_off = st.settings.disable_perkins;
            st.settings.perkins_text()
        };
        notice(text);
        std::thread::spawn(|| save(settings::DISABLE_PERKINS, |s| s.disable_perkins));
    }

    fn switch(&mut self, switch: Switch) {
        match switch {
            Switch::Connection => drop(std::thread::spawn(show_connection)), // the chip may take a while
            Switch::Model | Switch::Battery | Switch::Charger => fw().state.lock().unwrap().asked = Some(switch),
            Switch::Bluetooth => {
                let on = fw().state.lock().unwrap().bluetooth == Some(true);
                self.set_bluetooth(!on);
            }
            Switch::Sound => self.set_sound(!sound_on()),
            Switch::Keyboard => self.toggle_perkins(),
        }
    }

    fn cells_off(&mut self) {
        let mut st = fw().state.lock().unwrap();
        if st.sleep.turn_off(now()) {
            st.cells_off();
        }
    }

    fn keyboard_off(&mut self, code: u8) -> bool {
        fw().state.lock().unwrap().settings.blocks(code)
    }

    fn press(&mut self, code: u8) -> Press {
        let mut st = fw().state.lock().unwrap();
        // What is under a message can't be seen: a routing key only takes it away, the thumb
        // keys turn its pages, and other keys go nowhere while it is there.
        if let Some(message) = st.message.as_mut().filter(|m| !m.over(now())) {
            if ROUTING_KEYS.contains(&code) {
                st.message = None;
                return Press::Taken(true);
            }
            return Press::Taken(thumb_forward(code).is_some_and(|forward| message.turn_page(forward, now())));
        }
        if !st.host_view() {
            return match st.switch_at(code) {
                Some(switch) => Press::Switch(switch),
                None => Press::Taken(st.status_key(code)),
            };
        }
        st.count_key(code, true);
        Press::ToHost
    }

    fn release(&mut self, code: u8) {
        fw().state.lock().unwrap().count_key(code, false);
    }
}

/// Whether a PC that connects takes over from a Bluetooth slot that isn't connected. With
/// Bluetooth on, one plugged in at the start first gives the slot's device 10 s.
/// `cable_at_start` is unknown without the USB-C controller.
fn usb_takes_over(since_ready: f64, cable_at_start: Option<bool>) -> bool {
    let bluetooth = fw().state.lock().unwrap().settings.bluetooth;
    may_take_over(since_ready, cable_at_start, bluetooth)
}

fn may_take_over(since_ready: f64, cable_at_start: Option<bool>, bluetooth: bool) -> bool {
    !bluetooth || cable_at_start == Some(false) || since_ready >= STARTING
}

/// TUSB320 USB-C controller (I2C2, 0x60): register 9 bits 7:6 say which side we are.
fn tusb_attached(tusb: Option<&File>) -> i32 {
    tusb.and_then(|f| sys::i2c_read_byte(f, 9)).map_or(-1, |r| (r >> 6) as i32)
}

/// The TUSB320's attached state and, as its device, the offer (register 8). `clear` also
/// clears its interrupt, and reads again if a change in between set it anew, as the
/// datasheet asks.
fn tusb_read(tusb: Option<&File>, clear: bool, offer: bool) -> (i32, Option<u8>) {
    let Some(chip) = tusb else { return (-1, None) };
    let mut read = (-1, None);
    for _ in 0..4 {
        let a = tusb_attached(Some(chip));
        read = (a, if offer && a == 2 { sys::i2c_read_byte(chip, 8) } else { None });
        if !clear || sys::i2c_write_byte(chip, 9, usbc::INTERRUPT_STATUS).is_err() {
            break;
        }
        if sys::i2c_read_byte(chip, 9).is_none_or(|r| r & usbc::INTERRUPT_STATUS == 0) {
            break;
        }
    }
    read
}

/// The RT9428 fuel gauge works like a MAX17048: its SOC register is in 1/256 %.
/// It could also signal each change of 1% (KEY_PROG1 of `WAKE_NAME`), as in stock: write 0 to
/// 0x0a, then set 0x40 and clear 0x20 in 0x0c, at the start and after each signal.
fn battery(gauge: Option<&File>) -> Option<u16> {
    gauge.and_then(|f| sys::i2c_read_word(f, 4))
}

/// Below a raw 3%: a margin, as the gauge is least sure there.
fn battery_empty(raw: u16) -> bool {
    raw < 3 * 256
}

/// Charge in percent, scaled by 1.17 like stock's CapacityScaling, as stock stops charging
/// at a raw 86%. From the whole register: scaling whole percents would skip some.
fn scaled_charge(raw: u16) -> u8 {
    ((raw as u32 * 117 + 12_800) / 25_600).min(100) as u8
}

struct I2cChip<'a>(&'a File);

impl charger::Chip for I2cChip<'_> {
    fn read(&mut self, reg: u8) -> Option<u8> {
        sys::i2c_read_byte(self.0, reg)
    }
    fn write(&mut self, reg: u8, value: u8) -> bool {
        sys::i2c_write_byte(self.0, reg, value).is_ok()
    }
}

/// BQ25895 REG0B. CHRG_STAT: 0 not charging, 1 pre-charge, 2 fast charging, 3 done.
/// PG_STAT: whether there is external power.
fn charge_state(charger: Option<&File>) -> Option<(u8, bool)> {
    charger.and_then(|f| sys::i2c_read_byte(f, 0x0b)).map(|r| ((r >> 3) & 3, r & 4 != 0))
}

/// Besides its name, which is on the status line.
fn model_facts() -> Vec<String> {
    let cmdline = fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let image = if emmc::booted_from_emmc(&cmdline) {
        format!("firmware {}", emmc::booted_dir(&cmdline).trim_start_matches("dumbfw-"))
    } else {
        "started from a stick".into()
    };
    let serial = bthid::serial().map(|s| format!("s/n {s}"));
    [serial, Some(image)].into_iter().flatten().collect()
}

/// Over USB the protocol the screen reader uses, as a message. Of a Bluetooth slot the device,
/// and while it is connected also its protocol and signal.
fn show_connection() {
    let mut st = fw().state.lock().unwrap();
    let active = st.hosts.active();
    let connected = st.hosts.connected(active);
    let protocol = st.hosts.protocol(active).map(Protocol::name);
    let Some(device) = st.hosts.device_name().map(String::from) else {
        return st.notice(if connected { protocol.unwrap_or(messages::UNKNOWN) } else { messages::NO_HOST });
    };
    let address = st.hosts.active_address().filter(|_| connected).map(String::from);
    drop(st);
    let mut facts = vec![device];
    facts.extend(protocol.map(String::from));
    // Not when the chip is being switched on or off.
    let chip = CHIP.try_lock().ok().and_then(|chip| chip.as_ref()?.number());
    if let (Some(address), Some(chip)) = (address, chip) {
        match bluez::signal(chip, &address) {
            Ok(bluez::Signal { strength, quality, channels }) => {
                say!("{}: rssi {strength}, quality {quality}, hops on {channels} of 79 channels", active.name());
                facts.push(format!("{strength}dB"));
                facts.push(format!("quality {}%", quality as u32 * 100 / 255));
                facts.push(format!("{channels} channels"));
            }
            Err(e) => say!("{}: no signal strength: {e}", active.name()),
        }
    }
    fw().state.lock().unwrap().details(&facts);
}

fn sound_on() -> bool {
    fw().state.lock().unwrap().settings.sound
}

/// Plays a cue and waits for it, but no more than 3 s: a playback that never drains must not stall us.
fn play_and_wait(route: Option<sound::Route>, cue: sound::Cue) {
    if let Some(r) = route.filter(|_| sound_on()) {
        within(3, "a sound", move || sound::play_now(r, cue));
    }
}

/// Runs `work` and waits for it, but no longer than that; returns whether it was done.
fn within(seconds: u64, what: &str, work: impl FnOnce() + Send + 'static) -> bool {
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        work();
        let _ = done.send(());
    });
    let in_time = finished.recv_timeout(std::time::Duration::from_secs(seconds)).is_ok();
    if !in_time {
        say!("{what} takes more than {seconds} s");
    }
    in_time
}

/// Pins down and the voltage off. The 5 V too, unless a stick is in: USB-A has the same.
fn cells_power_off() -> std::io::Result<()> {
    let what = if dumbfw::any_usb_disk() { "1" } else { "2" };
    dumbfw::write_file(&format!("{}cells_off", dumbfw::DISPLAY_DEV), what)
}

/// The chip without power, as stock has it in deep sleep; returns whether that worked.
fn bluetooth_for_sleep() -> bool {
    {
        let mut st = fw().state.lock().unwrap();
        st.bluetooth_after_sleep |= st.bluetooth == Some(true);
        st.bluetooth_busy = Some(ChipWork { text: messages::BLUETOOTH_BUSY, by: By::Firmware });
    }
    within(8, "bluetooth off", || {
        stop_service();
        if let Some(Err(e)) = CHIP.lock().unwrap().as_mut().map(Chip::stop) {
            say!("bluetooth: off: {e}");
        }
        let mut st = fw().state.lock().unwrap();
        (st.bluetooth, st.bluetooth_busy) = (st.bluetooth.map(|_| false), None);
        st.radio_off();
    })
}

/// Voltage and charge as the gauge has them, to measure what the sleep took.
fn gauge_words(gauge: Option<&File>) -> String {
    format!("{:04x?}", gauge.map(|g| [2, 4].map(|reg| sys::i2c_read_word(g, reg).unwrap_or(0))).unwrap_or_default())
}

/// Until power, a cable or the clock wakes the reader. The keypad must be closed.
fn deep_sleep(rtc: &File, gauge: Option<&File>) {
    feed_watchdog();
    let no_sleep = || {
        // Not over and over: each try takes Bluetooth down.
        let mut st = fw().state.lock().unwrap();
        st.sleep.deep_again(3600.0, now());
        st.bluetooth_back();
    };
    if !bluetooth_for_sleep() {
        return no_sleep();
    }
    // Again, for the 5 V: a stick may have been in when the cells went off.
    if let Err(e) = cells_power_off() {
        say!("cells_off failed: {e}");
    }
    // At least every hour, for the battery.
    let minutes = fw().state.lock().unwrap().sleep.off_in(now()).map_or(60, |s| (s / 60.0) as u32 + 1).min(60);
    say!("deep sleep: gauge {}, up to {minutes} min", gauge_words(gauge));
    feed_watchdog();
    let slept = suspend::suspend(rtc, minutes);
    feed_watchdog();
    say!("deep sleep: gauge {}, slept {slept:?}", gauge_words(gauge));
    if slept.is_err() {
        return no_sleep();
    }
    fw().state.lock().unwrap().sleep.back(now());
}

/// Asked by a file on the stick: each part of going to sleep by itself, and then 1 to 2
/// minutes for real. The log is saved before each, to show where the reader hung.
fn test_deep_sleep(rtc: &File, gauge: Option<&File>) {
    let save = |title: &str| {
        for _ in 0..100 {
            feed_watchdog();
            if dumbfw::mount_stick() {
                save_stick_log(&format!("{STICK}/dumbfw-log.txt"), title);
                sys::umount(STICK);
                return sys::sync();
            }
            msleep(100);
        }
        say("deep sleep test: no stick to save the log on");
    };
    if !bluetooth_for_sleep() {
        return notice(messages::SLEEP_TEST_FAILED);
    }
    for level in suspend::TESTS {
        announce(&messages::sleep_test(level));
        save(&format!("before sleep test {level}"));
        feed_watchdog();
        let result = suspend::test(level);
        say!("deep sleep test: {level}: {result:?}");
        if result.is_err() {
            save("after the sleep test");
            return notice(messages::SLEEP_TEST_FAILED);
        }
    }
    announce(messages::SLEEPING);
    save("before sleeping");
    fw().state.lock().unwrap().cells_off();
    say!("deep sleep test: gauge {}", gauge_words(gauge));
    feed_watchdog();
    let slept = suspend::suspend(rtc, 2);
    feed_watchdog();
    say!("deep sleep test: gauge {}, slept {slept:?}", gauge_words(gauge));
    fw().state.lock().unwrap().shown = None;
    save("after the sleep test");
    notice(if slept.is_ok() { messages::SLEEP_TEST_OK } else { messages::SLEEP_TEST_FAILED });
}

fn power_off(why: &str, route: Option<sound::Route>) {
    announce(why);
    // Heard as soon as the hold counts, so the button can be let go.
    play_and_wait(route, sound::Cue::PowerOff);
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
    if !model.is_bi40x() {
        say!("emmc: {t} ignored: only tried on the BI 40X");
        return notice(messages::ONLY_ON_BI40X);
    }
    let install = t == emmc::ON_STICK_INSTALL;
    announce(if install { messages::INSTALLING } else { messages::REMOVING });
    match if install { emmc::install(STICK, &feed_watchdog) } else { emmc::uninstall() } {
        Ok(()) => {
            let _ = fs::remove_file(format!("{STICK}/{t}"));
            say!("emmc: {t} done");
            notice(if install { messages::INSTALLED } else { messages::REMOVED });
        }
        Err(e) => {
            say!("emmc: {t} failed: {e}");
            notice(if install { messages::INSTALL_FAILED } else { messages::REMOVE_FAILED });
        }
    }
}

/// Home with volume up, held: installs the stick's image on the eMMC, as
/// `dumbfw-emmc-install` does, and turns the reader off: the next power-on starts it.
fn upgrade(model: &Model, route: Option<sound::Route>) {
    say("emmc: upgrade asked");
    if !model.is_bi40x() {
        return notice(messages::ONLY_ON_BI40X);
    }
    if !dumbfw::any_usb_disk() || !dumbfw::mount_stick() {
        return notice(messages::NO_STICK);
    }
    announce(messages::CHECKING);
    let result = emmc::check_image(STICK, &feed_watchdog).map_err(|e| (e, messages::NO_FIRMWARE)).and_then(|_| {
        announce(messages::UPGRADING);
        emmc::install(STICK, &feed_watchdog).map_err(|e| (e, messages::UPGRADE_FAILED))
    });
    sys::umount(STICK);
    sys::sync();
    match result {
        Ok(()) => {
            say("emmc: upgraded");
            announce(messages::UPGRADED);
            for _ in 0..3 {
                feed_watchdog();
                msleep(1000);
            }
            power_off(messages::UPGRADED, route);
        }
        Err((e, shown)) => {
            say!("emmc: upgrade: {e}");
            notice(shown);
        }
    }
}

fn pick_model(forced: Option<&str>) -> &'static Model {
    let name = match forced {
        Some(f) => f,
        None => dumbfw::model::record().and_then(|r| dumbfw::model::name(&r)).unwrap_or_else(|| {
            say("no valid model in the EEPROM; choosing it by cell count");
            ""
        }),
    };
    MODELS
        .iter()
        .find(|m| m.eeprom == name)
        .unwrap_or(&MODELS[if cells() == 40 { 0 } else { 1 }])
}

/// Appends the log to the stick if one is in, with the state of the hardware in a file of its
/// own; returns whether it did.
fn log_to_stick(title: &str) -> bool {
    if !dumbfw::any_usb_disk() || !dumbfw::mount_stick() {
        return false;
    }
    save_stick_log(&format!("{STICK}/dumbfw-log.txt"), title);
    let _ = fs::write(format!("{STICK}/dumbfw-hardware.txt"), power_test::hardware_state());
    sys::umount(STICK);
    sys::sync();
    true
}

/// The Bluetooth trace, if the stick asks for it. The marker stays: it asks again each time.
fn trace_if_asked() {
    if !dumbfw::linklog::tracing() && Path::new(&format!("{STICK}/{}", dumbfw::linklog::TRACE_MARKER)).exists() {
        dumbfw::linklog::trace_from_now();
        say("bluetooth: trace asked for by the stick");
    }
}

fn save_stick_log(path: &str, title: &str) {
    dumbfw::save_log(path, title);
    // Every Bluetooth packet of the session, for Wireshark; a new one each time.
    let _ = dumbfw::linklog::write_trace(&format!("{STICK}/dumbfw-hci.btsnoop"));
}

fn main() {
    let is_reader = std::process::id() == 1;
    dumbfw::log_to("dumbfw", !is_reader);
    dumbfw::install_panic_hook(|| {
        bluetooth::cut_power();
        usbc_back_to_port_pin();
    });
    let args: Vec<String> = std::env::args().collect();
    let arg = |name: &str| args.windows(2).find(|w| w[0] == name).map(|w| w[1].clone());
    if is_reader {
        dumbfw::reader_init();
        if let Err(e) = sys::let_ram_sleep() {
            say!("the RAM stays awake: {e}");
        }
        // The BI 40X's codec driver needs 0.4 s to start, so it is a module: loading it
        // here, in the background, means the kernel didn't wait for it before init.
        std::thread::spawn(sound::load_drivers);
    }
    dumbfw::read_cells();
    let display = OpenOptions::new().write(true).open("/dev/brailledisplay").ok();
    let model = pick_model(arg("--model").as_deref());
    let built_in = match model.eeprom {
        "_HWBI20" => KEYMAP_BI20,
        "_APHQT40" | "_HWQT40" => KEYMAP_QT40,
        _ => KEYMAP_BI40,
    };
    let mut keymap_path = arg("--keymap").unwrap_or_else(|| built_in.into());

    // All stick I/O comes before the gadget is bound, so nothing on the USB side changes
    // while the stick is mounted: 1.9-4.3 s after init starts in the boot-time tests.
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
    let mut keys = Keys::default();
    match fs::read_to_string(&keymap_path) {
        Ok(text) => {
            let (map, n) = hid::parse_keymap(&text);
            keys.map[..KEYPAD_SCANS].copy_from_slice(&map);
            say!("keymap {keymap_path}: {n} keys");
        }
        Err(_) => say!("no keymap at {keymap_path}: keys are not reported"),
    }
    let settings = if is_reader { settings::load() } else { Settings::default() };
    // --sleep SECONDS and --off SECONDS are for the VM tests, which can't wait for minutes.
    let sleep_after = arg("--sleep").and_then(|s| s.parse().ok()).unwrap_or(settings.sleep_minutes as f64 * 60.0);
    let off_after = arg("--off").and_then(|s| s.parse().ok()).unwrap_or(settings.off_minutes as f64 * 60.0);
    let timeout = |t: f64| (t > 0.0).then_some(t);
    let shared = Shared::new(settings, Sleep::new(timeout(sleep_after), timeout(off_after), now()));
    let (braille, braille_reports) = mpsc::channel();
    let (keyboard, keyboard_reports) = mpsc::channel();
    let keyboard = keys.map.iter().any(|&c| (KEYBOARD..=*MODIFIERS.end()).contains(&c)).then_some(keyboard);
    let _ = FW.set(Fw { state: Mutex::new(shared), display, report_desc: hid::report_descriptor(cells()), braille, keyboard, product: model.product });
    // "NLS eReader Humanware" is one cell too long for its 20.
    let name = model.product.trim_end_matches(" Humanware");
    {
        let mut st = fw().state.lock().unwrap();
        (st.info.model, st.info.short) = (name, model.short);
    }
    // The Mantis Q40's Home is the OK button (PE24), not a keypad key.
    let ok_is_home = model.product == "APH Mantis Q40";
    // Without a known Home key, leaven's own mapping of dot 8 (Enter on QWERTY models) is the way
    // back to stock. The built-in key maps are only right for the BI 40X and the BI 20X.
    let home_known = ok_is_home || keys.map.contains(&HOME_CODE) && (keymap_path != built_in || ["_HWBI40", "_HWBI20"].contains(&model.eeprom));
    if !home_known {
        say("no key map with Home for this model: hold dot 8 or Enter for 5 s to leave");
    }
    // shortcut: OK does nothing, unless it is Home.
    let ok = if ok_is_home { HOME_CODE } else { 0 };
    for ((_, scan), code) in BUTTONS.into_iter().zip([ok, VOLUME_UP_CODE, VOLUME_DOWN_CODE, POWER_CODE]) {
        keys.map[scan] = code;
    }
    let route = sound::route(model.eeprom);
    // In the background: USB doesn't wait for it. No sound at start-up.
    let beeper = route.map(sound::start);
    let beep = |cue| {
        if let Some(b) = beeper.as_ref().filter(|_| sound_on()) {
            let _ = b.send(cue);
        }
    };
    let mut buttons = dumbfw::open_input(dumbfw::BUTTONS_NAME);
    say(if buttons.is_some() { "buttons opened" } else { "no buttons device yet" });
    let mut sleep_test = false;
    if have_stick {
        // Deleted first: a reader that hangs must not do it again at the next start.
        let asked = format!("{STICK}/{SLEEP_TEST}");
        sleep_test = Path::new(&asked).exists() && fs::remove_file(&asked).map_err(|e| say!("{SLEEP_TEST}: {e}")).is_ok();
        trace_if_asked();
        if let Some(t) = emmc::trigger(STICK) {
            emmc_job(t, model);
        }
        save_stick_log(&format!("{STICK}/dumbfw-log.txt"), "boot");
        sys::umount(STICK);
        sys::sync();
    }

    let Some(ep0) = usb::setup_gadget(model) else {
        announce(messages::USB_FAILED);
        dumbfw::stop_here();
    };
    std::thread::spawn(usb::out_thread);
    std::thread::spawn(|| usb::in_thread(1, braille_reports));
    if fw().keyboard.is_some() {
        std::thread::spawn(|| usb::in_thread(3, keyboard_reports));
    }
    let tusb = if is_reader { sys::i2c_open("i2c@f801c000", 0x60) } else { None };
    if tusb.as_ref().is_some_and(usbc_rd_rp_on) {
        say("USB-C: Rd and Rp were off, left so by a crash: on again");
    }
    let gauge = if is_reader { sys::i2c_open("i2c@f0014000", 0x36) } else { None };
    let (mut last_battery, mut empty_since) = (None, None);
    // Deep sleep only where it was tried: other models have other wake-up lines.
    let rtc = if is_reader && model.is_bi40x() { sys::i2c_open_shared("i2c@f0014000", 0x68) } else { None };
    if rtc.as_ref().is_some_and(|rtc| suspend::clear_alarm(rtc).is_none()) {
        say("clock: cannot quiet its wake-up line");
    }
    let charger = if is_reader { sys::i2c_open("i2c@f0014000", 0x6a) } else { None };
    // Stock's PowerManager.xml for the BI 40X: charging is enabled by PA2 low. Unset, the
    // pin's reset pull-up keeps the charger off. Other models have no such entry.
    let charge_off_pin = if is_reader && model.is_bi40x() { sys::GpioOut::request("fffff200.gpio", 2, true) } else { None };
    if is_reader && model.is_bi40x() && charge_off_pin.is_none() {
        say("cannot drive PA2: the battery won't charge");
    }
    let (mut charge_on, mut last_charge_state, mut last_power) = (false, None, None);
    // External power at the last read; None while the charger can't be read.
    let mut power_now = None;
    let mut charge_control = Charger::default();
    // Which USB-C controller: only a TUSB320's current mode is used for charging.
    let usbc_known = is_reader && model.is_bi40x() && {
        let name = tusb.as_ref().map_or("absent".into(), |t| charger::usbc_name(&(0..8).map(|r| sys::i2c_read_byte(t, r)).collect::<Vec<_>>()));
        let known = charger::usbc_known(&name);
        say!("USB-C controller: {name}{}", if known { "" } else { ", not the TUSB320 we know: its current offer is not used" });
        known
    };
    fw().state.lock().unwrap().message = None;
    say("ready");
    say!("boot: {}", dumbfw::boot_stats());
    let ready = now();
    // Other models have another chip, or other pins.
    if is_reader && model.is_bi40x() {
        let mut st = fw().state.lock().unwrap();
        match Hosts::load(settings::PART) {
            Ok(mut hosts) => {
                st.hosts_on_disk = Some(hosts.to_text());
                // A slot can't be used with Bluetooth off: USB, as when it goes off later.
                if !st.settings.bluetooth {
                    hosts.select(Target::Usb);
                }
                say!("slots: {} active", hosts.active().name());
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
        notice(messages::LOG_SAVED);
    }

    let mut keypad: Option<File> = None;
    let mut log_saved = have_stick;
    // BRLTTY resets the device right after finding it, so beep only once the USB
    // state has held for half a second.
    let (mut usb_up, mut beeped_up, mut usb_changed) = (false, false, 0.0);
    let mut charger_cue = sound::ChargerCue::default();
    let mut last_attach = -2;
    // A read of the USB-C chip that failed: the last state holds until the next beat.
    let mut usbc_retry = false;
    let mut role_check = usbc::RoleCheck::default();
    // The BI 40X's USB-C port is device only: sticks go into its USB-A port.
    let mut device_only = (model.is_bi40x() && tusb.is_some()).then(usbc::DeviceOnly::default);
    let mut cable_at_start = None;
    // Each minute the battery, the charger and the USB-C chip; on the beat what needs no
    // hurry; each second the clock while it shows. Minute and beat fall on whole multiples
    // since boot, so the CPU wakes once for both and the Bluetooth thread.
    let (mut next_minute, mut next_house, mut next_tick) = (0.0, 0.0, 0.0);
    let mut usbc_offer = None;
    let mut wakeups = power_test::Wakeups::default();
    // --power-test SECONDS is for the VM test: starts it at once, with halves that long.
    let mut power_test = arg("--power-test").and_then(|s| s.parse().ok()).map(|half| PowerTest::new(now(), half));
    let mut cpu_load: Option<Arc<AtomicBool>> = None;
    // Once more when Bluetooth has started too.
    let mut boot_stats_due = true;
    let mut last_state = None;
    let (mut confirm_down, mut confirm_since) = (false, 0.0);
    let watchdog = sys::open_watchdog();
    say(if watchdog.is_some() { "watchdog on" } else { "no watchdog" });
    *WATCHDOG.lock().unwrap() = watchdog;
    let fd = |f: &Option<File>| f.as_ref().map_or(-1, |f| f.as_raw_fd());
    if from_emmc {
        std::thread::spawn(|| emmc::boot_succeeded(&fs::read_to_string("/proc/cmdline").unwrap_or_default()));
    }
    let mut idle = dumbfw::idle::Idle::new(now());
    let mut last_wanted: Option<Wanted> = None;
    // The BI 40X's USB-C chip pulls PB15 low when its state changes, as in stock's DT: it is
    // read then and each minute. Other models, or without the line, on every pass.
    let usbc_irq = tusb.as_ref().filter(|_| model.is_bi40x()).and_then(|_| sys::GpioFalling::request("fffff400.gpio", 15));
    say(if usbc_irq.is_some() { "USB-C: read on its interrupt" } else { "USB-C: read on every pass" });
    // The BI 40X's charger pulses PB0 low when it finds a source, power comes or goes,
    // charging is done or a fault comes. That line also wakes it from deep sleep, so the
    // kernel has it as a key of the wake-up device.
    let mut charger_irq = charger.as_ref().filter(|_| model.is_bi40x()).and_then(|_| dumbfw::open_input(dumbfw::WAKE_NAME));
    say(if charger_irq.is_some() { "charger: read on its interrupt and each minute" } else { "charger: read each minute" });
    // A stick plugged in later: the kernel says when a disk comes or goes. Without that, on
    // the beat. Once at the start too, for one that came during boot.
    let uevents = if is_reader { sys::Uevents::open() } else { None };
    if is_reader && uevents.is_none() {
        say("no uevents: a stick is looked for on the beat");
    }
    let mut stick_check = true;
    let mut settling = false;
    let mut first_line_shown = false;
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
            libc::pollfd { fd: usbc_irq.as_ref().map_or(-1, |l| l.as_raw_fd()), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: main_wake_pipe().map_or(-1, |w| w.0.as_raw_fd()), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: charger_irq.as_ref().map_or(-1, |l| l.as_raw_fd()), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: uevents.as_ref().map_or(-1, |u| u.as_raw_fd()), events: libc::POLLIN, revents: 0 },
        ];
        // Until the next thing to do; a quarter of a second while timers or USB need
        // watching.
        let busy = usbc_irq.is_none() || confirm_down || settling;
        let (state_due, ticks) = {
            let st = fw().state.lock().unwrap();
            (st.due(), st.ticks())
        };
        let usbc_due = device_only.as_ref().map_or(role_check.due(), |d| d.due());
        let tick_due = if ticks { next_tick } else { f64::INFINITY };
        // Only while ahead: a cable can hold it off, and then any pass looks again.
        let empty_again = empty_since.map_or(f64::INFINITY, |t| t + EMPTY_AGAIN);
        let sleep_test_due = if sleep_test && ready + SLEEP_TEST_AFTER > now() { ready + SLEEP_TEST_AFTER } else { f64::INFINITY };
        let power_test_due = power_test.as_ref().map_or(f64::INFINITY, |t| t.due());
        let next = [next_minute, next_house, tick_due, state_due, keys.due(), usbc_due, charge_control.due(), sleep_test_due, empty_again, power_test_due].into_iter().fold(f64::INFINITY, f64::min);
        let wait = ((next - now()) * 1000.0).ceil().clamp(0.0, if busy { 250.0 } else { HOUSEKEEPING * 1000.0 });
        unsafe { libc::poll(p.as_mut_ptr(), p.len() as libc::nfds_t, wait as libc::c_int) };
        let timed = now() >= next;
        let woken = p[4].revents & libc::POLLIN != 0;
        if woken {
            let _ = main_wake_pipe().map(|w| raw_read(&w.0, &mut [0; 4096]));
        }
        let usbc_changed = p[3].revents & libc::POLLIN != 0;
        if let Some(line) = usbc_irq.as_ref().filter(|_| usbc_changed) {
            line.take();
        }
        let mut charger_changed = false;
        if p[5].revents != 0 {
            match charger_irq.as_mut().map(dumbfw::read_events) {
                Some(Ok(events)) => charger_changed = events.iter().any(|e| e.kind == sys::EV_KEY && e.code == sys::KEY_BATTERY && e.value == 1),
                // Then each minute, as without it.
                Some(Err(e)) if e.kind() != std::io::ErrorKind::WouldBlock => {
                    say!("charger: interrupt lost: {e}");
                    (charger_irq, charger_changed) = (None, true);
                }
                _ => {}
            }
        }
        if p[6].revents & libc::POLLIN != 0 {
            stick_check |= uevents.as_ref().is_some_and(|u| u.take_block());
        }
        let minute = now() >= next_minute;
        if minute {
            next_minute = dumbfw::next_beat(now(), MINUTE);
        }
        if p[0].revents & libc::POLLIN != 0 {
            let mut buf = [0u8; 4 * 12]; // struct usb_functionfs_event: 8-byte setup, type, 3 pad
            let n = raw_read(&ep0, &mut buf).unwrap_or(0);
            for ev in buf[..n].chunks_exact(12) {
                match ev[8] {
                    4 => usb::handle_setup(&ep0, &ev[..8]), // FUNCTIONFS_SETUP
                    2 => {
                        // FUNCTIONFS_ENABLE
                        say("usb connected");
                        let mut st = fw().state.lock().unwrap();
                        st.usb_asleep = false;
                        if !st.hosts.connected(Target::Usb) {
                            drop(st); // set_usb takes the lock itself
                            keys.set_usb(&mut Real, true, usb_takes_over(now() - ready, cable_at_start));
                            st = fw().state.lock().unwrap();
                        }
                        st.send_usb_keys(); // a report from before may still have been waiting
                        (usb_up, usb_changed) = (true, now());
                    }
                    3 => {
                        // FUNCTIONFS_DISABLE
                        say("usb disconnected");
                        (usb_up, usb_changed) = (false, now());
                    }
                    e @ (5 | 6) => fw().state.lock().unwrap().note_usb_asleep(e == 5), // SUSPEND, RESUME
                    _ => {}
                }
            }
        }
        // Before the keypad: a button let go must not count as held along with a later key.
        if p[2].revents & (libc::POLLERR | libc::POLLHUP) != 0 {
            buttons = None;
            keys.forget_buttons();
        }
        if p[2].revents & libc::POLLIN != 0 {
            for ev in buttons.as_mut().map(|b| dumbfw::read_events(b).unwrap_or_default()).unwrap_or_default() {
                if ev.kind == EV_SYN && ev.code == SYN_DROPPED {
                    keys.forget_buttons();
                }
                let scan = BUTTONS.iter().find(|b| b.0 == ev.code && keys.map[b.1] != 0).map(|b| b.1);
                if let Some(scan) = scan.filter(|_| ev.kind == EV_KEY && ev.value != 2) {
                    if ev.value == 1 {
                        say!("button {}", sys::key_name(ev.code));
                    }
                    keys.handle_scan(&mut Real, scan, ev.value != 0, ev.time);
                }
            }
        }
        if p[1].revents & (libc::POLLERR | libc::POLLHUP) != 0 {
            keypad = None;
            keys.release_all(&mut Real);
            confirm_down = false;
        }
        if p[1].revents & libc::POLLIN != 0 {
            for ev in keypad.as_mut().map(|k| dumbfw::read_events(k).unwrap_or_default()).unwrap_or_default() {
                match (ev.kind, ev.code) {
                    (EV_MSC, MSC_SCAN) => keys.handle_scan(&mut Real, (ev.value & 0x7f) as usize, ev.value & 0x80 != 0, ev.time),
                    (EV_KEY, KEY_BRL_DOT8 | KEY_ENTER) => (confirm_down, confirm_since) = (ev.value != 0, ev.time),
                    (EV_SYN, SYN_DROPPED) => {
                        say("keypad events lost");
                        keys.release_all(&mut Real);
                        confirm_down = false;
                    }
                    _ => {}
                }
            }
        }
        let held = keys.held(&mut Real, now());
        match held {
            Some(Held::Upgrade) => upgrade(model, route),
            Some(Held::PowerOff) if is_reader => power_off(messages::POWER_OFF, route),
            _ => {}
        }
        {
            let mut st = fw().state.lock().unwrap();
            if st.message.as_ref().is_some_and(|m| m.over(now())) {
                st.message = None;
                keys.view_changed = true;
            }
            if st.hosts.pairing_due(now()) {
                st.stop_pairing();
            }
            if st.hosts.pairing() {
                st.activity();
                if now() >= st.pairing_echo {
                    st.cues.push(sound::Cue::PairingEcho);
                    st.pairing_echo = now() + sound::PAIRING_ECHO;
                }
            }
            if st.hosts_due.is_some_and(|t| now() >= t) {
                st.hosts_due = None;
                std::thread::spawn(save_hosts);
            }
            if st.sleep.due(now()) {
                st.cells_off();
            }
        }
        let asked = fw().state.lock().unwrap().asked.take();
        if let Some(what) = asked {
            say!("shown: details: {what:?}");
            let facts = match what {
                Switch::Battery => status::battery_facts(battery(gauge.as_ref()).map(scaled_charge), gauge.as_ref().and_then(|g| sys::i2c_read_word(g, 2))),
                Switch::Charger => charger::facts(|reg| charger.as_ref().and_then(|c| sys::i2c_read_byte(c, reg)), charge_off_pin.is_some() && !charge_on),
                _ => model_facts(),
            };
            fw().state.lock().unwrap().details(&facts);
        }
        // The Bluetooth thread sleeps until its own timers or until told that this changed.
        let wanted = bthid::Reader::wanted(&Bluetooth);
        if last_wanted.as_ref() != Some(&wanted) {
            last_wanted = Some(wanted);
            bthid::wake();
        }
        let connected = fw().state.lock().unwrap().hosts.connected(Target::Usb);
        if connected && !usb_up && now() - usb_changed >= 0.5 {
            keys.set_usb(&mut Real, false, false);
        }
        if usb_up != beeped_up && now() - usb_changed >= 0.5 {
            beeped_up = usb_up;
            beep(if usb_up { sound::Cue::UsbConnected } else { sound::Cue::UsbDisconnected });
        }
        let cues = std::mem::take(&mut fw().state.lock().unwrap().cues);
        cues.into_iter().for_each(&beep);
        // Exit: to stock. Without a known Home, dot 8 or Enter.
        let exit = held == Some(Held::Exit) || (!home_known && confirm_down && now() - confirm_since >= 5.0);
        if is_reader && fw().state.lock().unwrap().sleep.off_due(now()) {
            say("no activity since the cells went off: switching off");
            power_off(messages::POWER_OFF, route);
        }
        // With no keypad and no buttons there is no way to leave, so go back to stock.
        let no_input = keypad.is_none() && buttons.is_none() && now() >= 20.0;
        if no_input && is_reader {
            say("no keypad or buttons 20 s after boot");
            announce(messages::NO_KEYS);
            msleep(3000);
        }
        if is_reader && (exit || no_input) {
            announce(messages::REBOOTING);
            finish_up();
            sys::sync();
            sys::reboot();
        }
        // Without its interrupt line on every pass, to notice a quick change of cables; with
        // it when it fires or a step is due, and each minute to be safe.
        if is_reader && (usbc_irq.is_none() || usbc_changed || minute || now() >= usbc_due || (usbc_retry && now() >= next_house)) {
            let (mut a, offer) = tusb_read(tusb.as_ref(), usbc_irq.is_some(), usbc_known);
            // One failed read is not a cable change, and would hold off deep sleep and the
            // empty battery until the next read.
            usbc_retry = a < 0 && last_attach >= 0;
            if usbc_retry {
                a = last_attach;
                // Not the old offer: after 10 s unreadable the charger drops it.
                usbc_offer = None;
            } else {
                usbc_offer = offer;
            }
            if let (Some(d), Some(chip)) = (device_only.as_mut(), tusb.as_ref()) {
                match d.step(now(), a, sys::i2c_read_byte(chip, usbc::REG_CONTROL)) {
                    usbc::Step::Nothing => {}
                    usbc::Step::SetMode(v) => say!("USB-C: device only: {:?}", sys::i2c_write_byte(chip, usbc::REG_CONTROL, v)),
                    step @ (usbc::Step::LetGo | usbc::Step::Reconnect) => {
                        let off = step == usbc::Step::LetGo;
                        let r = usbc_termination(chip, off);
                        say!("USB-C: host, {} the cable for the device-only mode: {r:?}", if off { "letting go of" } else { "taking back" });
                    }
                }
            } else if let Some(chip) = tusb.as_ref().filter(|_| role_check.step(now(), a, Path::new(usbc::HOST_PORT).exists())) {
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
                // The UDC has no VBUS line, so its pull-up follows the USB-C chip: a PC connects
                // anew with each cable, and a charger is never taken for one.
                if a >= 0 {
                    if let Err(e) = usb::soft_connect(a == 2) {
                        say!("USB: {}: {e}", if a == 2 { "connect" } else { "disconnect" });
                    }
                }
                // The cable is gone, so no settling time: beep now.
                if a == 0 && usb_up {
                    (usb_up, usb_changed) = (false, 0.0);
                    keys.set_usb(&mut Real, false, false);
                }
                last_attach = a;
            }
        }
        // On the beat: input devices that came late, the idle log.
        let house = now() >= next_house;
        if house {
            next_house = dumbfw::next_beat(now(), HOUSEKEEPING);
            if keypad.is_none() {
                keypad = dumbfw::open_input(dumbfw::KEYPAD_NAME);
                if keypad.is_some() {
                    say("keypad opened");
                }
            }
            if buttons.is_none() {
                buttons = dumbfw::open_input(dumbfw::BUTTONS_NAME);
                if buttons.is_some() {
                    say("buttons opened");
                }
            }
            idle.step(now());
            stick_check |= uevents.is_none();
        }
        // A stick plugged in later gets the whole session's log, so what happened while a
        // PC was connected can be read too.
        if is_reader && std::mem::take(&mut stick_check) {
            if !dumbfw::any_usb_disk() {
                log_saved = false;
            } else if !log_saved && dumbfw::mount_stick() {
                save_stick_log(&format!("{STICK}/dumbfw-log.txt"), "session");
                trace_if_asked();
                let marker = format!("{STICK}/dumbfw-power-test");
                let wanted = Path::new(&marker).exists();
                // On a charger there is no drain to measure; its last read can be a minute old,
                // so it is read here. Deleting the marker makes the test run once.
                let start_test = wanted && !charge_state(charger.as_ref()).is_some_and(|c| c.1) && fs::remove_file(&marker).is_ok();
                sys::umount(STICK);
                sys::sync();
                log_saved = true;
                if start_test {
                    let test = PowerTest::new(now(), power_test::HALF);
                    power_test_state(Some(&test.wanted()));
                    power_test = Some(test);
                    notice(messages::POWER_TEST_STARTED);
                } else if wanted {
                    notice(messages::UNPLUG_CHARGER);
                } else {
                    notice(messages::LOG_SAVED);
                }
            }
        }
        // Battery and charger: each minute, when the status line that has them appears, on the
        // interrupts, for the charger's report, and again soon when the battery seems empty.
        let shows = fw().state.lock().unwrap().shows(0);
        let appeared = shows && !first_line_shown;
        first_line_shown = shows;
        let chips = minute || appeared || usbc_changed || charger_changed || now() >= charge_control.due() || now() >= empty_again;
        if chips {
            let raw = battery(gauge.as_ref());
            let charge = raw.map(scaled_charge);
            // Unreadable: not empty either, or this pass would come again at once.
            if charge.is_none() {
                empty_since = None;
            }
            if let (Some(b), Some(raw)) = (charge, raw) {
                if last_battery != Some(b) {
                    say!("battery {b}%");
                    last_battery = Some(b);
                }
                // Stop cleanly before the battery's own protection cuts power, after two reads
                // in a row; not while a cable may be charging it.
                empty_since = if battery_empty(raw) && last_attach == 0 { empty_since.or(Some(now())) } else { None };
                if empty_since.is_some_and(|t| now() - t >= EMPTY_AGAIN) {
                    power_off(messages::BATTERY_EMPTY, route);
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
            if let Some(chip) = charger.as_ref().filter(|_| model.is_bi40x()) {
                let offer = if last_attach == 2 && usbc_known { usbc_offer } else { None };
                for line in charge_control.step(&mut I2cChip(chip), now(), (last_attach, offer), minute, charger_changed) {
                    say(&line);
                }
            }
            let charger_now = charge_state(charger.as_ref());
            power_now = charger_now.map(|c| c.1);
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
            let mut st = fw().state.lock().unwrap();
            st.info.battery = charge;
            st.info.power = match charger_now {
                Some((1 | 2, _)) => Power::Charging,
                Some((_, true)) => Power::Idle,
                _ => Power::None,
            };
            if st.info.power == Power::Charging {
                st.sleep.charging(now());
            }
        }
        // Not without the interrupt: the power is then known up to a minute late.
        let cue = charger_cue.step(now(), power_now.filter(|_| charger_irq.is_some()), usb_up);
        if let Some(cue) = cue {
            notice(if cue == sound::Cue::ChargerIn { messages::CHARGER_CONNECTED } else { messages::CHARGER_DISCONNECTED });
            beep(cue);
        }
        settling = (connected && !usb_up) || usb_up != beeped_up || charger_cue.waiting();
        let gauge_word = |reg| gauge.as_ref().and_then(|f| sys::i2c_read_word(f, reg));
        let step_over = power_test.as_ref().is_some_and(|t| t.over(now()));
        if let Some(t) = power_test.as_mut().filter(|t| t.sample_due(now())) {
            t.sample(now(), gauge_word(0x02));
        }
        // Raw gauge words for measuring drain without a meter: 0x04 in 1/256 %, 0x02 the cell
        // voltage. Each minute and when the state changes, or one per step while the power test
        // switches a load.
        let switching = power_test.as_ref().is_some_and(|t| t.load().is_some());
        let state = {
            let st = fw().state.lock().unwrap();
            let bt_host = (0..hosts::SLOTS).any(|n| st.hosts.connected(Target::Slot(n)));
            (st.sleep.asleep(), st.bluetooth, bt_host, st.hosts.pairing(), last_attach, last_power)
        };
        let state_changed = last_state.replace(state) != Some(state);
        if gauge.is_some() && (step_over || (minute || state_changed) && !switching) {
            let (asleep, bt, bt_host, pairing, attach, power) = state;
            let label = power_test.as_ref().map_or("off", |t| t.label());
            // scripts/drain.py reads these lines: keep the words first and the state as key=value.
            let word = |reg| gauge_word(reg).map_or("----".into(), |v| format!("{v:04x}"));
            say!(
                "gauge 02={} 04={} asleep={asleep} bt={bt:?} bt_host={bt_host} pairing={pairing} attach={attach} power={power:?} test={label}",
                word(0x02), word(0x04)
            );
        }
        if is_reader && (step_over || minute && !switching) {
            say(&wakeups.report(now()));
        }
        if let Some(t) = power_test.as_mut().filter(|_| step_over) {
            if let Some((_, name, on)) = t.load() {
                say!("volts load={name} on={on} power={last_power:?} 02={}", t.volts());
            }
            if let Some(stop) = cpu_load.take() {
                stop.store(true, Ordering::Relaxed);
            }
            // A stick left in gets the log after each load, in case the battery runs out before the end.
            let load_done = t.load_done();
            let more = t.next(now());
            if !more {
                say("power test: done");
            }
            let saved = load_done && log_to_stick("power test");
            if more {
                let wanted = t.wanted();
                say!("power test: {} {}", t.label(), if t.load().is_some_and(|l| l.2) { "on" } else { "off" });
                power_test_state(Some(&wanted));
                cpu_load = wanted.cpu.then(power_test::keep_cpu_busy);
            } else {
                power_test = None;
                // All saved: off, so nobody comes back to an empty battery.
                if saved {
                    power_off(messages::POWER_TEST_DONE, route);
                }
                power_test_state(None);
                notice(messages::POWER_TEST_DONE);
            }
        }
        if power_test.as_ref().is_some_and(|t| t.wanted().cells) {
            fw().state.lock().unwrap().activity(); // no sleep timeout
        }
        {
            let mut st = fw().state.lock().unwrap();
            if !st.sleep.asleep() {
                st.bluetooth_back();
            }
        }
        // Looked at on every pass, as a cable, a stick and Bluetooth each wake the loop. Not
        // with a cable: the PC would lose the reader, and the battery doesn't drain.
        if let Some(rtc) = rtc.as_ref().filter(|_| power_now == Some(false)) {
            let (due, busy) = {
                let st = fw().state.lock().unwrap();
                (st.sleep.deep_due(now()), st.bluetooth_busy.is_some())
            };
            let test = sleep_test && last_attach != 2 && now() - ready >= SLEEP_TEST_AFTER;
            if !busy && (test || due && last_attach == 0 && !dumbfw::any_usb_disk()) {
                // Closed, or the kernel keeps asking it for keys; opened again right after.
                keypad = None;
                keys.release_all(&mut Real);
                if test {
                    sleep_test = false;
                    test_deep_sleep(rtc, gauge.as_ref());
                } else {
                    deep_sleep(rtc, gauge.as_ref());
                }
                next_house = 0.0;
                continue;
            }
        }
        // After any timer, interrupt or wake-up too: that also retries a failed write.
        if std::mem::take(&mut keys.view_changed) || timed || chips || woken {
            let mut st = fw().state.lock().unwrap();
            st.info.joined ^= now() >= next_tick;
            next_tick = now() + clock::until_next_second();
            st.wrong_role = last_attach == 1 && !dumbfw::any_usb_disk(); // right for a stick
            st.info.clock = st.settings.utc_offset.and_then(clock::local);
            st.refresh();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What goes to the hosts for a key: only the report that it changes.
    #[test]
    fn keyboard_and_braille_reports() {
        const DOT1: u8 = 2;
        const A: u8 = KEYBOARD + 4;
        let ((braille, _), (keyboard, usb)) = (mpsc::channel(), mpsc::channel());
        let fake = || Shared::new(Settings::default(), Sleep::new(None, None, 0.0));
        let _ = FW.set(Fw { state: Mutex::new(fake()), display: None, report_desc: Vec::new(), braille, keyboard: Some(keyboard), product: "" });
        let mut st = fake();
        for (slot, address) in ["one", "two"].into_iter().enumerate() {
            st.hosts.start_pairing(slot, 0.0);
            st.hosts.paired(address, address, LinkKey { value: [0; 16], kind: 0, pin_len: 0 });
        }
        st.hosts.select(Target::Slot(0));
        let sent = |st: &mut Shared| std::mem::take(&mut st.key_reports).into_iter().map(|(to, r)| (to, r[0], r[1..].iter().any(|&b| b != 0))).collect::<Vec<_>>();
        let expect = |to: &str, id, down| (to.to_string(), id, down);
        // The first time both, so that the device knows of each what is down.
        st.count_key(A, true);
        assert_eq!(sent(&mut st), [expect("one", hid::REP_KEYS, false), expect("one", REP_KEYBOARD, true)]);
        st.count_key(DOT1, true);
        assert_eq!(sent(&mut st), [expect("one", hid::REP_KEYS, true)]);
        st.count_key(A, false);
        assert_eq!(sent(&mut st), [expect("one", REP_KEYBOARD, false)]);
        st.count_key(A, true);
        sent(&mut st);
        // Another slot: the device that has keys down gets both released.
        st.hosts.select(Target::Slot(1));
        st.pressed = [0; 256];
        st.send_bluetooth_keys();
        assert_eq!(sent(&mut st), [expect("one", hid::REP_KEYS, false), expect("one", REP_KEYBOARD, false)]);
        st.count_key(A, true);
        assert_eq!(sent(&mut st), [expect("two", hid::REP_KEYS, false), expect("two", REP_KEYBOARD, true)]);
        st.count_key(A, false);
        assert_eq!(sent(&mut st), [expect("two", REP_KEYBOARD, false)]);
        // USB: only while it is connected, awake and in use, and every change in order.
        assert!(usb.try_recv().is_err());
        st.hosts.select(Target::Usb);
        st.count_key(A, true);
        assert!(usb.try_recv().is_err());
        st.count_key(A, false);
        st.hosts.set_connected(Target::Usb, true);
        for (code, down) in [(A + 1, true), (A, true), (A + 1, false), (A, false)] {
            st.count_key(code, down);
        }
        assert_eq!(usb.try_iter().map(|r| [r[2], r[3]]).collect::<Vec<_>>(), [[5, 0], [4, 5], [4, 0], [0, 0]]);
        assert!(st.key_reports.is_empty());
    }

    #[test]
    fn charge_scaled_and_rounded() {
        assert_eq!(scaled_charge(0), 0);
        // 58.5% raw (the gauge before a deep sleep): 68.4%.
        assert_eq!(scaled_charge(0x3a80), 68);
        // 85.5% raw is already full; never over 100.
        assert_eq!(scaled_charge(0x5580), 100);
        assert_eq!(scaled_charge(0xffff), 100);
        // Every percent is reached: no steps of two.
        let shown: std::collections::BTreeSet<u8> = (0..=0x5600u16).map(scaled_charge).collect();
        assert_eq!(shown.len(), 101);
    }

    #[test]
    fn empty_below_a_raw_three_percent() {
        assert!(battery_empty(0x02ff));
        assert!(!battery_empty(0x0300));
    }

    #[test]
    fn connections_told_unless_the_firmware_switches_the_chip() {
        let work = |by| Some(ChipWork { text: "", by });
        assert!(tells_user(None), "a host leaving by itself");
        assert!(tells_user(work(By::User)), "bluetooth switched by the user");
        assert!(!tells_user(work(By::Firmware)), "deep sleep: the cells stay off, and quiet");
    }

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
