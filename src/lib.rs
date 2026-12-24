// SPDX-License-Identifier: MIT
//! Helpers shared by the dumb firmware and the key tester.

pub mod bluetooth;
pub mod bluez;
mod bq24075;
pub mod bq25895;
pub mod bthid;
mod cc;
pub mod charging;
pub mod clock;
pub mod emmc;
pub mod hci;
pub mod hid;
pub mod hosts;
pub mod idle;
pub mod keys;
pub mod linklog;
pub mod messages;
pub mod model;
mod nxp88w8997;
mod rtl8723ds;
pub mod partition;
pub mod power_test;
pub mod radio;
pub mod rt9428;
pub mod sdp;
pub mod settings;
pub mod sleep;
pub mod sound;
pub mod status;
pub mod suspend;
pub mod sys;
pub mod tusb320;
mod usb3751;

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

pub const STICK: &str = "/mnt";
pub const MARKER: &str = "boottoprod.cca106dead404bcdbfa2092c5c89ffda";
pub const DISPLAY_DEV: &str = "/sys/class/misc/brailledisplay/device/";
pub const KEYPAD_NAME: &str = "stm32hw-keypad";
/// Our gpio-keys node's label (device/dts/): power, volume and OK buttons.
pub const BUTTONS_NAME: &str = "dumbfw-buttons";
/// The fuel gauge's line and, on the BI 40X, those that wake it from deep sleep, the charger's among them (device/dts/).
pub const WAKE_NAME: &str = "dumbfw-wake";

static CELLS: AtomicUsize = AtomicUsize::new(20);
static LOG_STDERR: AtomicBool = AtomicBool::new(false);
static LOG: Mutex<(&str, String)> = Mutex::new(("dumbfw", String::new()));
const LOG_MAX: usize = 1024 * 1024; // lines past this are lost: days of gauge and wake-up lines

pub fn cells() -> usize {
    CELLS.load(Ordering::Relaxed)
}

pub fn now() -> f64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut t) };
    t.tv_sec as f64 + t.tv_nsec as f64 / 1e9
}

/// The shared rhythm of the safety nets (seconds): the main loop and the Bluetooth thread
/// wake on its beats, counted from boot, so the CPU wakes once for both.
pub const BEAT: f64 = 10.0;

/// The first time after `now` that is a whole number of `every` since boot.
pub fn next_beat(now: f64, every: f64) -> f64 {
    ((now / every).floor() + 1.0) * every
}

pub fn msleep(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

pub fn log_to(tag: &'static str, also_stderr: bool) {
    LOG.lock().unwrap().0 = tag;
    LOG_STDERR.store(also_stderr, Ordering::Relaxed);
}

/// Goes to a buffer saved on the stick, and to the kernel log for a serial console.
pub fn say(line: &str) {
    let mut log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    let entry = format!("[{:8.3}] {line}\n", now());
    if log.1.len() + entry.len() < LOG_MAX {
        log.1.push_str(&entry);
    }
    if let Ok(mut k) = OpenOptions::new().write(true).open("/dev/kmsg") {
        let _ = k.write_all(format!("{}: {line}\n", log.0).as_bytes());
    }
    if LOG_STDERR.load(Ordering::Relaxed) {
        eprintln!("{}: {line}", log.0);
    }
}

#[macro_export]
macro_rules! say {
    ($($arg:tt)*) => { $crate::say(&format!($($arg)*)) };
}

/// Lines that anyone in range can cause over and over: each once a minute at most, then how
/// often it came meanwhile. Few kinds at a time: past that many, new ones are left out.
static SELDOM: Mutex<Vec<(String, f64, u32)>> = Mutex::new(Vec::new());
const SELDOM_KINDS: usize = 32;
const SELDOM_EVERY: f64 = 60.0;

pub fn say_seldom(line: &str) {
    let t = now();
    let mut out = Vec::new();
    {
        let mut seen = SELDOM.lock().unwrap_or_else(|e| e.into_inner());
        // A kind is kept for a minute after it was said; then how often it came meanwhile.
        seen.retain(|(l, said, more)| {
            let keep = t - said < SELDOM_EVERY;
            if !keep && *more > 0 {
                out.push(format!("{l} ({more} times more in a minute)"));
            }
            keep
        });
        match seen.iter().position(|(l, ..)| l == line) {
            Some(i) => seen[i].2 += 1,
            None if seen.len() >= SELDOM_KINDS => {}
            None => {
                seen.push((line.into(), t, 0));
                out.push(line.into());
            }
        }
    }
    out.iter().for_each(|l| say(l));
}

#[macro_export]
macro_rules! say_seldom {
    ($($arg:tt)*) => { $crate::say_seldom(&format!($($arg)*)) };
}

pub fn log_text() -> String {
    LOG.lock().unwrap_or_else(|e| e.into_inner()).1.clone()
}

/// Writes to an existing file (sysfs, configfs), as one write.
pub fn write_file(path: &str, text: &str) -> io::Result<()> {
    OpenOptions::new().write(true).open(path)?.write_all(text.as_bytes())
}

/// The first line of a file.
pub fn read_file(path: &str) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    Some(text.lines().next().unwrap_or("").to_string())
}

/// North American Computer Braille, as far as our texts need it; capitals get dot 7.
/// Unicode braille stands for itself. Bit 0 is dot 1.
pub fn nabcc(c: char) -> u8 {
    const LETTERS: [u8; 26] = [
        0x01, 0x03, 0x09, 0x19, 0x11, 0x0b, 0x1b, 0x13, 0x0a, 0x1a, 0x05, 0x07, 0x0d, 0x1d, 0x15,
        0x0f, 0x1f, 0x17, 0x0e, 0x1e, 0x25, 0x27, 0x3a, 0x2d, 0x3d, 0x35,
    ];
    const DIGITS: [u8; 10] = [0x34, 0x02, 0x06, 0x12, 0x32, 0x22, 0x16, 0x36, 0x26, 0x14];
    match c {
        '\u{2800}'..='\u{28ff}' => (c as u32 - 0x2800) as u8,
        'a'..='z' => LETTERS[c as usize - 'a' as usize],
        'A'..='Z' => LETTERS[c as usize - 'A' as usize] | 0x40,
        '0'..='9' => DIGITS[c as usize - '0' as usize],
        ' '..='~' => SIGNS.iter().find(|s| s.0 == c).map_or(0, |s| s.1),
        // For names of devices.
        '‘' | '’' => nabcc('\''),
        '“' | '”' => nabcc('"'),
        '–' | '—' => nabcc('-'),
        '\u{a0}' => 0,
        _ => match LATIN.iter().find(|l| l.1.contains(c)) {
            Some((plain, _)) => nabcc(*plain),
            None => 0x3f,
        },
    }
}

const SIGNS: [(char, u8); 32] = [
    ('!', 0x2e), ('"', 0x10), ('#', 0x3c), ('$', 0x2b), ('%', 0x29), ('&', 0x2f), ('\'', 0x04), ('(', 0x37),
    (')', 0x3e), ('*', 0x21), ('+', 0x2c), (',', 0x20), ('-', 0x24), ('.', 0x28), ('/', 0x0c), (':', 0x31),
    (';', 0x30), ('<', 0x23), ('=', 0x3f), ('>', 0x1c), ('?', 0x39), ('@', 0x48), ('[', 0x6a), ('\\', 0x73),
    (']', 0x7b), ('^', 0x58), ('_', 0x38), ('`', 0x08), ('{', 0x2a), ('|', 0x33), ('}', 0x3b), ('~', 0x18),
];

/// Letters shown without their accent.
const LATIN: [(char, &str); 14] = [
    ('a', "àáâãäå"), ('c', "ç"), ('e', "èéêë"), ('i', "ìíîï"), ('n', "ñ"), ('o', "òóôõöø"), ('u', "ùúûü"),
    ('A', "ÀÁÂÃÄÅ"), ('C', "Ç"), ('E', "ÈÉÊË"), ('I', "ÌÍÎÏ"), ('N', "Ñ"), ('O', "ÒÓÔÕÖØ"), ('U', "ÙÚÛÜ"),
];

/// Padded with blanks so shorter text fully replaces what was shown before.
pub fn text_cells(text: &str) -> [u8; 40] {
    let mut dots = [0u8; 40];
    for (d, c) in dots.iter_mut().zip(text.chars()) {
        *d = nabcc(c);
    }
    dots
}

pub fn show(text: &str) -> bool {
    let n = cells().min(40);
    let dots = text_cells(text);
    OpenOptions::new()
        .write(true)
        .open("/dev/brailledisplay")
        .and_then(|mut f| f.write_all(&dots[..n]))
        .is_ok()
}

/// Runs a helper and captures its stdout; `None` unless it exits with status 0.
pub fn run(argv: &[&str]) -> Option<String> {
    let out = Command::new(argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim_end_matches('\n').to_string())
}

/// Same contract as leaven's clear-bootinprod: only 0 or 1 is expected, and the
/// value is read back after writing.
pub fn set_bootinprod(value: &str) -> bool {
    let get = ["/usr/sbin/fw_printenv", "-n", "bootinprod"];
    let Some(cur) = run(&get) else {
        say("fw_printenv bootinprod failed");
        return false;
    };
    if cur != "0" && cur != "1" {
        say!("unexpected bootinprod={cur}; left unchanged");
        return false;
    }
    if cur == value {
        return true;
    }
    if run(&["/usr/sbin/fw_setenv", "bootinprod", value]).is_none() {
        say!("fw_setenv bootinprod {value} failed");
        return false;
    }
    sys::sync();
    if run(&get).as_deref() != Some(value) {
        say!("bootinprod did not change to {value}");
        return false;
    }
    true
}

/// PID 1 duties on the reader: mounts, cells on, and bootinprod cleared so the next
/// power-on boots stock. Failures are logged; the caller carries on.
pub fn reader_init() {
    let nosuid_nodev = libc::MS_NOSUID | libc::MS_NODEV;
    let _ = sys::mount("devtmpfs", "/dev", "devtmpfs", 0, "");
    let _ = sys::mount("proc", "/proc", "proc", 0, "");
    let _ = sys::mount("sysfs", "/sys", "sysfs", 0, "");
    let _ = sys::mount("tmpfs", "/run", "tmpfs", nosuid_nodev, "size=1m");
    let _ = sys::mount("tmpfs", "/tmp", "tmpfs", nosuid_nodev, "size=4m");
    let _ = sys::mount("configfs", "/sys/kernel/config", "configfs", 0, "");
    let _ = sys::mount("debugfs", "/sys/kernel/debug", "debugfs", 0, "");
    say("init started");
    // The kernel waits 1 s by default before it looks at a stick it has found; the stick is
    // usually found after this, so it saves that second on a boot from the stick.
    if let Err(e) = write_file("/sys/module/usb_storage/parameters/delay_use", "0") {
        say!("usb-storage delay not changed: {e}");
    }

    let cmdline = read_file("/proc/cmdline").unwrap_or_default();
    let cell_type = model::record().and_then(|r| model::cell_type(&r, &cmdline));
    match cell_type {
        None => say("no valid cell type in the EEPROM; display stays off"),
        Some(t) => {
            if write_file(&format!("{DISPLAY_DEV}cells_model"), t).is_err() {
                say!("could not set cells_model={t}");
            }
        }
    }
    read_cells();
    show(messages::STARTING);
    say!(
        "cells on (type {}, {} cells)",
        cell_type.unwrap_or(""),
        cells()
    );

    for _ in 0..1000 {
        if Path::new("/dev/mmcblk0").exists() {
            break;
        }
        msleep(10);
    }
    if !set_bootinprod("0") {
        show("err env");
        say("bootinprod NOT cleared: the next power-on may boot the stick again");
        msleep(3000);
    }
    if read_file("/sys/bus/platform/devices/reboot-marker/ready").as_deref() != Some("1") {
        say("reboot marker not ready: a restart may power the reader off instead");
    }
}

/// Where the time since boot went, for the log: the CPU's share and each disk's reads and
/// writes. From /proc/stat and /proc/diskstats.
pub fn boot_stats() -> String {
    let stat = std::fs::read_to_string("/proc/stat").unwrap_or_default();
    let disks = std::fs::read_to_string("/proc/diskstats").unwrap_or_default();
    format!("at {:.1} s: {}", now(), load_text(&stat, &disks))
}

fn load_text(stat: &str, disks: &str) -> String {
    let mut parts = Vec::new();
    // user nice system idle iowait irq softirq, in hundredths of a second
    let cpu: Vec<u64> = stat.lines().next().unwrap_or("").split_whitespace().skip(1).filter_map(|v| v.parse().ok()).collect();
    if let [user, nice, system, idle, iowait, rest @ ..] = &cpu[..] {
        let busy = user + nice + system + rest.iter().take(3).sum::<u64>();
        let total = busy + idle + iowait;
        if let (Some(busy), Some(waiting)) = ((busy * 100).checked_div(total), (iowait * 100).checked_div(total)) {
            parts.push(format!("cpu busy {busy}%, waiting for disks {waiting}%"));
        }
    }
    for line in disks.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        let whole = |n: &str| n.strip_prefix("mmcblk").is_some_and(|r| r.chars().all(|c| c.is_ascii_digit())) || (n.starts_with("sd") && n.len() == 3);
        let n = |i: usize| f.get(i).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        if f.len() > 12 && whole(f[2]) && n(3) + n(7) > 0 {
            parts.push(format!("{} read {} kB in {} ms, wrote {} kB in {} ms, busy {} ms", f[2], n(5) / 2, n(6), n(9) / 2, n(10), n(12)));
        }
    }
    parts.join("; ")
}

/// Takes the cell count from the display driver: 40, or 20 for anything else.
pub fn read_cells() {
    if let Some(n) = read_file(&format!("{DISPLAY_DEV}nb_cells")) {
        CELLS.store(if n.trim() == "40" { 40 } else { 20 }, Ordering::Relaxed);
    }
}

/// Mounts the first vfat USB disk carrying the leaven activation marker. Partitions first: the
/// kernel complains of a whole disk that has them.
pub fn mount_stick() -> bool {
    let flags = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
    for d in 'a'..='h' {
        for part in [1, 2, 3, 4, 0] {
            let node = if part == 0 { format!("/dev/sd{d}") } else { format!("/dev/sd{d}{part}") };
            if !Path::new(&node).exists() || sys::mount(&node, STICK, "vfat", flags, "").is_err() {
                continue;
            }
            if Path::new(&format!("{STICK}/{MARKER}")).exists() {
                return true;
            }
            sys::umount(STICK);
        }
    }
    false
}

pub fn any_usb_disk() -> bool {
    ('a'..='h').any(|d| Path::new(&format!("/dev/sd{d}")).exists())
}

/// The eventN number of the named device in /proc/bus/input/devices.
fn input_event_number(devices: &str, name: &str) -> Option<u32> {
    let wanted = format!("N: Name=\"{name}\"");
    let block = devices.split("\n\n").find(|b| b.lines().any(|l| l == wanted))?;
    let handlers = block.lines().find_map(|l| l.strip_prefix("H: Handlers="))?;
    // The reader's kernel has no kbd handler, so the list can be just "event0".
    handlers.split_whitespace().find_map(|h| h.strip_prefix("event")?.parse().ok())
}

/// Opens an input device by name, non-blocking.
pub fn open_input(name: &str) -> Option<File> {
    let devices = std::fs::read_to_string("/proc/bus/input/devices").ok()?;
    let event = input_event_number(&devices, name)?;
    let f = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(format!("/dev/input/event{event}")).ok()?;
    sys::use_boot_time(&f).map_err(|e| say!("{name}: no event times: {e}")).ok()?;
    Some(f)
}

/// Reads all input events that are queued (non-blocking device). All, because a press whose
/// release is still in the queue would look like a key held since then.
pub fn read_events(f: &mut File) -> io::Result<Vec<sys::InputEvent>> {
    let mut events = Vec::new();
    let mut buf = [0u8; 64 * sys::INPUT_EVENT_SIZE];
    loop {
        match f.read(&mut buf) {
            Ok(n) => {
                events.extend(buf[..n].chunks_exact(sys::INPUT_EVENT_SIZE).map(sys::InputEvent::from_bytes));
                if n < buf.len() {
                    return Ok(events);
                }
            }
            Err(_) if !events.is_empty() => return Ok(events),
            Err(e) => return Err(e),
        }
    }
}

pub fn append_file(path: &str, data: &[u8]) -> io::Result<()> {
    let mut f = OpenOptions::new().append(true).create(true).mode(0o644).open(path)?;
    f.write_all(data)?;
    f.sync_all()
}

pub fn dump_kernel_log(path: &str) {
    if let Some(log) = sys::kernel_log() {
        let _ = append_file(path, b"--- dmesg\n");
        let _ = append_file(path, &log);
    }
}

/// The kernel's log is a ring: once full, old lines drop off the front, so a position in it
/// goes stale. The last lines saved find the place again; stamps alone don't, as the
/// reader's clock ticks in 10 ms and many lines share one. Everything if they are gone.
pub fn after<'a>(all: &'a str, anchor: &str) -> &'a str {
    match all.rfind(anchor) {
        Some(at) if !anchor.is_empty() => &all[at + anchor.len()..],
        _ => all,
    }
}

pub fn last_lines(text: &str, n: usize) -> &str {
    let start = text.trim_end_matches('\n').rmatch_indices('\n').nth(n - 1).map_or(0, |(i, _)| i + 1);
    &text[start..]
}

/// The kernel's log without the lines from `say`: those are in our own.
fn without_ours(kernel: &str) -> String {
    kernel.split_inclusive('\n').filter(|line| !line.contains("] dumbfw: ")).collect()
}

/// How far the session's log is on the stick, and how big the file was then.
#[derive(Default)]
struct Saved {
    size: u64,
    ours: usize,
    kernel: String,
}

static SAVED: Mutex<Saved> = Mutex::new(Saved { size: 0, ours: 0, kernel: String::new() });

impl Saved {
    /// What to add to a file of `size` bytes. One that isn't as we left it, so another stick
    /// or a deleted file, gets everything.
    fn next(&mut self, size: u64, title: &str, ours: &str, kernel: &str) -> String {
        let goes_on = size > 0 && size == self.size;
        if !goes_on {
            *self = Saved::default();
        }
        let more = if goes_on { " (continued)" } else { "" };
        let text = format!("\n==== dumbfw {title}{more} ====\n{}--- dmesg\n{}", &ours[self.ours..], after(kernel, &self.kernel));
        *self = Saved { size: size + text.len() as u64, ours: ours.len(), kernel: last_lines(kernel, 3).into() };
        text
    }
}

/// Adds the log to the file, only what is new since the last time in this session.
pub fn save_log(path: &str, title: &str) {
    let mut saved = SAVED.lock().unwrap_or_else(|e| e.into_inner());
    let size = std::fs::metadata(path).map_or(0, |m| m.len());
    let kernel = sys::kernel_log().unwrap_or_default();
    let text = saved.next(size, title, &log_text(), &without_ours(&String::from_utf8_lossy(&kernel)));
    // Cut off on a full or pulled stick: everything again next time.
    if append_file(path, text.as_bytes()).is_err() {
        *saved = Saved::default();
    }
}

pub fn stop_here() -> ! {
    loop {
        unsafe { libc::pause() };
    }
}

/// A panic in PID 1 would hang the reader, so log it, show it and reboot to stock.
/// `cleanup`, for hardware that must not stay on, runs after the log line as it may hang.
pub fn install_panic_hook(cleanup: fn()) {
    std::panic::set_hook(Box::new(move |info| {
        say!("panic: {info}");
        cleanup();
        show("err crash");
        if std::process::id() == 1 {
            sys::sync();
            msleep(3000);
            sys::reboot();
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::{after, last_lines, without_ours, Saved};

    #[test]
    fn a_later_save_adds_only_what_is_new() {
        let mut saved = Saved::default();
        let first = saved.next(0, "boot", "a\n", "k\n");
        assert_eq!(first, "\n==== dumbfw boot ====\na\n--- dmesg\nk\n");
        let size = first.len() as u64;
        let second = saved.next(size, "session", "a\nb\n", "k\nl\n");
        assert_eq!(second, "\n==== dumbfw session (continued) ====\nb\n--- dmesg\nl\n");
        // Another stick, with a log of its own, and then one without.
        assert_eq!(saved.next(7, "session", "a\nb\n", "k\nl\n"), "\n==== dumbfw session ====\na\nb\n--- dmesg\nk\nl\n");
        assert_eq!(saved.next(0, "session", "a\n", "k\n"), first.replace("boot", "session"));
    }

    #[test]
    fn our_lines_are_not_in_the_kernel_log_too() {
        let kernel = "<6>[    0.000000] Linux version 6.6.164-dumbfw\n<12>[    1.496162] dumbfw: ready\n<6>[ 2122.658149] PM: suspend exit\n";
        assert_eq!(without_ours(kernel), "<6>[    0.000000] Linux version 6.6.164-dumbfw\n<6>[ 2122.658149] PM: suspend exit\n");
        assert_eq!(without_ours("<12>[    1.496162] dumbfw: ready\n"), "");
    }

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

    #[test]
    fn beats_fall_on_whole_multiples() {
        use super::next_beat;
        assert_eq!(next_beat(0.0, 10.0), 10.0);
        assert_eq!(next_beat(9.999, 10.0), 10.0);
        assert_eq!(next_beat(10.0, 10.0), 20.0);
        assert_eq!(next_beat(61.5, 60.0), 120.0);
    }

    #[test]
    fn load() {
        let stat = "cpu  100 0 50 800 50 0 0 0 0 0\ncpu0 100 0 50 800 50 0 0 0 0 0\n";
        let disks = "   8       0 sda 40 0 2048 300 0 0 0 0 0 310 300\n 179 0 mmcblk0 10 0 64 20 2 0 8 4 0 25 24 0 0 0 0\n 179 1 mmcblk0p1 10 0 64 20 0 0 0 0 0 20 20\n   7 0 loop0 0 0 0 0 0 0 0 0 0 0 0\n";
        assert_eq!(
            super::load_text(stat, disks),
            "cpu busy 15%, waiting for disks 5%; sda read 1024 kB in 300 ms, wrote 0 kB in 0 ms, busy 310 ms; mmcblk0 read 32 kB in 20 ms, wrote 4 kB in 4 ms, busy 25 ms"
        );
    }

    #[test]
    fn input_event_number_with_and_without_kbd() {
        let devices = "I: Bus=0019\nN: Name=\"stm32hw-keypad\"\nH: Handlers=event0 \nB: EV=13\n\n\
                       I: Bus=0019\nN: Name=\"dumbfw-buttons\"\nH: Handlers=kbd event1 \n";
        assert_eq!(super::input_event_number(devices, "stm32hw-keypad"), Some(0));
        assert_eq!(super::input_event_number(devices, "dumbfw-buttons"), Some(1));
        assert_eq!(super::input_event_number(devices, "other"), None);
    }

    #[test]
    fn text_to_cells() {
        let cells = super::text_cells("xX%:-⢎⡱⠀⣿");
        assert_eq!(cells[..9], [0x2d, 0x6d, 0x29, 0x31, 0x24, 0x8e, 0x71, 0, 0xff]);
        assert!(cells[9..].iter().all(|&c| c == 0));
        assert_eq!(super::text_cells("Zoë’s (2)")[..9], super::text_cells("Zoe's (2)")[..9]);
        // Each sign of ASCII has its own cell.
        let mut all: Vec<u8> = (' '..='~').map(super::nabcc).collect();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), 95);
    }

    #[test]
    fn run_captures_stdout_and_exit_status() {
        assert_eq!(super::run(&["/bin/sh", "-c", "printf '1\n\n'"]).as_deref(), Some("1"));
        assert_eq!(super::run(&["/bin/sh", "-c", "echo x; exit 3"]), None);
        assert_eq!(super::run(&["/nonexistent"]), None);
    }
}
