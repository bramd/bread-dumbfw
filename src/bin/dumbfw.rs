// SPDX-License-Identifier: MIT
//! Dumb firmware: makes the reader a USB and Bluetooth HID braille display speaking HumanWare's
//! HID protocol, as BRLTTY's "hw" driver and NVDA's brailliantB driver expect it.
//!
//! As PID 1 on the reader it also does the init duties; as a normal program (the QEMU test)
//! it only bridges the gadget.

use dumbfw::hid::{self, Protocol, REP_CELLS, REP_KEEP_AWAKE, REP_STANDARD};
use dumbfw::sys::{self, raw_read, EV_KEY, EV_MSC, EV_SYN, KEY_BRL_DOT8, KEY_OK, KEY_POWER, KEY_VOLUMEDOWN, KEY_VOLUMEUP, MSC_SCAN, SYN_DROPPED};
use dumbfw::btchip;
use dumbfw::bthid;
use dumbfw::charging::{self, Charge, ChargerChip};
use dumbfw::rt9428::Rt9428;
use dumbfw::tusb320::Tusb320;
use dumbfw::hosts::{self, Hosts, Target};
use dumbfw::keys::{thumb_forward, types, Firmware, Held, Keys, Press, DOTS, HOME_CODE, KEYBOARD, KEYPAD_SCANS, MODIFIERS, POWER_CODE, ROUTING_KEYS, VOLUME_DOWN_CODE, VOLUME_UP_CODE};
use dumbfw::messages::{self, Message, Text};
use dumbfw::settings::{self, Settings};
use dumbfw::sleep::{self, Sleep};
use dumbfw::sound::Route;
use dumbfw::status::{self, Info, Link, Power, Switch};
use dumbfw::wakeups::Wakeups;
use dumbfw::{cells, clock, emmc, msleep, now, say, say_seldom, sound, STICK};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::sync::{mpsc, Mutex, OnceLock};

#[path = "dumbfw/battery.rs"]
mod battery;
#[path = "dumbfw/bluetooth.rs"]
mod bluetooth;
#[path = "dumbfw/cable.rs"]
mod cable;
#[path = "dumbfw/clock_edit.rs"]
mod clock_edit;
#[path = "dumbfw/input.rs"]
mod input;
#[path = "dumbfw/install.rs"]
mod install;
#[path = "dumbfw/measure.rs"]
mod measure;
#[path = "dumbfw/shutdown.rs"]
mod shutdown;
#[path = "dumbfw/slots.rs"]
mod slots;
#[path = "dumbfw/stick.rs"]
mod stick;
#[path = "dumbfw/usb.rs"]
mod usb;

struct Model {
    eeprom: &'static str, // the name in model.rs
    pid: u16,
    product: &'static str, // Bluetooth product names NVDA matches; harmless over USB
    short: &'static str,   // on the first status line of 40-cell models
    sound: Route,
}

impl Model {
    fn is_bi40x(&self) -> bool {
        self.eeprom == "_HWBI40"
    }
}

const MODELS: &[Model] = &[
    Model { eeprom: "_HWBI40", pid: 0xc131, product: "Brailliant BI 40X", short: "BI 40X", sound: Route::Rt5640 },
    Model { eeprom: "_HWBI20", pid: 0xc141, product: "Brailliant BI 20X", short: "", sound: Route::Da7213 },
    Model { eeprom: "_APHQT40", pid: 0xc111, product: "APH Mantis Q40", short: "Mantis", sound: Route::Piezo },
    Model { eeprom: "_HWQT40", pid: 0xc111, product: "APH Mantis Q40", short: "Mantis", sound: Route::Piezo }, // the PID that NVDA and BRLTTY know
    Model { eeprom: "_APHBT20", pid: 0xc101, product: "APH Chameleon 20", short: "", sound: Route::Da7213 },
    Model { eeprom: "_HWBT20", pid: 0xc121, product: "Humanware BrailleOne", short: "", sound: Route::Da7213 },
    Model { eeprom: "_NLSBR20", pid: 0xce01, product: "NLS eReader Humanware", short: "", sound: Route::Piezo },
];

struct Shared {
    pressed: [u8; 256], // for the active host: scans held, by the key map's code (two space bars share 10)
    usb_asleep: bool,   // the host suspended the bus
    cues: Vec<sound::Cue>, // for the main loop to play
    hosts: Hosts,       // USB is connected once a host has configured us, short drops ignored
    saving: slots::Saving, // of the slots and which one is active
    pressed_on: Target, // what was active at the last key press
    on_status: bool,    // Home: the status line, though connected
    line: usize,        // of the status lines
    clock_edit: Option<clock_edit::ClockEdit>, // only on the clock line
    message: Option<Message>,
    asked: Option<Switch>,          // the main loop has the chips that know the details
    shown: Option<[u8; 40]>,
    display_failed: bool,           // the last write
    display_retry: (f64, f64),      // after a failed write: when to try again, and the wait after that
    wrong_role: bool,               // of the USB-C port
    info: Info,
    settings: Settings,
    bluetooth: bluetooth::State,
    sleep: Sleep,
}

impl Shared {
    fn new(settings: Settings, sleep: Sleep) -> Shared {
        Shared {
            pressed: [0; 256],
            usb_asleep: false,
            cues: Vec::new(),
            hosts: Hosts::default(),
            saving: slots::Saving::default(),
            pressed_on: Target::Usb,
            on_status: false,
            line: 0,
            clock_edit: None,
            message: None,
            asked: None,
            shown: None,
            display_failed: false,
            display_retry: (0.0, 1.0),
            wrong_role: false,
            info: Info::default(),
            settings,
            bluetooth: bluetooth::State::default(),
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

    fn due(&self) -> f64 {
        // Asleep, the cells aren't written, so no retry either.
        let retry = if self.display_failed && !self.sleep.asleep() { self.display_retry.0 } else { f64::INFINITY };
        let message = self.message.as_ref().map_or(f64::INFINITY, Message::until);
        let echo = if self.hosts.pairing() { self.bluetooth.pairing_echo } else { f64::INFINITY };
        [self.sleep.due_at(now()), self.hosts.look_at(now()), self.hosts.pairing_ends(), echo, self.saving.due_at(), retry, message].into_iter().fold(f64::INFINITY, f64::min)
    }

    fn shows(&self, line: usize) -> bool {
        !self.sleep.asleep() && self.message.as_ref().is_none_or(|m| m.over(now())) && !self.host_view() && self.line == line
    }

    /// Whether they need a refresh each second: for the running clock, or the symbol while pairing.
    fn ticks(&self) -> bool {
        self.shows(status::CLOCK_LINE) || (self.shows(0) && self.hosts.pairing())
    }

    /// After `Sleep` said so.
    fn cells_off(&mut self) {
        (self.message, self.clock_edit) = (None, None);
        say("cells: asleep");
        if let Err(e) = cells_power_off() {
            // At least the pins down.
            say!("cells_off failed: {e}");
            if let Some(mut d) = fw().display.as_ref() {
                let _ = d.write_all(&[0; 40][..cells()]);
            }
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
        (self.on_status, self.line, self.clock_edit) = (on_status, 0, None);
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

    fn notice(&mut self, text: Text) {
        self.notice_of(text, "", "");
    }

    /// Of a slot, a device or both. The device's name isn't logged.
    fn notice_of(&mut self, text: Text, slot: &str, device: &str) {
        let logged = text.fill(slot, "...");
        let Some(message) = Message::notice(self.message.as_ref(), text.group, text.fill(slot, device), now()) else {
            return say!("not shown now: {logged}");
        };
        if message.stays() {
            self.wake();
        }
        self.put_message(message);
        say!("shown: {logged}");
    }

    fn change(&mut self, item: settings::Item, set: impl FnOnce(&mut Settings), text: fn(&Settings) -> Text) {
        set(&mut self.settings);
        self.notice(text(&self.settings));
        save(item);
    }

    /// 0 is never, here and below.
    #[cfg_attr(not(test), expect(dead_code, reason = "for the menu to come"))]
    fn set_sleep_minutes(&mut self, minutes: u32) {
        let minutes = minutes.min(settings::MAX_SLEEP_MINUTES);
        self.sleep.timeout = sleep::after(minutes);
        self.change(settings::SLEEP, |s| s.sleep_minutes = minutes, Settings::sleep_text);
    }

    #[cfg_attr(not(test), expect(dead_code, reason = "for the menu to come"))]
    fn set_off_hours(&mut self, hours: u32) {
        let minutes = 60 * hours.min(settings::MAX_OFF_HOURS);
        self.sleep.off_after = sleep::after(minutes);
        self.change(settings::POWER_OFF, |s| s.off_minutes = minutes, Settings::off_text);
    }

    fn put_message(&mut self, message: Message) {
        self.activity();
        self.message = Some(message);
        self.refresh();
        wake_main(); // for the time it ends
    }

    /// Facts about the reader. Not logged, as they can have the name of a device or the serial number.
    fn details(&mut self, facts: &[String]) {
        if !self.message.as_ref().is_some_and(Message::stays) {
            self.put_message(Message::details(facts, now()));
        }
    }

    fn switch_at(&self, code: u8) -> Option<Switch> {
        let switch = self.info.switch_at(self.line, (code - ROUTING_KEYS.start()) as usize, cells());
        switch.or(self.clock_edit.as_ref().map(|_| Switch::ClockField(None)))
    }

    /// Any other key pressed on the status; returns whether that changed what it shows.
    fn status_key(&mut self, code: u8) -> bool {
        let Some(forward) = thumb_forward(code) else { return false };
        if self.clock_edit.is_some() {
            self.step_clock(forward);
            return true;
        }
        self.line = (self.line + if forward { 1 } else { status::LINES - 1 }) % status::LINES;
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
        self.info.bluetooth = self.hosts.bluetooth(self.bluetooth.on == Some(true));
        (self.info.sound, self.info.perkins_off) = (self.settings.sound, self.settings.disable_perkins);
        let mut cells = match &self.message {
            Some(message) => dumbfw::text_cells(message.text()),
            None if self.host_view() => self.hosts.cells(),
            None => dumbfw::text_cells(&self.info.line(self.line, cells())),
        };
        if self.message.is_none() {
            self.mark_clock_field(&mut cells);
        }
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
    media: mpsc::Sender<Vec<u8>>,
    product: &'static str,
}

static FW: OnceLock<Fw> = OnceLock::new();

fn fw() -> &'static Fw {
    FW.get().expect("firmware state")
}

fn notice(text: Text) {
    fw().state.lock().unwrap().notice(text);
}

/// Saves a setting as it is by then, and says so when that fails: it still holds then.
fn save(item: settings::Item) {
    settings::save(item, || fw().state.lock().unwrap().settings, || notice(messages::SAVE_SETTING_FAILED));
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

/// How long to wait in poll: rounded up, or it would wake too early again and again.
fn wait_ms(seconds: f64, busy: bool) -> libc::c_int {
    (seconds * 1000.0).ceil().clamp(0.0, if busy { 250.0 } else { HOUSEKEEPING * 1000.0 }) as libc::c_int
}

fn feed_watchdog() {
    if let Some(w) = WATCHDOG.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        let _ = w.write_all(b"\0");
    }
}

/// The host sent a report in a protocol. Its keys go out in that one from now on. Reading a
/// report doesn't count: a host may read all of them, whatever it speaks.
fn heard(from: Target, protocol: Protocol) {
    let mut st = fw().state.lock().unwrap();
    if !st.hosts.heard(from, protocol) {
        return;
    }
    say!("{}: the host speaks the {} protocol", from.name(), protocol.name().text);
    // Keys that are down go again, in this protocol.
    if from == Target::Usb { st.send_usb_keys() } else { st.send_bluetooth_keys() }
}

fn handle_output(from: Target, feature: bool, r: &[u8]) {
    if let Some(protocol) = r.first().copied().and_then(Protocol::of) {
        heard(from, protocol);
    }
    let n = cells();
    let (offset, data) = match (feature, r) {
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
            // Only for the log.
            return say!("{}: {}", from.name(), hid::screen_reader(identifier));
        }
        (_, [REP_KEEP_AWAKE, ..] | []) => return,
        (_, [id, ..]) => return say_seldom!("ignored {} report {id} ({} bytes)", if feature { "feature" } else { "output" }, r.len()),
    };
    let mut st = fw().state.lock().unwrap();
    if from == Target::Usb {
        st.note_usb_asleep(false); // in case the resume event was missed
    }
    let new = st.hosts.write(from, offset, data);
    if st.host_view() && st.hosts.active() == from {
        if new {
            st.activity();
        }
        st.refresh();
    }
}

/// The keys' way into the firmware.
struct Real;

impl Real {
    /// Not with the firmware's lock held.
    fn switch(&mut self, switch: Switch) {
        match switch {
            Switch::Connection => drop(std::thread::spawn(bluetooth::show_connection)), // the chip may take a while
            Switch::Model | Switch::Battery | Switch::Charger => fw().state.lock().unwrap().asked = Some(switch),
            Switch::Bluetooth => {
                let on = fw().state.lock().unwrap().bluetooth.on == Some(true);
                self.set_bluetooth(!on);
            }
            Switch::Sound => self.set_sound(!sound_on()),
            Switch::Keyboard => self.toggle_perkins(),
            Switch::DaylightSaving => fw().state.lock().unwrap().change(settings::DST, |s| s.dst ^= true, Settings::dst_text),
            Switch::ClockField(field) => fw().state.lock().unwrap().set_clock_field(field),
        }
    }
}

impl Firmware for Real {
    fn key_down(&mut self) -> (bool, bool) {
        let mut st = fw().state.lock().unwrap();
        st.pressed_on = st.hosts.active();
        (st.sleep.asleep(), st.activity())
    }

    fn call_host(&mut self) {
        fw().state.lock().unwrap().call_host();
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

    fn home(&mut self) {
        let mut st = fw().state.lock().unwrap();
        st.message = None;
        if st.clock_edit.is_some() {
            return st.set_clock_field(None);
        }
        let on_status = st.host_view();
        st.show(on_status);
    }

    fn show_host(&mut self) {
        fw().state.lock().unwrap().show(false);
    }

    fn select(&mut self, target: Target, settle: bool) {
        slots::select(target, if settle { messages::NOTICE } else { 0.0 });
    }

    fn step(&mut self, up: bool) -> Target {
        let st = fw().state.lock().unwrap();
        // Without Bluetooth only USB is there.
        if st.bluetooth.on.is_none() { Target::Usb } else { st.hosts.step(up) }
    }

    fn usb_connected(&mut self, connected: bool) -> (bool, bool) {
        let mut st = fw().state.lock().unwrap();
        st.hosts.set_connected(Target::Usb, connected);
        (st.hosts.active() == Target::Usb, connected && st.hosts.usb_may_take_over())
    }

    fn pair(&mut self, slot: usize) {
        bluetooth::pair(slot);
    }

    fn empty_slot(&mut self) {
        let mut st = fw().state.lock().unwrap();
        let active = st.hosts.active();
        if active != st.pressed_on {
            return; // another device took over while the keys were held
        }
        let Target::Slot(slot) = active else { return st.notice(messages::CONN_NO_SLOT) };
        if !st.hosts.empty(slot) {
            return st.notice_of(messages::CONN_ALREADY_EMPTY, active.name(), "");
        }
        st.save_hosts();
        st.show(false);
        st.connection_notice();
    }

    fn set_bluetooth(&mut self, on: bool) {
        bluetooth::set(on);
    }

    fn set_sound(&mut self, on: bool) {
        let mut st = fw().state.lock().unwrap();
        st.change(settings::SOUND, |s| s.sound = on, Settings::sound_text);
        st.cues.push(sound::Cue::SoundOn); // silent when it is off now
    }

    fn toggle_perkins(&mut self) {
        fw().state.lock().unwrap().change(settings::DISABLE_PERKINS, |s| s.disable_perkins ^= true, Settings::perkins_text);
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
        // Typing goes on under a message. But what is there can't be seen: a routing key only
        // takes it away, the thumb keys turn its pages, and other keys go nowhere.
        if let Some(message) = st.message.as_mut().filter(|m| !types(code) && !m.over(now())) {
            if ROUTING_KEYS.contains(&code) {
                st.message = None;
                return Press::Taken(true);
            }
            return Press::Taken(thumb_forward(code).is_some_and(|forward| message.turn_page(forward, now())));
        }
        if !st.host_view() {
            if !ROUTING_KEYS.contains(&code) {
                return Press::Taken(st.status_key(code));
            }
            let switch = st.switch_at(code);
            drop(st);
            if let Some(switch) = switch {
                self.switch(switch);
            }
            return Press::Taken(false);
        }
        st.count_key(code, true);
        Press::ToHost
    }

    fn release(&mut self, code: u8) {
        fw().state.lock().unwrap().count_key(code, false);
    }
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

fn sound_on() -> bool {
    fw().state.lock().unwrap().settings.sound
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

fn pick_model(forced: Option<&str>) -> Option<&'static Model> {
    let name = forced.or_else(|| dumbfw::model::name(&dumbfw::model::record()?))?;
    MODELS.iter().find(|m| m.eeprom == name)
}

fn main() {
    let is_reader = std::process::id() == 1;
    dumbfw::log_to("dumbfw", !is_reader);
    dumbfw::install_panic_hook(|| {
        btchip::cut_power();
        shutdown::usbc_to_stock();
    });
    let args: Vec<String> = std::env::args().collect();
    let arg = |name: &str| args.windows(2).find(|w| w[0] == name).map(|w| w[1].clone());
    if is_reader {
        if !dumbfw::reader_init() {
            say("unknown model or cell type, or unreadable EEPROM: back to stock");
            return sys::reboot();
        }
        if let Err(e) = sys::let_ram_sleep() {
            say!("the RAM stays awake: {e}");
        }
        // The BI 40X's codec driver needs 0.4 s to start, so it is a module: loading it
        // here, in the background, means the kernel didn't wait for it before init.
        std::thread::spawn(sound::load_drivers);
    }
    dumbfw::read_cells();
    let display = OpenOptions::new().write(true).open("/dev/brailledisplay").ok();
    let model = pick_model(arg("--model").as_deref()).expect("a known model");
    let mut keymap = arg("--keymap");

    // All stick I/O comes before the gadget is bound, so nothing on the USB side changes
    // while the stick is mounted: 1.9-4.3 s after init starts in the boot-time tests.
    let mut have_stick = false;
    let cmdline = fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let from_emmc = is_reader && emmc::booted_from_emmc(&cmdline);
    if from_emmc {
        // shortcut: from eMMC the built-in key map is used; a stick's map would need copying at install.
        say("booted from eMMC: no stick wait");
    } else if is_reader {
        have_stick = stick::wait();
        let stick_map = format!("{STICK}/dumbfw-keymap.txt");
        if !have_stick {
            say("no stick with the boottoprod marker: built-in key map, no log saved");
        } else if Path::new(&stick_map).exists() {
            keymap = Some(stick_map);
        }
    }
    let (mut keys, home_known) = input::load_keys(model, keymap);
    let settings = if is_reader { settings::load() } else { Settings::default() };
    // --sleep SECONDS and --off SECONDS are for the VM tests, which can't wait for minutes.
    let after = |name, minutes| arg(name).and_then(|s| s.parse().ok()).or(sleep::after(minutes));
    let sleep = Sleep::new(after("--sleep", settings.sleep_minutes), after("--off", settings.off_minutes), now());
    let shared = Shared::new(settings, sleep);
    let (braille, braille_reports) = mpsc::channel();
    let (keyboard, keyboard_reports) = mpsc::channel();
    let (media, media_reports) = mpsc::channel();
    let keyboard = keys.map.iter().any(|&c| (KEYBOARD..=*MODIFIERS.end()).contains(&c)).then_some(keyboard);
    let perkins = keys.map.iter().any(|c| DOTS.contains(c));
    let _ = FW.set(Fw { state: Mutex::new(shared), display, report_desc: hid::report_descriptor(cells()), braille, keyboard, media, product: model.product });
    // "NLS eReader Humanware" is one cell too long for its 20.
    let name = model.product.trim_end_matches(" Humanware");
    {
        let mut st = fw().state.lock().unwrap();
        (st.info.model, st.info.short, st.info.perkins) = (name, model.short, perkins);
    }
    // In the background: USB doesn't wait for it. No sound at start-up.
    let beeper = sound::start(model.sound);
    let beep = |cue| {
        if sound_on() {
            let _ = beeper.send(cue);
            // The BI 20X's sound keeps a clock on for 5 s, and the kernel won't sleep until it is off.
            fw().state.lock().unwrap().sleep.deep_again(10.0, now());
        }
    };
    let mut input = input::Input::open(home_known);
    let mut tests = measure::Tests::default();
    let (mut log_saved, mut installed) = (false, None);
    if have_stick {
        tests.ask_deep_sleep(STICK);
        stick::trace_if_asked();
        installed = install::emmc_job(model);
        log_saved = stick::save_log("boot");
        stick::unmount();
    }

    let ep0 = usb::start(model, braille_reports, keyboard_reports, media_reports);
    let mut cable = cable::Cable::open(is_reader && model.is_bi40x());
    if is_reader && model.is_bi40x() {
        shutdown::quiet_ds1337();
    }
    let mut battery = battery::Battery::open(is_reader, model.is_bi40x());
    say("ready");
    if let Some(text) = installed {
        notice(text);
    }
    say!("boot: {}", dumbfw::boot_stats());
    // --power-test SECONDS is for the VM test: starts it at once, with halves that long.
    tests.ready(now(), arg("--power-test").and_then(|s| s.parse().ok()));
    if is_reader {
        slots::load();
        bluetooth::set_up(model.is_bi40x());
    }
    let usb_events = ep0.map(usb::serve); // braille goes to the slots just loaded
    if usb_events.is_none() && have_stick {
        log_saved = stick::mounted(|| stick::save_log("usb failed")) == Some(true); // with the reason
    }
    if have_stick {
        notice(stick::log_message(log_saved));
    }
    if usb_events.is_none() {
        notice(messages::CONN_USB_FAILED); // the rest works without
    }

    let mut usb_link = usb::Link::default();
    let mut charger_cue = battery::ChargerCue::default();
    let (mut next_minute, mut next_house, mut next_tick) = (0.0, 0.0, 0.0);
    let mut wakeups = Wakeups::default();
    // Once more when Bluetooth has started too.
    let mut boot_stats_due = true;
    let mut last_state = None;
    let watchdog = sys::open_watchdog();
    say(if watchdog.is_some() { "watchdog on" } else { "no watchdog" });
    *WATCHDOG.lock().unwrap() = watchdog;
    let fd = |f: &Option<File>| f.as_ref().map_or(-1, |f| f.as_raw_fd());
    // Without USB it is no good boot: an image that broke it makes way for the one before.
    if from_emmc && usb_events.is_some() {
        std::thread::spawn(move || {
            if let Some(text) = emmc::boot_succeeded(&cmdline) {
                notice(text);
            }
        });
    }
    let mut idle = dumbfw::idle::Idle::new(now());
    let mut last_wanted = None;
    cable.listen();
    battery.listen();
    let mut later_stick = stick::Later::listen(is_reader, have_stick);
    let mut settling = false;
    let mut first_line_shown = false;
    loop {
        feed_watchdog();
        if boot_stats_due && now() >= 20.0 {
            boot_stats_due = false;
            say!("boot: {}", dumbfw::boot_stats());
        }
        let mut p = [
            libc::pollfd { fd: main_wake_pipe().map_or(-1, |w| w.0.as_raw_fd()), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: fd(&input.keypad), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: fd(&input.buttons), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: cable.irq().map_or(-1, |l| l.as_raw_fd()), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: fd(&battery.irq), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: later_stick.fd(), events: libc::POLLIN, revents: 0 },
        ];
        // A quarter of a second while timers or USB need watching.
        let busy = cable.polled() || input.confirming() || settling;
        let (state_due, ticks) = {
            let st = fw().state.lock().unwrap();
            (st.due(), st.ticks())
        };
        let battery_due = battery.due();
        let tick_due = if ticks { next_tick } else { f64::INFINITY };
        let next = [next_minute, next_house, tick_due, state_due, keys.due(), cable.due(), battery_due, tests.due(now())].into_iter().fold(f64::INFINITY, f64::min);
        unsafe { libc::poll(p.as_mut_ptr(), p.len() as libc::nfds_t, wait_ms(next - now(), busy)) };
        let timed = now() >= next;
        let woken = p[0].revents & libc::POLLIN != 0;
        if woken {
            let _ = main_wake_pipe().map(|w| raw_read(&w.0, &mut [0; 4096]));
        }
        let cable_changed = p[3].revents & libc::POLLIN != 0;
        if let Some(line) = cable.irq().filter(|_| cable_changed) {
            line.take();
        }
        let charger_changed = p[4].revents != 0 && battery.interrupt();
        if p[5].revents & libc::POLLIN != 0 {
            later_stick.event();
        }
        let minute = now() >= next_minute;
        if minute {
            next_minute = dumbfw::next_beat(now(), MINUTE);
        }
        for event in usb_events.iter().flat_map(|e| e.try_iter()) {
            match event {
                usb::Event::Connected => {
                    say("usb connected");
                    let known = fw().state.lock().unwrap().note_usb_connected();
                    if !known {
                        keys.set_usb(&mut Real, true);
                    }
                    fw().state.lock().unwrap().send_usb_keys(); // a report from before may still have been waiting
                    usb_link.set(true, now());
                }
                usb::Event::Disconnected => {
                    say("usb disconnected");
                    usb_link.set(false, now());
                }
                usb::Event::Asleep(asleep) => fw().state.lock().unwrap().note_usb_asleep(asleep),
            }
        }
        // Before the keypad: a button let go must not count as held along with a later key.
        input.read_buttons(&mut keys, &mut Real, p[2].revents);
        input.read_keypad(&mut keys, &mut Real, p[1].revents);
        let held = keys.held(&mut Real, now());
        match held {
            Some(Held::Upgrade) => install::upgrade(model),
            Some(Held::Stick) if is_reader => install::start_stick(),
            Some(Held::PowerOff) if is_reader => shutdown::power_off(messages::STAY_POWER_OFF, model.sound),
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
                if now() >= st.bluetooth.pairing_echo {
                    st.cues.push(sound::Cue::PairingEcho);
                    st.bluetooth.pairing_echo = now() + bluetooth::PAIRING_ECHO;
                }
            }
            if st.saving.take_due(now()) {
                std::thread::spawn(slots::save);
            }
            if st.sleep.due(now()) {
                st.cells_off();
            }
        }
        let asked = fw().state.lock().unwrap().asked.take();
        if let Some(what) = asked {
            say!("shown: details: {what:?}");
            let facts = match what {
                Switch::Battery => battery.facts(),
                Switch::Charger => battery.charger_facts(),
                _ => model_facts(),
            };
            fw().state.lock().unwrap().details(&facts);
        }
        // The Bluetooth thread sleeps until its own timers or until told that this changed.
        let wanted = bthid::Reader::wanted(&bluetooth::Bluetooth);
        if last_wanted.as_ref() != Some(&wanted) {
            last_wanted = Some(wanted);
            bthid::wake();
        }
        let connected = fw().state.lock().unwrap().hosts.connected(Target::Usb);
        if connected && usb_link.gone(now()) {
            keys.set_usb(&mut Real, false);
        }
        if let Some(cue) = usb_link.cue(now()) {
            beep(cue);
        }
        let cues = std::mem::take(&mut fw().state.lock().unwrap().cues);
        cues.into_iter().for_each(&beep);
        // Exit: to stock.
        let exit = held == Some(Held::Exit) || input.confirmed(now());
        if is_reader && fw().state.lock().unwrap().sleep.off_due(now()) {
            say("no activity since the cells went off: switching off");
            shutdown::power_off(messages::STAY_POWER_OFF, model.sound);
        }
        // With no keypad and no buttons there is no way to leave, so go back to stock.
        let no_input = input.none() && now() >= 20.0;
        if no_input && is_reader {
            say("no keypad or buttons 20 s after boot");
            notice(messages::STAY_NO_KEYS);
            msleep(3000);
        }
        if is_reader && (exit || no_input) {
            shutdown::restart(messages::STAY_STARTING_STOCK);
        }
        let house = now() >= next_house;
        // On an interrupt or when a step is due, and each minute to be safe.
        let look = is_reader && (minute || cable.is_due(cable_changed, charger_changed, house));
        // The cable is gone, so no settling time: beep now.
        if look && cable.look(&battery) && cable.attached == 0 && usb_link.up {
            usb_link.set(false, 0.0);
            keys.set_usb(&mut Real, false);
        }
        if house {
            next_house = dumbfw::next_beat(now(), HOUSEKEEPING);
            input.open_missing();
            idle.step(now());
            later_stick.beat();
        }
        if let Some((saved, asked)) = later_stick.save_log(|| measure::power_asked(STICK, || battery.has_power())) {
            notice(asked.map_or(stick::log_message(saved), |a| tests.start_power(a)));
        }
        // Battery and charger: each minute, when the status line that has them appears, on the
        // interrupts, for the charger's report, and again soon when the battery seems empty.
        let shows = fw().state.lock().unwrap().shows(0);
        let appeared = shows && !first_line_shown;
        first_line_shown = shows;
        let chips = minute || appeared || cable_changed || charger_changed || now() >= battery_due;
        if chips && battery.step((cable.attached, cable.offer), minute, charger_changed) {
            shutdown::power_off(messages::STAY_BATTERY_EMPTY, model.sound);
        }
        let cue = charger_cue.step(now(), battery.power_at_once(), usb_link.up);
        if let Some(cue) = cue {
            notice(if cue == sound::Cue::ChargerIn { messages::POWER_CHARGER_CONNECTED } else { messages::POWER_CHARGER_DISCONNECTED });
            beep(cue);
        }
        settling = (connected && !usb_link.up) || usb_link.waiting() || charger_cue.waiting();
        let step_over = tests.sample(|| battery.voltage());
        // Raw gauge words for measuring drain without a meter: 0x04 in 1/256 %, 0x02 the cell
        // voltage. Each minute and when the state changes, or one per step while the power test
        // switches a load.
        let switching = tests.switching();
        let state = {
            let st = fw().state.lock().unwrap();
            let bt_host = (0..hosts::SLOTS).any(|n| st.hosts.connected(Target::Slot(n)));
            (st.sleep.asleep(), st.bluetooth.on, bt_host, st.hosts.pairing(), cable.attached, battery.last_power)
        };
        let state_changed = last_state.replace(state) != Some(state);
        if let Some(gauge) = battery.gauge.as_ref().filter(|_| step_over || (minute || state_changed) && !switching) {
            let (asleep, bt, bt_host, pairing, attach, power) = state;
            let label = tests.label();
            // scripts/drain.py reads these lines: keep the words first and the state as key=value.
            let word = |w: Option<u16>| w.map_or("----".into(), |v| format!("{v:04x}"));
            say!(
                "gauge 02={} 04={} asleep={asleep} bt={bt:?} bt_host={bt_host} pairing={pairing} attach={attach} power={power:?} test={label}",
                word(gauge.voltage()), word(gauge.charge())
            );
        }
        if is_reader && (step_over || minute && !switching) {
            say(&wakeups.report(now()));
        }
        if step_over {
            tests.next(battery.last_power, model.sound);
        }
        tests.keep_awake();
        {
            let mut st = fw().state.lock().unwrap();
            if !st.sleep.asleep() {
                st.bluetooth_back();
            }
        }
        // Looked at on every pass, as a cable, a stick and Bluetooth each wake the loop. Not
        // with a cable: the PC would lose the reader, and the battery doesn't drain.
        if is_reader && battery.power == Some(false) {
            let (due, busy) = {
                let st = fw().state.lock().unwrap();
                (st.sleep.deep_due(now()), st.bluetooth.busy.is_some())
            };
            let test = tests.deep_sleep_due(cable.attached, now());
            if !busy && !settling && (test || due && cable.attached == 0 && !dumbfw::any_usb_disk()) {
                // Closed, or the kernel keeps asking it for keys; opened again right after.
                input.close_keypad(&mut keys, &mut Real);
                if test {
                    tests.deep_sleep(battery.gauge.as_ref());
                } else {
                    shutdown::deep_sleep(battery.gauge.as_ref());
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
            st.wrong_role = cable.attached == 1 && !dumbfw::any_usb_disk(); // right for a stick
            let unsaved = st.clock_edit.as_ref().map_or(0, |e| e.offset);
            st.info.clock = clock::local(st.settings.utc_offset() + unsaved);
            st.refresh();
        }
    }
}

#[cfg(test)]
mod testing {
    use super::*;
    use mpsc::Receiver;
    use std::sync::MutexGuard;

    /// What goes out over USB: the keyboard's reports and the volume keys'.
    type Sent = (Receiver<Vec<u8>>, Receiver<Vec<u8>>);
    static SENT: Mutex<Option<Sent>> = Mutex::new(None);

    pub fn fresh() -> Shared {
        Shared::new(Settings::default(), Sleep::new(None, None, 0.0))
    }

    /// Off by themselves, not by the user.
    pub fn cells_asleep() {
        let mut st = state();
        st.sleep = Sleep::new(Some(0.0), None, 0.0);
        assert!(st.sleep.due(0.0));
    }

    /// Where writes to the cells go, until the next `firmware()`.
    pub fn display_on(file: &impl AsRawFd) {
        let cells = fw().display.as_ref().unwrap().as_raw_fd();
        assert_eq!(unsafe { libc::dup2(file.as_raw_fd(), cells) }, cells);
    }

    pub fn write_to(path: &str) -> File {
        OpenOptions::new().write(true).open(path).unwrap()
    }

    /// Only one of these at a time, so not twice in one statement that keeps them.
    pub fn state() -> MutexGuard<'static, Shared> {
        fw().state.lock().unwrap()
    }

    pub fn now_shown() -> String {
        state().message.as_ref().map(|m| m.text().into()).unwrap_or_default()
    }

    /// Saving can't work here: waits for the message that starts with that.
    pub fn wait_until_not_saved() {
        let end = now() + 5.0;
        while !now_shown().starts_with("setting not saved") {
            assert!(now() < end, "not saved");
            msleep(1);
        }
    }

    /// The devices "one" and "two" in bt1 and bt2, with bt1 in use.
    pub fn pair_two(st: &mut Shared) {
        for (slot, address) in ["one", "two"].into_iter().enumerate() {
            st.hosts.start_pairing(slot, 0.0);
            st.hosts.paired(address, address, hosts::LinkKey { value: [0; 16], kind: 0, pin_len: 0 });
        }
        st.hosts.select(Target::Slot(0));
    }

    /// `fw()` in its first state, for one test at a time: as long as it keeps this.
    pub fn firmware() -> MutexGuard<'static, Option<Sent>> {
        let mut sent = SENT.lock().unwrap_or_else(|e| e.into_inner());
        let (keyboard, media) = sent.get_or_insert_with(|| {
            let ((braille, _), (keyboard, keyboard_sent), (media, media_sent)) = (mpsc::channel(), mpsc::channel(), mpsc::channel());
            let _ = FW.set(Fw { state: Mutex::new(fresh()), display: Some(write_to("/dev/null")), report_desc: Vec::new(), braille, keyboard: Some(keyboard), media, product: "" });
            (keyboard_sent, media_sent)
        });
        keyboard.try_iter().chain(media.try_iter()).for_each(drop);
        fw().state.clear_poison();
        *state() = fresh();
        display_on(&write_to("/dev/null"));
        sent
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hid::{REP_KEYBOARD, REP_MEDIA};
    use messages::Group;

    #[test]
    fn waits_never_too_short_nor_past_the_watchdog() {
        assert_eq!([-5.0, 0.0, 0.0001, 0.1].map(|s| wait_ms(s, false)), [0, 0, 1, 100]);
        assert_eq!([0.1, 0.3, f64::INFINITY].map(|s| wait_ms(s, true)), [100, 250, 250]);
        assert_eq!(wait_ms(f64::INFINITY, false), 10_000);
    }

    /// What goes to the hosts for a key: only the report that it changes.
    #[test]
    fn keyboard_and_braille_reports() {
        const DOT1: u8 = 2;
        const A: u8 = KEYBOARD + 4;
        let firmware = testing::firmware();
        let (usb, usb_media) = firmware.as_ref().unwrap();
        let mut st = testing::state();
        testing::pair_two(&mut st);
        let sent = |st: &mut Shared| std::mem::take(&mut st.bluetooth.key_reports).into_iter().map(|(to, r)| (to, r[0], r[1..].iter().any(|&b| b != 0))).collect::<Vec<_>>();
        let expect = |to: &str, id, down| (to.to_string(), id, down);
        // The first time all, so that the device knows of each what is down.
        st.count_key(A, true);
        assert_eq!(sent(&mut st), [expect("one", hid::REP_KEYS, false), expect("one", REP_KEYBOARD, true), expect("one", REP_MEDIA, false)]);
        st.count_key(DOT1, true);
        assert_eq!(sent(&mut st), [expect("one", hid::REP_KEYS, true)]);
        st.count_key(A, false);
        assert_eq!(sent(&mut st), [expect("one", REP_KEYBOARD, false)]);
        st.count_key(A, true);
        sent(&mut st);
        st.count_key(248, true);
        st.count_key(248, false);
        assert_eq!(sent(&mut st), [expect("one", REP_MEDIA, true), expect("one", REP_MEDIA, false)]);
        // Another slot: the device that has keys down gets both released.
        st.hosts.select(Target::Slot(1));
        st.pressed = [0; 256];
        st.send_bluetooth_keys();
        assert_eq!(sent(&mut st), [expect("one", hid::REP_KEYS, false), expect("one", REP_KEYBOARD, false)]);
        st.count_key(A, true);
        assert_eq!(sent(&mut st), [expect("two", hid::REP_KEYS, false), expect("two", REP_KEYBOARD, true), expect("two", REP_MEDIA, false)]);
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
        st.count_key(250, true);
        assert_eq!(usb_media.try_iter().last().unwrap(), [REP_MEDIA, 4]);
        assert!(st.bluetooth.key_reports.is_empty());
    }

    /// Or a PC goes on repeating the key.
    #[test]
    fn a_host_sees_its_keys_released_when_the_firmware_takes_over() {
        const A: u8 = KEYBOARD + 4;
        let firmware = testing::firmware();
        let (usb, _) = firmware.as_ref().unwrap();
        testing::pair_two(&mut testing::state());
        testing::state().hosts.set_connected(Target::Usb, true);
        let sent = |target| -> Vec<Vec<u8>> {
            let bluetooth = std::mem::take(&mut testing::state().bluetooth.key_reports).into_iter().map(|r| r.1);
            let all: Vec<_> = if target == Target::Usb { usb.try_iter().collect() } else { bluetooth.collect() };
            all.into_iter().filter(|r| r[0] == REP_KEYBOARD).collect()
        };
        let up = [hid::keyboard_report(&[0; 256])];
        let take_over: [fn(); 2] = [|| Real.home(), || Real.release_host_keys(false)];
        for target in [Target::Usb, Target::Slot(0)] {
            testing::state().hosts.select(target);
            for take_over in take_over {
                testing::state().count_key(A, true);
                assert_ne!(sent(target), up);
                take_over();
                assert_eq!(sent(target), up);
            }
        }
        // With none down only when asked for: events were lost.
        for (always, reports) in [(false, 0), (true, 1)] {
            usb.try_iter().for_each(drop);
            Real.release_host_keys(always);
            assert_eq!(sent(Target::Usb).len(), reports);
        }
    }

    #[test]
    fn every_model_in_the_eeprom_is_known() {
        for (name, _) in dumbfw::model::MODELS {
            assert_eq!(pick_model(Some(name)).unwrap().eeprom, name);
        }
    }

    #[test]
    fn braille_is_cut_to_the_cells() {
        let _firmware = testing::firmware();
        let n = cells();
        let after = |feature, report: &[u8]| {
            handle_output(Target::Usb, feature, report);
            testing::state().hosts.cells()
        };
        let mut want = [0; 40];
        (want[n - 2], want[n - 1]) = (1, 2);
        assert_eq!(after(false, &[REP_CELLS, 0, n as u8 - 2, 5, 1, 2, 3, 4, 5]), want);
        want[0] = 7;
        assert_eq!(after(false, &[REP_CELLS, 0, 0, 9, 7]), want, "fewer than it says");
        for report in [&[REP_CELLS, 0, n as u8, 1, 9][..], &[REP_CELLS, 0, 255, 255, 9], &[REP_CELLS, 0], &[]] {
            assert_eq!(after(false, report), want);
        }
        assert_eq!(after(true, &[REP_STANDARD; 17]), want, "an identifier");
        want[..n].fill(REP_STANDARD);
        want[n..].fill(0);
        assert_eq!(after(false, &[REP_STANDARD; 60]), want);
    }

    /// A key that doesn't type goes to what the cells show: a message, the host or the status.
    #[test]
    fn keys_act_on_what_is_shown() {
        const COMMAND1: u8 = 11;
        const NEXT: u8 = 20;
        let first = *ROUTING_KEYS.start();
        let _firmware = testing::firmware();
        testing::state().hosts.set_connected(Target::Usb, true);
        let press = |code| match Real.press(code) {
            Press::Taken(true) => "changed",
            Press::Taken(false) => "taken",
            Press::ToHost => "host",
        };
        notice(messages::STAY_NO_KEYS);
        handle_output(Target::Usb, false, &[REP_CELLS, 0, 0, 1, 9]);
        assert_eq!(testing::state().shown, Some(dumbfw::text_cells("no keys")));
        assert_eq!([press(COMMAND1), press(first), press(COMMAND1)], ["taken", "changed", "host"]);
        Real.release(COMMAND1);
        Real.home();
        let asked = |cell| (press(first + cell), testing::state().asked.take());
        assert_eq!((asked(0), asked(4)), (("taken", Some(Switch::Battery)), ("taken", None)), "4 is a gap");
        assert_eq!((press(NEXT), testing::state().line), ("changed", 1));
        assert_eq!(testing::state().pressed, [0; 256]);
    }

    /// What a change says.
    fn tries_to_save(change: impl Fn()) -> String {
        testing::state().message = None;
        change();
        testing::wait_until_not_saved();
        testing::state().message.as_mut().unwrap().turn_page(true, now());
        testing::now_shown()
    }

    #[test]
    fn changing_a_setting_shows_it_and_starts_saving() {
        let _firmware = testing::firmware();
        let changes: [(fn(), _, _); 6] = [
            (|| Real.switch(Switch::Sound), "sound off", [false, false, false]),
            (|| Real.switch(Switch::Sound), "sound on", [true, false, false]),
            (|| Real.switch(Switch::Keyboard), "perkins off", [true, true, false]),
            (|| Real.switch(Switch::Keyboard), "perkins on", [true, false, false]),
            (|| Real.switch(Switch::DaylightSaving), "daylight saving on", [true, false, true]),
            (|| Real.switch(Switch::DaylightSaving), "daylight saving off", [true, false, false]),
        ];
        for (change, text, expected) in changes {
            assert_eq!(tries_to_save(change), text);
            let settings = testing::state().settings;
            assert_eq!([settings.sound, settings.disable_perkins, settings.dst], expected);
        }
        assert!(matches!(testing::state().cues[..], [sound::Cue::SoundOn, sound::Cue::SoundOn]));
    }

    #[test]
    fn changed_times_hold_at_once_and_0_is_never() {
        let _firmware = testing::firmware();
        // Minutes and hours, and what they become in minutes: no more than stock takes.
        let changes = [
            ((5, 1), [5, 60], ["sleep: 5 min", "power off: 1 h"]),
            ((0, 0), [0, 0], ["sleep: never", "power off: never"]),
            ((60, 4), [60, 240], ["sleep: 60 min", "power off: 4 h"]),
            ((61, 5), [60, 240], ["sleep: 60 min", "power off: 4 h"]),
        ];
        for ((minutes, hours), expected, texts) in changes {
            let said = [tries_to_save(|| testing::state().set_sleep_minutes(minutes)), tries_to_save(|| testing::state().set_off_hours(hours))];
            assert_eq!(said, texts);
            let mut st = testing::state();
            assert_eq!([st.settings.sleep_minutes, st.settings.off_minutes], expected);
            st.sleep.wake(0.0);
            let seconds = expected.map(|m| if m == 0 { f64::INFINITY } else { f64::from(m) * 60.0 });
            assert_eq!([st.sleep.due_at(0.0), st.sleep.off_in(0.0).unwrap_or(f64::INFINITY)], seconds);
        }
    }

    #[test]
    fn typing_goes_on_under_a_message() {
        const COMMAND1: u8 = 11;
        const NEXT: u8 = 20;
        let _firmware = testing::firmware();
        testing::state().hosts.set_connected(Target::Usb, true);
        // Dot 1 and 8, space, a letter, a modifier and a media key.
        let typing = [2, 9, 10, KEYBOARD + 4, *MODIFIERS.start(), 248];
        for on_status in [false, true] {
            testing::state().on_status = on_status;
            notice(messages::SET_SOUND_ON);
            for code in typing.into_iter().chain([1, COMMAND1, NEXT]) {
                let to_host = matches!(Real.press(code), Press::ToHost);
                assert_eq!(to_host, typing.contains(&code) && !on_status, "{code}");
            }
            assert_eq!(testing::now_shown(), "sound on");
        }
    }

    #[test]
    fn thumb_keys_go_round_the_status_and_through_pages() {
        const COMMAND1: u8 = 11;
        const BACK: u8 = 18;
        const FORWARD: u8 = 20;
        let _firmware = testing::firmware();
        for (code, line) in [(BACK, 2), (BACK, 1), (FORWARD, 2), (FORWARD, 0)] {
            assert!(matches!(Real.press(code), Press::Taken(true)));
            assert_eq!(testing::state().line, line);
        }
        testing::state().details(&["the first page".into(), "the second".into()]);
        for (code, turns, page) in [(FORWARD, true, "the second"), (COMMAND1, false, "the second"), (BACK, true, "the first page,")] {
            assert!(matches!(Real.press(code), Press::Taken(turned) if turned == turns));
            assert_eq!((testing::now_shown().as_str(), testing::state().line), (page, 0));
        }
        // A message whose time is over takes no key, though it is still there.
        testing::state().hosts.set_connected(Target::Usb, true);
        testing::state().message = Message::notice(None, Group::Set, "over".into(), 0.0);
        assert!(matches!(Real.press(COMMAND1), Press::ToHost));
    }

    #[test]
    fn refused_braille_is_tried_again_less_and_less_often() {
        use std::os::unix::net::UnixDatagram;
        let _firmware = testing::firmware();
        let braille = || Message::notice(None, Group::Stay, "braille".into(), 0.0);
        let mut st = testing::state();
        testing::display_on(&testing::write_to("/dev/full"));
        st.message = braille();
        for wait in [1.0, 2.0, 4.0, 8.0, 16.0, 30.0, 30.0] {
            st.display_retry.0 = 0.0;
            let before = now();
            st.refresh();
            assert!(st.display_failed && st.shown.is_none());
            assert!((before + wait..=now() + wait).contains(&st.display_retry.0), "{wait}");
        }
        let (cells_end, ours) = UnixDatagram::pair().unwrap();
        cells_end.set_nonblocking(true).unwrap();
        testing::display_on(&ours);
        let written = || {
            let mut buf = [0; 64];
            cells_end.recv(&mut buf).ok().map(|n| buf[..n].to_vec())
        };
        let on_cells = Some(dumbfw::text_cells("braille")[..cells()].to_vec());
        st.refresh();
        assert_eq!(written(), None, "too soon");
        st.display_retry.0 = 0.0;
        st.refresh();
        assert_eq!((written(), st.display_failed, st.display_retry.1), (on_cells.clone(), false, 1.0));
        st.refresh();
        assert_eq!(written(), None, "it is there");
        // After sleep it isn't any more. Here only the write of blanks can turn the cells off.
        st.sleep.turn_off(now());
        st.cells_off();
        assert_eq!(written(), Some(vec![0; cells()]));
        st.wake();
        st.message = braille();
        st.refresh();
        assert_eq!(written(), on_cells);
    }

    #[test]
    fn home_switches_between_the_status_and_the_braille() {
        let _firmware = testing::firmware();
        testing::state().hosts.set_connected(Target::Usb, true);
        // Also with a message on the cells, here details.
        for (on_status, message) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut keys = Keys::default();
            keys.map[1] = HOME_CODE;
            testing::state().show(on_status);
            if message {
                testing::state().details(&["a".into()]);
            }
            keys.handle_scan(&mut Real, 1, true, 0.0);
            keys.handle_scan(&mut Real, 1, false, 0.1);
            let st = testing::state();
            assert_eq!((st.on_status, st.message.is_none()), (!on_status, true));
        }
    }

    #[test]
    fn messages_stay_when_the_view_changes_except_by_home() {
        let _firmware = testing::firmware();
        notice(messages::SAVE_LOG_SAVED);
        Real.show_host();
        slots::select(Target::Usb, 0.0);
        assert_eq!(testing::now_shown(), "usb, log saved");
        Real.home();
        assert!(testing::state().message.is_none());
    }

    #[test]
    fn what_stays_wakes_the_cells_and_nothing_comes_over_it() {
        let _firmware = testing::firmware();
        testing::state().sleep.turn_off(now());
        notice(messages::POWER_CHARGER_CONNECTED);
        assert!(testing::state().sleep.asleep(), "off by power");
        notice(messages::STAY_UPGRADING);
        assert!(!testing::state().sleep.asleep());
        notice(messages::POWER_CHARGER_DISCONNECTED);
        testing::state().details(&["fact".into()]);
        assert_eq!(testing::now_shown(), "upgrading");
        notice(messages::JOB_UPGRADE_FAILED);
        assert_eq!(testing::now_shown(), "upgrade failed");
    }

    #[test]
    fn a_message_shows_at_once_and_keeps_the_cells_on_until_they_are_turned_off() {
        let _firmware = testing::firmware();
        testing::state().sleep = Sleep::new(Some(60.0), None, now() - 100.0);
        notice(messages::SET_SOUND_ON);
        assert!(!testing::state().sleep.due(now()));
        assert_eq!(testing::state().shown, Some(dumbfw::text_cells("sound on")));
        Real.cells_off();
        assert!(testing::state().sleep.asleep());
        assert_eq!(testing::now_shown(), "");
    }

    #[test]
    fn the_status_line_follows_the_state() {
        let _firmware = testing::firmware();
        testing::pair_two(&mut testing::state());
        let changes: [(fn(&mut Shared), _); 7] = [
            (|st| (st.info.perkins, st.on_status) = (true, true), "---% bt1 ⣀⣀ ⢾⡱ ⣎⣱ ⣀⣀"),
            (|st| st.bluetooth.on = Some(true), "---% bt1 ⡇⢸ ⢾⡱ ⣎⣱ ⣀⣀"),
            (|st| st.hosts.select(Target::Usb), "---% ⣀⣀⣀ ⡇⣀ ⢾⡱ ⣎⣱ ⣀⣀"),
            (|st| st.wrong_role = true, "---% ⣿⣿⣿ ⡇⣀ ⢾⡱ ⣎⣱ ⣀⣀"),
            (|st| st.hosts.set_connected(Target::Usb, true), "---% usb ⡇⣀ ⢾⡱ ⣎⣱ ⣀⣀"),
            (|st| st.settings.sound = false, "---% usb ⡇⣀ ⢾⣀ ⣎⣱ ⣀⣀"),
            (|st| st.settings.disable_perkins = true, "---% usb ⡇⣀ ⢾⣀ ⣮⣵ ⣀⣀"),
        ];
        for (change, line) in changes {
            let mut st = testing::state();
            change(&mut st);
            st.refresh();
            assert_eq!((st.info.line(0, 20).as_str(), st.shown), (line, Some(dumbfw::text_cells(line))));
        }
    }

    #[test]
    fn emptying_the_slot_in_use() {
        let _firmware = testing::firmware();
        testing::pair_two(&mut testing::state());
        testing::state().bluetooth.on = Some(true);
        for (target, text, saves) in [(Target::Usb, "no slot in use", false), (Target::Slot(0), "bt1: empty", true), (Target::Slot(0), "bt1 already empty", true)] {
            testing::state().hosts.select(target);
            testing::state().on_status = true;
            Real.key_down();
            Real.empty_slot();
            assert_eq!((testing::now_shown().as_str(), testing::state().saving.unsaved()), (text, saves));
        }
        assert_eq!(["one", "two"].map(|a| testing::state().hosts.slot_of(a).is_some()), [false, true]);
    }

    #[test]
    fn a_pc_takes_over_only_from_an_idle_slot() {
        let _firmware = testing::firmware();
        testing::pair_two(&mut testing::state());
        let mut keys = Keys::default();
        for (idle, active) in [(false, Target::Slot(0)), (true, Target::Usb)] {
            testing::state().hosts.set_connected(Target::Slot(0), !idle);
            testing::state().on_status = true;
            keys.set_usb(&mut Real, true);
            let st = testing::state();
            assert_eq!((st.hosts.active(), st.hosts.connected(Target::Usb), st.on_status), (active, true, !idle));
        }
        // One that leaves takes nothing over.
        testing::state().hosts.select(Target::Slot(0));
        keys.set_usb(&mut Real, false);
        let st = testing::state();
        assert_eq!((st.hosts.active(), st.hosts.connected(Target::Usb)), (Target::Slot(0), false));
    }

    #[test]
    fn the_main_loop_wakes_for_each_timer_and_no_old_one() {
        let _firmware = testing::firmware();
        let start = now();
        let due = |change: &dyn Fn(&mut Shared)| {
            let mut st = testing::fresh();
            change(&mut st);
            (st.due() - start).round()
        };
        assert_eq!(due(&|_| {}), f64::INFINITY);
        assert_eq!(due(&|st| st.message = Message::notice(None, Group::Set, "".into(), start)), 3.0);
        let save = |st: &mut Shared| {
            st.bluetooth.on = Some(true);
            st.save_hosts();
        };
        assert_eq!(due(&save), 2.0);
        assert_eq!(due(&|st| st.hosts.select_from(Target::Slot(0), start + 50.0)), 50.0);
        assert_eq!(due(&|st| (st.display_failed, st.display_retry.0) = (true, start + 20.0)), 20.0);
        let pairing = |echo| {
            due(&move |st| {
                st.hosts.start_pairing(0, start);
                st.bluetooth.pairing_echo = start + echo;
            })
        };
        assert_eq!((pairing(5.0), pairing(500.0)), (5.0, 180.0));
        assert_eq!(due(&|st| st.bluetooth.pairing_echo = 0.0), f64::INFINITY, "of an earlier pairing");
        // With the cells off nothing is written, so only deep sleep is left.
        let asleep = |st: &mut Shared| {
            (st.display_failed, st.display_retry.0) = (true, start + 20.0);
            st.sleep.turn_off(start);
        };
        assert_eq!(due(&asleep), 180.0);
    }

    #[test]
    fn only_the_clock_and_the_pairing_symbol_tick() {
        let _firmware = testing::firmware();
        let ticks = |change: &dyn Fn(&mut Shared)| {
            let mut st = testing::fresh();
            change(&mut st);
            st.ticks()
        };
        let clock = |st: &mut Shared| st.line = status::CLOCK_LINE;
        let pairing = |st: &mut Shared| st.hosts.start_pairing(0, 0.0);
        assert!(!ticks(&|_| {}) && ticks(&clock) && ticks(&pairing));
        // Not on another line, nor when something else is on the cells or nothing is.
        assert!(!ticks(&|st| {
            pairing(st);
            st.line = 2;
        }));
        let over_clock = |change: &dyn Fn(&mut Shared)| {
            ticks(&|st| {
                clock(st);
                change(st);
            })
        };
        assert!(!over_clock(&|st| st.message = Message::notice(None, Group::Set, "".into(), now())));
        assert!(!over_clock(&|st| st.hosts.set_connected(Target::Usb, true)));
        assert!(!over_clock(&|st| {
            st.sleep.turn_off(0.0);
        }));
    }

    #[test]
    fn braille_of_a_device_in_the_background_stays_there() {
        let _firmware = testing::firmware();
        {
            let mut st = testing::state();
            testing::pair_two(&mut st);
            st.hosts.set_device_connected("one", true, now());
            st.hosts.set_device_connected("two", true, now());
        }
        testing::cells_asleep();
        let write = |slot, dots| {
            handle_output(Target::Slot(slot), false, &[REP_STANDARD, dots]);
            let st = testing::state();
            (st.sleep.asleep(), st.shown.map(|cells| cells[0]))
        };
        assert_eq!(write(1, 5), (true, None));
        assert_eq!(write(0, 7), (false, Some(7)));
        assert_eq!(write(1, 6), (false, Some(7)));
        testing::cells_asleep();
        assert!(write(0, 7).0, "a repeat wakes nothing");
        testing::state().wake();
        testing::state().hosts.select(Target::Slot(1));
        testing::state().refresh();
        assert_eq!(testing::state().shown.unwrap()[0], 6);
        // Only power wakes them now.
        testing::state().sleep.turn_off(now());
        assert!(write(1, 9).0);
    }

    #[test]
    fn braille_over_usb_means_that_the_bus_is_awake() {
        const A: u8 = KEYBOARD + 4;
        let firmware = testing::firmware();
        let (usb, _) = firmware.as_ref().unwrap();
        {
            let mut st = testing::state();
            testing::pair_two(&mut st);
            st.hosts.select(Target::Usb);
            st.hosts.set_connected(Target::Usb, true);
            st.count_key(A, true);
            st.note_usb_asleep(true);
            st.count_key(A, false);
        }
        assert_eq!(usb.try_iter().count(), 1, "no release while it sleeps");
        handle_output(Target::Slot(0), false, &[REP_STANDARD, 1]);
        assert_eq!(usb.try_iter().count(), 0);
        handle_output(Target::Usb, false, &[REP_STANDARD, 1]);
        assert_eq!(usb.try_iter().collect::<Vec<_>>(), [hid::keyboard_report(&[0; 256])]);
    }
}
