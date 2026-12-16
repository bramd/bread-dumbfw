// SPDX-License-Identifier: MIT
//! Bluetooth tester for the BI 40X: PID 1 of a USB-booted image. Starts the WiFi/Bluetooth
//! chip in every way we know with the firmware files on the stick, tests it and its radio,
//! lets a phone or PC pair, and logs what happens. Needs no keys.
//!
//! Reads from the stick: bttest/uart-helper.bin, bttest/uart-NAME.bin, bttest/sdio-NAME.bin.
//! Writes to the stick: bttest-log.txt, without addresses or names of devices around.

use dumbfw::bluez::{self, ev, Echo, Listener, Mgmt, Peer};
use dumbfw::hci::{self, op, Hci};
use dumbfw::radio::{self, reg, Image, Loaded, Radio, Sdio, Tty, Uart, FAST, PORT, SLOW};
use dumbfw::{cells, msleep, now, read_file, show, sys, STICK};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const NAME: &str = "BI40X test";
const PAIR_SECONDS: u64 = 180;
/// How long the chip stays off before each restart, in ms.
const RESTARTS: [u64; 20] = [300, 300, 300, 300, 300, 300, 300, 300, 100, 100, 100, 100, 30, 30, 30, 30, 10, 10, 10, 10];

static LOG: Mutex<String> = Mutex::new(String::new());
static KERNEL_LOG_ANCHOR: Mutex<String> = Mutex::new(String::new());
/// Up to when the watchdog is fed, in ms since boot.
static FED_UNTIL: AtomicU64 = AtomicU64::new(0);

fn log_path() -> String {
    format!("{STICK}/bttest-log.txt")
}

fn log(line: &str) {
    let _ = writeln!(LOG.lock().unwrap_or_else(|e| e.into_inner()), "[{:8.3}] {line}", now());
    dumbfw::say(line);
}

macro_rules! log {
    ($($arg:tt)*) => { log(&format!($($arg)*)) };
}

/// Writes what is logged so far, so a hang or reset later loses nothing.
fn flush() {
    let text = std::mem::take(&mut *LOG.lock().unwrap_or_else(|e| e.into_inner()));
    if !text.is_empty() && dumbfw::append_file(&log_path(), text.as_bytes()).is_err() {
        dumbfw::say("cannot write the log");
    }
}

/// Adds the kernel messages since the last call, without the tester's own lines.
fn log_kernel() {
    let Some(all) = sys::kernel_log() else { return };
    let all = String::from_utf8_lossy(&all);
    let mut anchor = KERNEL_LOG_ANCHOR.lock().unwrap_or_else(|e| e.into_inner());
    let text = after(&all, &anchor);
    *anchor = last_lines(&all, 3).to_string();
    let mut log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    log.push_str("--- kernel\n");
    for line in text.lines().filter(|l| !l.contains("] bttest: ")) {
        let _ = writeln!(log, "{line}");
    }
    log.push_str("---\n");
}

/// The kernel's log is a ring: once full, old lines drop off the front, so a position in it
/// goes stale. The last lines saved find the place again; stamps alone don't, as the
/// reader's clock ticks in 10 ms and many lines share one. Everything if they are gone.
fn after<'a>(all: &'a str, anchor: &str) -> &'a str {
    match all.rfind(anchor) {
        Some(at) if !anchor.is_empty() => &all[at + anchor.len()..],
        _ => all,
    }
}

fn last_lines(text: &str, n: usize) -> &str {
    let start = text.trim_end_matches('\n').rmatch_indices('\n').nth(n - 1).map_or(0, |(i, _)| i + 1);
    &text[start..]
}

fn feed(seconds: u64) {
    FED_UNTIL.store((now() * 1000.0) as u64 + seconds * 1000, Ordering::Relaxed);
}

/// Shows a step on the cells and gives it `seconds` before the watchdog resets to stock.
fn step(seconds: u64, text: &str) {
    feed(seconds);
    let text: String = text.chars().take(cells()).collect();
    show(&text);
    log!("cells: {text}");
    flush();
}

fn start_watchdog() {
    let Some(mut dog) = sys::open_watchdog() else {
        log("no watchdog");
        return;
    };
    std::thread::spawn(move || loop {
        use std::io::Write;
        if now() * 1000.0 < FED_UNTIL.load(Ordering::Relaxed) as f64 {
            let _ = dog.write_all(b"1");
        }
        msleep(2000);
    });
}

fn hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ")
}

fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

struct Firmware {
    name: String,
    image: Image,
}

/// PREFIXname.bin from the stick, if it holds firmware.
fn read_firmware(file: &str, prefix: &str) -> Option<Firmware> {
    let name = file.strip_prefix(prefix)?.strip_suffix(".bin")?.to_string();
    let data = std::fs::read(format!("{STICK}/bttest/{file}")).map_err(|e| e.to_string());
    match data.and_then(Image::parse) {
        Ok(image) => {
            log!("{file}: {} bytes", image.size());
            Some(Firmware { name, image })
        }
        Err(e) => {
            log!("{file}: not used, {e}");
            None
        }
    }
}

/// Progress callback for the load functions: a new status every 20%.
fn show_load(title: String, size: usize) -> impl FnMut(usize) {
    let mut shown = 0;
    move |sent| {
        let percent = sent * 100 / size;
        if percent >= shown + 20 {
            shown = percent / 20 * 20;
            show(&format!("{title} {shown}%"));
        }
    }
}

fn report_load(what: &str, begin: Instant, result: Result<Loaded, String>) -> Result<(), String> {
    let seconds = begin.elapsed().as_secs_f64();
    match &result {
        Ok(l) => log!("{what}: done in {seconds:.2} s, {l:?}"),
        Err(e) => log!("{what}: failed after {seconds:.2} s: {e}"),
    }
    result.map(|_| ())
}

struct Tester {
    uart: Tty,
    power: Option<sys::GpioOut>,
    power_down: Option<sys::GpioOut>,
    /// "4 of 6 name", in front of most statuses.
    title: String,
}

impl Tester {
    fn status(&self, seconds: u64, text: &str) {
        step(seconds, &format!("{} {text}", self.title));
    }

    fn set_mode(&mut self, baud: u32, flow: bool) -> Result<(), String> {
        self.uart.mode(baud, flow).map_err(|e| format!("serial port to {baud} baud: {e}"))
    }

    fn log_lines(&self, label: &str) {
        let cts = self.uart.cts().map_or("?", on_off);
        // PIOE pin levels: 28 and 27 the wake lines, 26 power-down.
        let pins = sys::read_pio(4, &[0x3c]).map_or("?".into(), |v| format!("{:03b}", (v[0] >> 26) & 7));
        log!("{label}: cts {cts}, pe28-26 {pins}, {:?}", self.uart.counts().unwrap_or_default());
    }

    fn bind_sdio(&self, on: bool) {
        if let Err(e) = radio::bind_sdio(on) {
            log!("sdio controller {}: {e}", on_off(on));
        }
    }

    fn set_power(&self, on: bool) {
        if !self.power.as_ref().is_some_and(|p| p.set(on)) {
            log!("cannot switch the chip {}", on_off(on));
        }
    }

    fn power_off(&mut self, ms: u64) {
        self.bind_sdio(false);
        self.set_power(false);
        msleep(ms);
        if let Err(e) = self.set_mode(SLOW, false) {
            log(&e);
        }
        self.uart.discard_input();
    }

    /// Off and on again, so every attempt starts with the chip's own boot loader.
    fn power_cycle(&mut self) {
        self.power_off(300);
        self.set_power(true);
        msleep(100);
    }

    fn open_sdio(&self) -> Result<Radio, String> {
        let radio = Radio::open().map_err(|e| format!("/dev/radio: {e}"))?;
        for attempt in 1..=3 {
            self.bind_sdio(true);
            if let Some(i) = radio.wait(Duration::from_secs(2)) {
                log!("sdio: chip {:04x}:{:04x}, {} functions, {} Hz, {} bits, attempt {attempt}", i.vendor, i.device, i.functions, i.clock_hz, i.bus_width);
                return Ok(radio);
            }
            log!("sdio: no chip found, attempt {attempt}");
            self.bind_sdio(false);
            msleep(300);
        }
        Err("no chip on sdio".into())
    }

    /// Logs what the chip sends by itself. Returns whether its boot loader is there.
    fn listen(&mut self, label: &str, baud: u32, flow: bool, ms: u64) -> bool {
        if let Err(e) = self.set_mode(baud, flow) {
            log!("{label}: {e}");
            return false;
        }
        let begin = Instant::now();
        let mut first = None;
        let mut data = Vec::new();
        while begin.elapsed() < Duration::from_millis(ms) && data.len() < 8192 {
            let mut part = [0u8; 256];
            match self.uart.read(&mut part, 50) {
                Ok(0) => (),
                Ok(n) => {
                    first.get_or_insert(begin.elapsed().as_millis());
                    data.extend_from_slice(&part[..n]);
                }
                Err(e) => {
                    log!("{label}: {e}");
                    break;
                }
            }
        }
        let port = format!("{label}, {baud} baud, flow control {}", on_off(flow));
        let Some(first) = first else {
            log!("{port}: nothing in {ms} ms");
            return false;
        };
        log!("{port}: {} bytes, first after {first} ms: {}", data.len(), hex(&data[..data.len().min(48)]));
        let messages: Vec<_> = std::iter::from_fn(|| radio::take_boot(&mut data)).collect();
        if !messages.is_empty() {
            log!("{port}: {} boot loader messages, first {:x?}", messages.len(), &messages[..messages.len().min(4)]);
        }
        !messages.is_empty()
    }

    fn check_serial_boot(&mut self) {
        self.status(40, "chip off");
        self.power_off(300);
        self.log_lines("chip off");
        self.listen("chip off", SLOW, false, 500);
        self.status(40, "chip on - listening");
        self.set_power(true);
        let mut heard = self.listen("chip on", SLOW, false, 3000);
        self.log_lines("chip on");
        if !heard {
            heard = self.listen("chip on", SLOW, true, 1000) || self.listen("chip on", FAST, true, 1000);
        }
        if !heard {
            // Stock keeps this line high and never switches it.
            log("pulsing the power-down line");
            for on in [false, true] {
                if !self.power_down.as_ref().is_some_and(|p| p.set(on)) {
                    log("cannot switch the power-down line");
                }
                msleep(300);
            }
            heard = self.listen("after power-down", SLOW, false, 2000);
            self.log_lines("after power-down");
        }
        self.status(20, if heard { "serial: chip ok" } else { "serial: silent" });
        msleep(1500);
    }

    fn check_sdio_boot(&mut self) {
        self.status(60, "sdio check");
        self.power_cycle();
        let result = match self.open_sdio() {
            Err(e) => {
                log(&e);
                "sdio: no chip"
            }
            Ok(mut radio) => {
                for dev in std::fs::read_dir("/sys/bus/sdio/devices").into_iter().flatten().flatten() {
                    let file = |name| read_file(&format!("{}/{name}", dev.path().display())).unwrap_or_default();
                    log!("sdio function {:?}: {} {} class {}", dev.file_name(), file("vendor"), file("device"), file("class"));
                }
                let mut line = String::new();
                for addr in [0x00, 0x04, 0x08, 0x5c, 0x5d, 0x60, 0x61, 0x62, 0x64, 0xc4, 0xc5, 0xd8, 0xd9, 0xe4, 0xe5, 0xe6, 0xe8, 0xe9, 0xf4, 0xf8, 0xf9] {
                    let value = radio.read(addr).map_or("--".into(), |v| format!("{v:02x}"));
                    let _ = write!(line, " {addr:02x}={value}");
                }
                log!("sdio registers:{line}");
                if let Ok(strap) = radio.read(reg::STRAP) {
                    log!("strap: bluetooth on {}", if strap & 1 == 0 { "the serial port" } else { "sdio" });
                }
                "sdio: chip ok"
            }
        };
        self.listen("with sdio attached", SLOW, false, 1000);
        self.status(20, result);
        msleep(1500);
    }

    fn load_serial(&mut self, what: &str, image: &Image) -> Result<(), String> {
        self.status(90, what);
        let mut progress = show_load(format!("{} {what}", self.title), image.size());
        let begin = Instant::now();
        let result = radio::load_uart(&mut self.uart, image, &mut progress);
        report_load(what, begin, result)
    }

    fn start_serial(&mut self, fw: &Firmware, helper: Option<&Firmware>, sdio: bool) -> Result<(u32, bool), String> {
        log!("== {} over serial, helper {}, sdio {}", fw.name, on_off(helper.is_some()), on_off(sdio));
        self.status(60, "start");
        self.power_cycle();
        if sdio {
            self.open_sdio()?;
        }
        let mut loaded = Ok(());
        if let Some(helper) = helper {
            loaded = self.load_serial("helper", &helper.image);
            if loaded.is_ok() {
                // The helper goes on at this speed.
                self.set_mode(FAST, true)?;
            }
        }
        if let Err(e) = loaded.and_then(|_| self.load_serial("load", &fw.image)) {
            self.log_lines("after the failed load");
            for baud in [SLOW, FAST] {
                self.listen("after the failed load", baud, false, 500);
            }
            return Err(e);
        }
        msleep(1200); // as Linux's btnxpuart driver
        self.find_hci([SLOW, FAST])
    }

    fn start_sdio(&mut self, fw: &Firmware) -> Result<(u32, bool), String> {
        log!("== {} over sdio", fw.name);
        self.status(60, "start");
        self.power_cycle();
        let mut radio = self.open_sdio()?;
        self.status(90, "load");
        let mut progress = show_load(format!("{} load", self.title), fw.image.size());
        let begin = Instant::now();
        report_load("load", begin, radio::load_sdio(&mut radio, &fw.image, &mut progress))?;
        msleep(500);
        self.find_hci([FAST, SLOW])
    }

    /// Finds the speed at which the firmware answers Bluetooth commands.
    fn find_hci(&mut self, bauds: [u32; 2]) -> Result<(u32, bool), String> {
        self.status(60, "find bluetooth");
        self.log_lines("firmware started");
        for round in 1..=2 {
            for flow in [true, false] {
                for baud in bauds {
                    self.set_mode(baud, flow)?;
                    let mut hci = Hci::new(&mut self.uart);
                    let answer = hci.command_within(op::RESET, &[], Duration::from_secs(1)).map(|_| "ok");
                    log!("reset at {baud} baud, flow control {}: {answer:?}, {} stray bytes", on_off(flow), hci.skipped);
                    if answer.is_ok() {
                        self.log_lines("bluetooth answers");
                        return Ok((baud, flow));
                    }
                }
            }
            self.log_lines(&format!("no answer in round {round}"));
        }
        Err("firmware loaded, but bluetooth is silent".into())
    }

    /// Asks the chip what it is and tries the radio. Returns a summary.
    fn explore(&mut self, baud: u32, flow: bool) -> Result<String, String> {
        self.status(120, "versions");
        let version = describe_chip(&mut Hci::new(&mut self.uart))?;
        let speed = if baud == FAST && flow { FAST } else { self.speed_up(baud, flow)? };
        self.status(60, "serial test");
        let errors = serial_test(&mut Hci::new(&mut self.uart));
        self.log_lines("after the serial test");

        let count = |devices: &Result<usize, String>| devices.as_ref().map_or("no".into(), |n| n.to_string());
        self.status(60, "classic scan");
        let classic = count(&count_classic(&mut Hci::new(&mut self.uart)));
        self.status(60, "le scan");
        let le = count(&count_le(&mut Hci::new(&mut self.uart)));
        self.status(60, &format!("found {classic} - {le}"));
        msleep(2000);
        Ok(format!("{version}; {speed} baud, {errors} serial errors; {classic} classic and {le} LE devices"))
    }

    fn speed_up(&mut self, baud: u32, flow: bool) -> Result<u32, String> {
        let answer = Hci::new(&mut self.uart).command(op::NXP_SET_SPEED, &FAST.to_le_bytes());
        log!("set speed {FAST}: {answer:x?}");
        msleep(100);
        for (b, f) in [(FAST, true), (baud, flow)] {
            self.set_mode(b, f)?;
            let mut hci = Hci::new(&mut self.uart);
            if (0..3).any(|_| hci.command(op::READ_VERSION, &[]).is_ok()) {
                log!("bluetooth answers at {b} baud");
                return Ok(b);
            }
        }
        Err("lost bluetooth when changing speed".into())
    }

    /// Everything there is to know before dumbfw can use this firmware over SDIO.
    /// Also whether every restart worked.
    fn test_more(&mut self, fw: &Firmware) -> (String, bool) {
        self.status(60, "data test");
        let data = loopback_test(&mut Hci::new(&mut self.uart)).unwrap_or_else(|e| format!("failed: {e}"));
        log!("loopback: {data}");
        self.status(60, "without sdio");
        let detached = self.without_sdio();
        log!("without sdio: {detached}");
        let (restarts, all) = self.restarts(fw);
        (format!("loopback {data}; without sdio {detached}; {restarts}"), all)
    }

    /// Whether Bluetooth goes on when the SDIO side, only needed for loading, is let go.
    fn without_sdio(&mut self) -> String {
        self.bind_sdio(false);
        msleep(500);
        let mut hci = Hci::new(&mut self.uart);
        let off = match hci.command(op::RESET, &[]) {
            Ok(_) => format!("{} errors", serial_test(&mut hci)),
            Err(e) => format!("bluetooth: {e}"),
        };
        let back = self.open_sdio().and_then(|mut r| radio::firmware_status(&mut r).map_err(|e| e.to_string()));
        let answer = Hci::new(&mut self.uart).command(op::READ_VERSION, &[]).map(|_| "ok");
        log!("sdio attached again: firmware status {back:x?}, bluetooth {answer:?}");
        off
    }

    /// Power off to Bluetooth answering, as fast as it goes. Gives the ms from power on
    /// until the chip is on SDIO, the firmware runs, and Bluetooth answers.
    fn quick_start(&mut self, fw: &Firmware, off_ms: u64) -> Result<[u128; 3], String> {
        self.power_off(off_ms);
        self.set_mode(FAST, true)?;
        let begin = Instant::now();
        self.set_power(true);
        let mut radio = self.open_sdio()?;
        let found = begin.elapsed().as_millis();
        let loaded = radio::load_sdio(&mut radio, &fw.image, &mut |_| ())?;
        let runs = begin.elapsed().as_millis();
        let mut hci = Hci::new(&mut self.uart);
        while let Err(e) = hci.command_within(op::RESET, &[], Duration::from_millis(100)) {
            if begin.elapsed().as_millis() > runs + 3000 {
                return Err(format!("firmware runs, bluetooth: {e}"));
            }
        }
        let answers = begin.elapsed().as_millis();
        log!("off {off_ms} ms: on sdio after {found} ms, runs {runs} ms, answers {answers} ms, {loaded:?}");
        Ok([found, runs, answers])
    }

    fn restarts(&mut self, fw: &Firmware) -> (String, bool) {
        let mut times = Vec::new();
        for (i, off_ms) in RESTARTS.into_iter().enumerate() {
            self.status(60, &format!("restart {} of {}", i + 1, RESTARTS.len()));
            match self.quick_start(fw, off_ms) {
                Ok(t) => times.push(t[2]),
                Err(e) => log!("off {off_ms} ms: FAILED: {e}"),
            }
        }
        times.sort_unstable();
        let at = |i: usize| times.get(i).copied().unwrap_or(0);
        let text = format!("{} of {} restarts ok, {} to {} ms, median {}", times.len(), RESTARTS.len(), at(0), at(times.len().saturating_sub(1)), at(times.len() / 2));
        log(&text);
        (text, times.len() == RESTARTS.len())
    }

    /// Hands the running chip to the kernel's Bluetooth stack, as stock does, and lets
    /// devices pair with it.
    fn kernel_stack(&mut self) -> Result<String, String> {
        self.status(60, "kernel");
        let reset = Hci::new(&mut self.uart).command(op::RESET, &[]);
        log!("reset before the kernel takes over: {reset:x?}");
        msleep(200);
        // Before any device can connect.
        let services = Listener::with(bluez::PSM_SDP, false).inspect_err(|e| log!("sdp: {e}")).ok();
        let result = sys::bluetooth_attach(self.uart.file())
            .map_err(|e| format!("attach: {e}"))
            .and_then(|device| set_up_kernel(device as u16))
            .and_then(|mut mgmt| let_pair(&mut mgmt, services));
        if let Err(e) = sys::bluetooth_detach(self.uart.file()) {
            log!("detach: {e}");
        }
        log!("kernel: {}", result.as_ref().map_or_else(|e| format!("FAILED: {e}"), String::clone));
        result
    }
}

/// Switches the kernel's stack on, with the pairing that dumbfw would use.
fn set_up_kernel(device: u16) -> Result<Mgmt, String> {
    use bluez::op;
    let begin = Instant::now();
    let mut mgmt = Mgmt::open_ready(device, Duration::from_secs(20))?;
    let info = mgmt.command(op::READ_INFO, &[])?;
    log!("kernel: hci{device} known after {} ms, settings {}", begin.elapsed().as_millis(), hex(info.get(9..17).unwrap_or_default()));
    let ours = [
        ("class keyboard", op::SET_CLASS, bluez::CLASS_KEYBOARD.to_vec()),
        ("power", op::SET_POWERED, vec![1]),
        ("connectable", op::SET_CONNECTABLE, vec![1]),
        ("visible", op::SET_DISCOVERABLE, vec![1, 0, 0]),
    ];
    for (what, opcode, params) in bluez::peripheral_setup(NAME, true).into_iter().chain(ours) {
        let answer = mgmt.command(opcode, &params);
        log!("kernel: {what}: {:?}", answer.as_ref().map(|a| hex(&a[..a.len().min(4)])));
        // Without the others, something still works.
        if matches!(opcode, op::SET_POWERED | op::SET_CONNECTABLE | op::SET_DISCOVERABLE) {
            answer.map_err(|e| format!("{what}: {e}"))?;
        }
    }
    log!("kernel: ready after {} ms", begin.elapsed().as_millis());
    Ok(mgmt)
}

/// Tells devices that ask for our services that there are none, and logs the questions:
/// they show what a host looks for.
fn serve_sdp(listener: Listener, stop: &AtomicBool) {
    let short = Duration::from_millis(200);
    let mut clients = Vec::new();
    while !stop.load(Ordering::Relaxed) {
        match listener.accept(if clients.is_empty() { short } else { Duration::ZERO }) {
            Ok(Some((client, _))) => {
                log("sdp: a device asks for services");
                clients.push(client);
            }
            Ok(None) => (),
            Err(e) => {
                log!("sdp: {e}");
                msleep(200);
            }
        }
        clients.retain(|mut client| match bluez::receive(client, Duration::from_millis(50)) {
            Ok(None) => true,
            Ok(Some(request)) if !request.is_empty() => {
                log!("sdp request: {}", hex(&request));
                use std::io::Write;
                bluez::sdp_nothing(&request).is_some_and(|answer| client.write_all(&answer).is_ok())
            }
            _ => false,
        });
    }
}

/// Echoes over the air: delay and loss of a real link.
fn ping(device: u16, peer: Peer, number: usize, stop: &AtomicBool) {
    // Opened during pairing, the kernel makes a connection request for service 0 of it once
    // encryption is on, and the echoes go to the wrong channel. Without a link it would make one.
    loop {
        match bluez::link(device, &bluez::address_text(&peer)) {
            Ok(link) if link.encrypted => break,
            Ok(_) if !stop.load(Ordering::Relaxed) => msleep(100),
            Ok(_) => return log!("device {number}: echo: never encrypted"),
            Err(e) => return log!("device {number}: echo: {e}"),
        }
    }
    let mut echo = match Echo::new(&peer) {
        Ok(e) => e,
        Err(e) => return log!("device {number}: echo: {e}"),
    };
    let (mut times, mut lost, mut i) = (Vec::new(), 0, 0u8);
    while times.len() + lost < 100 {
        if stop.load(Ordering::Relaxed) || lost == 5 {
            break;
        }
        i = i.wrapping_add(1);
        // About a braille line with its headers.
        let data: Vec<u8> = (0..44).map(|b| b ^ i).collect();
        match echo.ping(&data, Duration::from_secs(1)) {
            Ok(Some(t)) => times.push(t),
            Ok(None) => lost += 1,
            Err(e) => {
                log!("device {number}: echo: {e}");
                break;
            }
        }
        msleep(20);
    }
    times.sort_unstable();
    let ms = |i: usize| times.get(i).map_or(0.0, |t| t.as_secs_f64() * 1000.0);
    log!("device {number}: {} echoes, {lost} lost, {:.1} to {:.1} ms, median {:.1}", times.len(), ms(0), ms(times.len().saturating_sub(1)), ms(times.len() / 2));
}

/// Minutes in which a phone or PC can find the reader and pair. The keys are dropped, and
/// addresses and names of devices stay out of the log: there they are numbers.
fn let_pair(mgmt: &mut Mgmt, services: Option<Listener>) -> Result<String, String> {
    let seconds = std::fs::read_to_string("/proc/cmdline")
        .ok()
        .and_then(|c| c.split_whitespace().find_map(|w| w.strip_prefix("bttest_pair=")?.parse().ok()))
        .unwrap_or(PAIR_SECONDS);
    let stop = AtomicBool::new(false);
    let device = mgmt.device();
    std::thread::scope(|threads| {
        if let Some(listener) = services {
            threads.spawn(|| serve_sdp(listener, &stop));
        }
        let result = watch_pairing(mgmt, seconds, |peer, number| {
            let stop = &stop;
            threads.spawn(move || ping(device, peer, number, stop));
        });
        stop.store(true, Ordering::Relaxed);
        feed(60);
        result
    })
}

fn watch_pairing(mgmt: &mut Mgmt, seconds: u64, mut on_connect: impl FnMut(Peer, usize)) -> Result<String, String> {
    use bluez::op;
    let mut known: Vec<Peer> = Vec::new();
    let mut connected: Vec<Peer> = Vec::new();
    let (mut connections, mut at_once, mut paired, mut failed) = (0, 0, 0, 0);
    let mut shown = String::new();
    let mut next_info = Instant::now();
    let begin = Instant::now();
    while begin.elapsed().as_secs() < seconds {
        let left = (seconds - begin.elapsed().as_secs()).div_ceil(5) * 5;
        let text = format!("pair: {NAME} {left} s - {paired} paired");
        if text != shown {
            step(30, &text);
            shown = text;
        }
        if Instant::now() >= next_info {
            next_info = Instant::now() + Duration::from_secs(5);
            for peer in &connected {
                let number = known.iter().position(|k| k == peer).unwrap_or(0) + 1;
                match mgmt.command(op::GET_CONNECTION_INFO, peer) {
                    Ok(i) if i.len() >= 10 => log!("device {number}: signal {} dBm, we send at {} of {} dBm", i[7] as i8, i[8] as i8, i[9] as i8),
                    other => log!("device {number}: connection info {:?}", other.map(|i| i.len())),
                }
            }
        }
        let Some((code, data)) = mgmt.event(Duration::from_millis(500))? else { continue };
        let at = (code == ev::NEW_LINK_KEY) as usize;
        let from_device = matches!(
            code,
            ev::NEW_LINK_KEY | ev::CONNECTED | ev::DISCONNECTED | ev::CONNECT_FAILED | ev::PIN_REQUEST | ev::CONFIRM_REQUEST | ev::PAIRING_FAILED
        );
        let peer = data.get(at..at + 7).and_then(|p| Peer::try_from(p).ok());
        let Some(peer) = peer.filter(|_| from_device) else {
            log!("kernel event {code:02x}, {} bytes", data.len());
            continue;
        };
        let number = known.iter().position(|k| *k == peer).unwrap_or_else(|| {
            known.push(peer);
            known.len() - 1
        }) + 1;
        let detail = data.get(at + 7).copied().unwrap_or(0);
        match code {
            ev::CONNECTED => {
                connections += 1;
                connected.push(peer);
                at_once = at_once.max(connected.len());
                log!("device {number}: connected, {} at once", connected.len());
                on_connect(peer, number);
            }
            ev::DISCONNECTED => {
                connected.retain(|c| *c != peer);
                log!("device {number}: disconnected, reason {detail} (1 timeout, 2 us, 3 them, 4 pairing)");
            }
            ev::CONNECT_FAILED => log!("device {number}: connecting failed, status {detail:02x}"),
            ev::NEW_LINK_KEY => {
                paired += 1;
                log!("device {number}: paired, key {}", bluez::key_kind(detail));
            }
            ev::PAIRING_FAILED => {
                failed += 1;
                log!("device {number}: pairing failed, status {detail:02x}");
            }
            ev::CONFIRM_REQUEST => log!("device {number}: confirmed: {:?}", mgmt.command(op::CONFIRM, &peer).map(|_| "ok")),
            _ => log!("device {number}: wants a PIN, refused: {:?}", mgmt.command(op::PIN_REFUSE, &peer).map(|_| "ok")),
        }
    }
    for (what, opcode, params) in [("invisible", op::SET_DISCOVERABLE, &[0, 0, 0][..]), ("power off", op::SET_POWERED, &[0])] {
        log!("kernel: {what}: {:?}", mgmt.command(opcode, params).map(|_| "ok"));
    }
    Ok(format!("{connections} connections from {} devices, {at_once} at once, {paired} times paired, {failed} failed", known.len()))
}

fn try_command(hci: &mut Hci, what: &str, opcode: u16, params: &[u8]) -> Option<Vec<u8>> {
    let answer = hci.command(opcode, params);
    match &answer {
        Ok(a) if a.is_empty() => log!("{what}: ok"),
        Ok(a) => log!("{what}: {}", hex(a)),
        Err(e) => log!("{what}: {e}"),
    }
    answer.ok()
}

fn describe_chip(hci: &mut Hci) -> Result<String, String> {
    let v = hci.command(op::READ_VERSION, &[])?;
    if v.len() < 8 {
        return Err(format!("short version answer: {}", hex(&v)));
    }
    const VERSIONS: [&str; 15] = ["1.0b", "1.1", "1.2", "2.0", "2.1", "3.0", "4.0", "4.1", "4.2", "5.0", "5.1", "5.2", "5.3", "5.4", "6.0"];
    let bluetooth = VERSIONS.get(v[0] as usize).copied().unwrap_or("?");
    let half = |at| u16::from_le_bytes([v[at], v[at + 1]]);
    log!("version: bluetooth {bluetooth}, hci revision {:04x}, lmp {} subversion {:04x}, manufacturer {} (72 Marvell, 37 NXP)", half(1), v[3], half(6), half(4));
    let firmware = try_command(hci, "firmware revision", op::NXP_FIRMWARE, &[]);
    // Only the vendor half: the rest identifies this reader.
    match hci.command(op::READ_ADDRESS, &[]) {
        Ok(a) if a.len() >= 6 => {
            let rest = if a[..3].iter().all(|&b| b == a[0]) { "looks like a placeholder" } else { "is set" };
            log!("address: vendor {:02x}:{:02x}:{:02x}, the rest {rest}", a[5], a[4], a[3]);
        }
        other => log!("address: {:?}", other.map(|a| a.len())),
    }
    let features = try_command(hci, "features", op::READ_FEATURES, &[]);
    if let Some(f) = features.filter(|f| f.len() >= 8) {
        let has = |byte: usize, bit: u8| (f[byte] >> bit) & 1 == 1;
        log!("classic {}, le {}, both at once {}, simple pairing {}", !has(4, 5), has(4, 6), has(6, 1), has(6, 3));
    }
    for page in 1..=2 {
        try_command(hci, &format!("features page {page}"), op::READ_MORE_FEATURES, &[page]);
    }
    for (what, opcode) in [
        ("supported commands", op::READ_COMMANDS),
        ("buffers", op::READ_BUFFERS),
        ("inquiry tx power", op::READ_TX_POWER),
        ("le buffers", op::LE_READ_BUFFERS),
        ("le features", op::LE_READ_FEATURES),
        ("le states", op::LE_READ_STATES),
        ("le tx power", op::LE_READ_TX_POWER),
        ("le data length", op::LE_READ_MAX_DATA),
    ] {
        try_command(hci, what, opcode, &[]);
    }
    let firmware = firmware.map_or("?".into(), |f| hex(&f));
    Ok(format!("bluetooth {bluetooth}, lmp subversion {:04x}, firmware {firmware}", half(6)))
}

/// Short commands for lost answers and delay, then long names both ways for damaged bytes.
fn serial_test(hci: &mut Hci) -> usize {
    let first = hci.command(op::READ_VERSION, &[]);
    let (mut lost, mut slowest, mut sent, begin) = (0, Duration::ZERO, 0, Instant::now());
    while sent < 200 && lost < 20 {
        let start = Instant::now();
        let answer = hci.command_within(op::READ_VERSION, &[], Duration::from_millis(300));
        lost += (answer.is_err() || answer != first) as usize;
        slowest = slowest.max(start.elapsed());
        sent += 1;
    }
    log!("{sent} short commands in {:.2} s, slowest {:.1} ms, {lost} errors", begin.elapsed().as_secs_f64(), slowest.as_secs_f64() * 1000.0);
    let (mut damaged, mut sent, begin) = (0, 0u32, Instant::now());
    while sent < 40 && damaged < 10 {
        // Without zeros, which would end the name.
        let name: Vec<u8> = (0..248).map(|i| ((i * 31 + sent * 7) % 255 + 1) as u8).collect();
        let limit = Duration::from_millis(500);
        let back = hci.command_within(op::WRITE_NAME, &name, limit).and_then(|_| hci.command_within(op::READ_NAME, &[], limit));
        damaged += !back.is_ok_and(|b| b == name) as usize;
        sent += 1;
    }
    log!("{sent} long names in {:.2} s, {damaged} errors, {} stray bytes", begin.elapsed().as_secs_f64(), hci.skipped);
    lost + damaged
}

/// Sends data the chip returns: the serial port at full load, both ways at once.
fn loopback_test(hci: &mut Hci) -> Result<String, String> {
    const PACKETS: usize = 1000;
    const UNDERWAY: usize = 4; // the chip has buffers for 5 or more
    let buffers = hci.command(op::READ_BUFFERS, &[])?;
    let size = buffers.get(..2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]) as usize).clamp(27, 1021);
    hci.command(op::WRITE_LOOPBACK, &[1])?;
    // The chip now reports connections with itself; 1 is the kind for data.
    let handle = loop {
        match hci.event(Duration::from_secs(2))? {
            Some((0x03, d)) if d.len() >= 11 && d[0] == 0 && d[9] == 1 => break u16::from_le_bytes([d[1], d[2]]),
            Some(_) => (),
            None => return Err("no connection with itself".into()),
        }
    };
    let packet = |i: usize| -> Vec<u8> { (0..size).map(|b| (b * 31 + i * 7) as u8).collect() };
    let (mut sent, mut back, mut damaged) = (0, 0, 0);
    let begin = Instant::now();
    let mut silent = false;
    while back < PACKETS && !silent {
        while sent < PACKETS && sent - back < UNDERWAY {
            hci.send_data(handle, &packet(sent))?;
            sent += 1;
        }
        match hci.receive_data(Duration::from_secs(1))? {
            Some(data) => {
                damaged += (data != packet(back)) as usize;
                back += 1;
            }
            None => silent = true,
        }
    }
    let seconds = begin.elapsed().as_secs_f64();
    let end = hci.command(op::WRITE_LOOPBACK, &[0]).and_then(|_| hci.command(op::RESET, &[])).map(|_| "ok");
    log!("loopback off: {end:?}, {} stray bytes", hci.skipped);
    Ok(format!("{back} of {sent} packets of {size} bytes back, {damaged} damaged, {:.0} kB/s each way", (back * size) as f64 / seconds / 1000.0))
}

/// Best signal per device. The addresses stay in memory.
#[derive(Default)]
struct Devices(HashMap<[u8; 6], i8>);

impl Devices {
    fn add(&mut self, code: u8, data: &[u8]) {
        for (address, rssi) in hci::found_devices(code, data) {
            let best = self.0.entry(address).or_insert(i8::MIN);
            *best = (*best).max(rssi.unwrap_or(i8::MIN));
        }
    }

    fn report(&self, what: &str) -> usize {
        let mut rssi: Vec<i8> = self.0.values().copied().collect();
        rssi.sort_unstable_by(|a, b| b.cmp(a));
        log!("{what}: {} devices, signal in dBm {rssi:?}", rssi.len());
        rssi.len()
    }
}

fn count_classic(hci: &mut Hci) -> Result<usize, String> {
    try_command(hci, "event mask", op::SET_EVENT_MASK, &[0xff, 0xff, 0xfb, 0xff, 0x07, 0xf8, 0xbf, 0x3d]);
    try_command(hci, "inquiry with signal strength", op::WRITE_INQUIRY_MODE, &[1]);
    // All devices (0x9e8b33), 8 x 1.28 s, no maximum.
    hci.command(op::INQUIRY, &[0x33, 0x8b, 0x9e, 8, 0]).inspect_err(|e| log!("inquiry: {e}"))?;
    let end = Instant::now() + Duration::from_secs(13);
    let mut devices = Devices::default();
    loop {
        match hci.event(end.saturating_duration_since(Instant::now()))? {
            Some((0x01, data)) => {
                log!("inquiry complete, status {}", hex(&data));
                break;
            }
            Some((code, data)) => devices.add(code, &data),
            None => {
                log("inquiry did not finish");
                try_command(hci, "inquiry cancel", op::INQUIRY_CANCEL, &[]);
                break;
            }
        }
    }
    Ok(devices.report("classic"))
}

fn count_le(hci: &mut Hci) -> Result<usize, String> {
    try_command(hci, "le on", op::WRITE_LE_HOST, &[1, 0]);
    try_command(hci, "le event mask", op::LE_SET_EVENT_MASK, &[0x1f, 0, 0, 0, 0, 0, 0, 0]);
    // Passive, 30 of every 60 ms, public address, no filter.
    try_command(hci, "le scan parameters", op::LE_SCAN_PARAMS, &[0, 0x60, 0, 0x30, 0, 0, 0]);
    hci.command(op::LE_SCAN_ENABLE, &[1, 1]).inspect_err(|e| log!("le scan: {e}"))?;
    let end = Instant::now() + Duration::from_secs(5);
    let mut devices = Devices::default();
    while let Some((code, data)) = hci.event(end.saturating_duration_since(Instant::now()))? {
        devices.add(code, &data);
        if Instant::now() > end {
            break;
        }
    }
    try_command(hci, "le scan off", op::LE_SCAN_ENABLE, &[0, 0]);
    Ok(devices.report("le"))
}

fn log_board() {
    const REGS: [(&str, usize); 6] =
        [("gpio", 0x08), ("output", 0x18), ("out value", 0x38), ("level", 0x3c), ("pull-up off", 0x68), ("pull-down off", 0x98)];
    for bank in 0..5 {
        match sys::read_pio(bank, &REGS.map(|r| r.1)) {
            Err(e) => log!("pins: {e}"),
            Ok(values) => {
                let text: String = REGS.iter().zip(values).map(|((name, _), v)| format!(" {name} {v:08x}")).collect();
                log!("PIO{}:{text}", (b'A' + bank as u8) as char);
            }
        }
    }
    for line in std::fs::read_to_string("/sys/kernel/debug/clk/clk_summary").unwrap_or_default().lines() {
        if ["slow", "clk32k", "prog1", "pck1", "usart0", "mci1", "dma"].iter().any(|n| line.contains(n)) {
            log!("clock: {}", line.trim());
        }
    }
}

fn run(uart: Tty) {
    let mut files: Vec<String> = std::fs::read_dir(format!("{STICK}/bttest"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    files.sort();
    let (helper, files): (Vec<String>, Vec<String>) = files.into_iter().partition(|f| f == "uart-helper.bin");
    let helper = helper.first().and_then(|f| read_firmware(f, "uart-"));
    let serial: Vec<Firmware> = files.iter().filter_map(|f| read_firmware(f, "uart-")).collect();
    let sdio: Vec<Firmware> = files.iter().filter_map(|f| read_firmware(f, "sdio-")).collect();
    let total = 2 + serial.len() + sdio.len();
    log_board();

    let mut t = Tester {
        uart,
        power: sys::GpioOut::request("fffff400.gpio", 16, false),
        power_down: sys::GpioOut::request("fffffa00.gpio", 26, true),
        title: format!("1 of {total}"),
    };
    log!("power line {}, power-down line {}", t.power.is_some(), t.power_down.is_some());
    t.check_serial_boot();
    t.title = format!("2 of {total}");
    t.check_sdio_boot();
    log_kernel();

    let mut results = Vec::new();
    let mut paired = false;
    let attempts = serial.iter().map(|f| (f, true)).chain(sdio.iter().map(|f| (f, false)));
    for (i, (fw, over_serial)) in attempts.enumerate() {
        t.title = format!("{} of {total} {}", i + 3, fw.name);
        let started = if over_serial {
            // Without SDIO first: if that works, the WiFi side can stay out of dumbfw.
            let mut ways = vec![(None, false)];
            if helper.is_some() {
                ways = vec![(helper.as_ref(), false), (helper.as_ref(), true), (None, false)];
            }
            let mut result = Err(String::new());
            for (helper, with_sdio) in ways {
                result = t.start_serial(fw, helper, with_sdio).inspect_err(|e| log!("failed: {e}"));
                if result.is_ok() {
                    break;
                }
            }
            result
        } else {
            t.start_sdio(fw)
        };
        let result = started.and_then(|(baud, flow)| t.explore(baud, flow));
        let works = result.is_ok();
        let mut text = result.unwrap_or_else(|e| format!("FAILED: {e}"));
        // On the cells: whether all of it worked, not only the start.
        let mut verdict = if works { "works" } else { "failed" };
        if works && !over_serial {
            let (more, restarts_ok) = t.test_more(fw);
            let _ = write!(text, "; {more}");
            if !restarts_ok {
                verdict = "works, restarts failed";
            }
        }
        if works && !paired {
            // The tests above may have left the chip in any state.
            let again = if over_serial { Ok((FAST, true)) } else { t.start_sdio(fw) };
            let kernel = again.and_then(|_| t.kernel_stack());
            // Tried again with the next firmware if this one failed.
            paired = kernel.is_ok();
            let _ = write!(text, "; kernel: {}", kernel.as_ref().map_or_else(|e| format!("FAILED: {e}"), String::clone));
            if kernel.is_err() {
                verdict = "works, kernel failed";
            }
        }
        t.status(20, verdict);
        results.push((verdict == "works", format!("{} over {}: {text}", fw.name, if over_serial { "serial" } else { "sdio" })));
        log_kernel();
        flush();
        msleep(2000);
    }
    feed(60);
    t.power_off(300);
    log("==== summary");
    results.iter().for_each(|(_, line)| log(line));
    log_kernel();
    let works = results.iter().filter(|r| r.0).count();
    step(60, &format!("done: {works} of {} work - remove usb", results.len()));
}

fn main() {
    if std::process::id() != 1 {
        std::process::exit(1);
    }
    dumbfw::log_to("bttest", false);
    dumbfw::install_panic_hook(|| {
        // The panic may have come while the log was locked.
        let text = LOG.try_lock().map(|mut l| std::mem::take(&mut *l)).unwrap_or_default();
        let _ = dumbfw::append_file(&log_path(), (text + "PANIC, see the last kernel messages\n").as_bytes());
        dumbfw::dump_kernel_log(&log_path());
    });
    dumbfw::reader_init();
    show("bluetooth test");
    let mut tries = 0;
    while !dumbfw::mount_stick() {
        tries += 1;
        if tries == 600 {
            show("err no usb");
            msleep(10000);
            sys::reboot();
            dumbfw::stop_here();
        }
        msleep(50);
    }
    let start = format!("\n==== bttest run\n{}", dumbfw::log_text());
    let _ = dumbfw::append_file(&log_path(), start.as_bytes());
    feed(60);
    start_watchdog();
    step(60, "bluetooth test");
    match Tty::open(PORT) {
        Ok(uart) => run(uart),
        Err(e) => {
            log!("{PORT}: {e}");
            log_kernel();
            step(60, "only for bi 40x");
        }
    }
    sys::umount(STICK);
    sys::sync();
    while dumbfw::any_usb_disk() {
        feed(60);
        msleep(200);
    }
    show("rebooting");
    sys::reboot();
    dumbfw::stop_here();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kernel_log_resumes_after_the_last_saved_lines() {
        let first = "[0.01] a\n[0.01] b\n[0.01] b\n[0.02] c\n";
        let anchor = last_lines(first, 3);
        assert_eq!(anchor, "[0.01] b\n[0.01] b\n[0.02] c\n");
        // The ring dropped "a" and grew: the same stamps again, only new lines come out.
        assert_eq!(after("[0.01] b\n[0.01] b\n[0.02] c\n[0.02] c\n[0.03] d\n", anchor), "[0.02] c\n[0.03] d\n");
        // The saved lines fell off the front: everything.
        assert_eq!(after("[9.00] x\n", anchor), "[9.00] x\n");
        assert_eq!(after(first, ""), first);
        assert_eq!(last_lines("[0.01] a\n", 3), "[0.01] a\n");
    }
}
