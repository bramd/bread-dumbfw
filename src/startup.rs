// SPDX-License-Identifier: MIT
//! Running as PID 1: the reader made ready, what the start took, and what happens when the
//! program stops.

use crate::{cells, messages, model, msleep, now, read_cells, read_file, run, say, show, sys, write_file, DISPLAY_DEV};
use std::path::Path;

/// Only 0 or 1 is expected, as in leaven's clear-bootinprod.
fn set_bootinprod(value: &str, run: &mut dyn FnMut(&[&str]) -> Option<String>) -> bool {
    let get = ["/usr/sbin/fw_printenv", "-n", "bootinprod"];
    let Some(current) = run(&get) else {
        say("fw_printenv bootinprod failed");
        return false;
    };
    if current == value {
        return true;
    }
    if !["0", "1"].contains(&current.as_str()) {
        say!("unexpected bootinprod={current}; left unchanged");
        return false;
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

/// The next start is from the stick; that start clears it.
pub fn start_stick_next() -> bool {
    set_bootinprod("1", &mut run)
}

/// PID 1 duties on the reader: mounts, cells on, and bootinprod cleared so the next
/// power-on doesn't boot the stick again. The caller carries on after a failure.
/// Returns whether the cells' type is known. Without it they stay dark.
pub fn reader_init() -> bool {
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
    show(messages::STAY_STARTING.text);
    say!("{} cells, type {}", cells(), cell_type.unwrap_or("unknown"));

    for _ in 0..1000 {
        if Path::new("/dev/mmcblk0").exists() {
            break;
        }
        msleep(10);
    }
    if !set_bootinprod("0", &mut run) {
        show("err env");
        say("bootinprod NOT cleared: the next power-on may boot the stick again");
        msleep(3000);
    }
    if read_file("/sys/bus/platform/devices/reboot-marker/ready").as_deref() != Some("1") {
        say("reboot marker not ready: a restart may power the reader off instead");
    }
    cell_type.is_some()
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
    // user nice system idle iowait irq softirq steal, in hundredths of a second
    let cpu: Vec<u64> = stat.lines().next().unwrap_or("").split_whitespace().skip(1).filter_map(|v| v.parse().ok()).collect();
    if let [user, nice, system, idle, iowait, rest @ ..] = &cpu[..] {
        let busy = user + nice + system + rest.iter().take(3).sum::<u64>();
        let total = (busy + idle + iowait).max(1);
        parts.push(format!("cpu busy {}%, waiting for disks {}%", busy * 100 / total, iowait * 100 / total));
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
    use super::*;

    /// The bootloader's variable: whether it was as wanted in the end, its value, and how often it was written.
    fn after_setting(to: &str, value: Option<&str>, takes: bool) -> (bool, Option<String>, usize) {
        let (mut value, mut writes) = (value.map(String::from), 0);
        let ok = set_bootinprod(to, &mut |argv| match argv {
            ["/usr/sbin/fw_printenv", "-n", "bootinprod"] => value.clone(),
            ["/usr/sbin/fw_setenv", "bootinprod", new] => {
                writes += 1;
                if takes {
                    value = Some(new.to_string());
                }
                Some(String::new())
            }
            _ => panic!("{argv:?}"),
        });
        (ok, value, writes)
    }

    #[test]
    fn bootinprod_is_only_written_when_needed_and_known() {
        assert_eq!(after_setting("0", Some("1"), true), (true, Some("0".into()), 1));
        assert_eq!(after_setting("0", Some("0"), true), (true, Some("0".into()), 0));
        assert_eq!(after_setting("0", Some("7"), true), (false, Some("7".into()), 0));
        assert_eq!(after_setting("0", None, true), (false, None, 0));
        // Written, but still the old value.
        assert_eq!(after_setting("0", Some("1"), false), (false, Some("1".into()), 1));
        // To start the stick.
        assert_eq!(after_setting("1", Some("0"), true), (true, Some("1".into()), 1));
        assert_eq!(after_setting("1", Some("1"), true), (true, Some("1".into()), 0));
    }

    #[test]
    fn load() {
        let stat = "cpu  60 30 20 800 50 10 20 10 500 0\ncpu0 60 30 20 800 50 10 20 10 500 0\n";
        let disks = "   8       0 sda 40 0 2048 300 0 0 0 0 0 310 300\n   8 1 sda1 40 0 2048 300 0 0 0 0 0 310 300\n   8 16 sdb 0 0 0 0 0 0 0 0 0 0 0\n 179 0 mmcblk0 10 0 64 20 2 0 8 4 0 25 24 0 0 0 0\n 179 1 mmcblk0p1 10 0 64 20 0 0 0 0 0 20 20\n   7 0 loop0 10 0 64 20 0 0 0 0 0 20 20\n";
        assert_eq!(
            load_text(stat, disks),
            "cpu busy 15%, waiting for disks 5%; sda read 1024 kB in 300 ms, wrote 0 kB in 0 ms, busy 310 ms; mmcblk0 read 32 kB in 20 ms, wrote 4 kB in 4 ms, busy 25 ms"
        );
    }
}
