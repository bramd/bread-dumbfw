// SPDX-License-Identifier: MIT
//! What dumbfw and the key tester are made of, and the small helpers they share.

pub mod btchip;
pub mod bluez;
mod braille;
mod bq24075;
mod bq25895;
pub mod bthid;
pub mod btsnoop;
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
mod log;
pub mod messages;
pub mod model;
pub mod nxp88w8997;
mod rtl8723ds;
pub mod partition;
pub mod power_test;
pub mod rt9428;
pub mod sdp;
pub mod settings;
pub mod sleep;
pub mod sound;
mod startup;
pub mod status;
pub mod sys;
pub mod tusb320;
pub mod uart;
mod usb3751;
pub mod wakeups;

pub use braille::{cells, read_cells, show, text_cells, DISPLAY_DEV};
pub use log::{after, last_lines, log_text, log_to, save_log, say, say_seldom};
pub use startup::{boot_stats, install_panic_hook, reader_init, stop_here};

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

pub const STICK: &str = "/mnt";
pub const MARKER: &str = "boottoprod.cca106dead404bcdbfa2092c5c89ffda";
pub const KEYPAD_NAME: &str = "stm32hw-keypad";
/// Our gpio-keys node's label (device/dts/): power, volume and OK buttons.
pub const BUTTONS_NAME: &str = "dumbfw-buttons";
/// The lines of the fuel gauge, the charger and, but for the BI 40X, the cable (device/dts/).
pub const WAKE_NAME: &str = "dumbfw-wake";

pub fn now() -> f64 {
    seconds(libc::CLOCK_BOOTTIME)
}

fn seconds(clock: libc::clockid_t) -> f64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(clock, &mut t) };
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

/// Writes to an existing file (sysfs, configfs), as one write.
pub fn write_file(path: &str, text: &str) -> io::Result<()> {
    OpenOptions::new().write(true).open(path)?.write_all(text.as_bytes())
}

/// The first line of a file.
pub fn read_file(path: &str) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    Some(text.lines().next().unwrap_or("").to_string())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn beats_fall_on_whole_multiples() {
        assert_eq!(next_beat(0.0, 10.0), 10.0);
        assert_eq!(next_beat(9.999, 10.0), 10.0);
        assert_eq!(next_beat(10.0, 10.0), 20.0);
        assert_eq!(next_beat(61.5, 60.0), 120.0);
    }

    #[test]
    fn input_event_number_with_and_without_kbd() {
        let devices = "I: Bus=0019\nN: Name=\"stm32hw-keypad\"\nH: Handlers=event0 \nB: EV=13\n\n\
                       I: Bus=0019\nN: Name=\"dumbfw-buttons\"\nH: Handlers=kbd event1 \n";
        assert_eq!(input_event_number(devices, "stm32hw-keypad"), Some(0));
        assert_eq!(input_event_number(devices, "dumbfw-buttons"), Some(1));
        assert_eq!(input_event_number(devices, "other"), None);
    }

    #[test]
    fn run_captures_stdout_and_exit_status() {
        assert_eq!(run(&["/bin/sh", "-c", "printf '1\n\n'"]).as_deref(), Some("1"));
        assert_eq!(run(&["/bin/sh", "-c", "echo x; exit 3"]), None);
        assert_eq!(run(&["/nonexistent"]), None);
    }

    #[test]
    fn all_queued_events_are_read() {
        let (mut keypad, reader) = std::os::unix::net::UnixStream::pair().unwrap();
        reader.set_nonblocking(true).unwrap();
        let mut reader = File::from(std::os::fd::OwnedFd::from(reader));
        assert_eq!(read_events(&mut reader).err().unwrap().kind(), io::ErrorKind::WouldBlock);
        // Just as many as fit, and more.
        for count in [1, 64, 100] {
            keypad.write_all(&vec![0; count * sys::INPUT_EVENT_SIZE]).unwrap();
            assert_eq!(read_events(&mut reader).unwrap().len(), count);
        }
    }
}
