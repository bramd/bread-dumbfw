// SPDX-License-Identifier: MIT
//! The USB side: the HID gadget on FunctionFS, its control requests and its two endpoints.
//! Reports from the host go to `handle_output`, as those from Bluetooth hosts.

use super::*;
use dumbfw::sys::raw_write;

const GADGET: &str = "/sys/kernel/config/usb_gadget/dumbfw";
const FFS: &str = "/dev/ffs-hid";

fn put(dir: &str, name: &str, value: &str) -> Option<()> {
    let path = format!("{dir}/{name}");
    dumbfw::write_file(&path, value).map_err(|e| say!("cannot write {path}: {e}")).ok()
}

pub(super) fn setup_gadget(m: &Model) -> Option<File> {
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

pub(super) fn handle_setup(ep0: &File, req: &[u8]) {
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

/// The controller's pull-up on or off, as if the cable came or went: the controller has no
/// VBUS line, so it never sees that itself.
pub(super) fn soft_connect(on: bool) -> std::io::Result<()> {
    let udc = fs::read_dir("/sys/class/udc")?.find_map(|e| e.ok()).ok_or(std::io::ErrorKind::NotFound)?;
    fs::write(udc.path().join("soft_connect"), if on { "connect" } else { "disconnect" })
}

fn open_ep(n: u32) -> Option<File> {
    OpenOptions::new().read(true).write(true).open(format!("{FFS}/ep{n}")).ok()
}

pub(super) fn out_thread() {
    let Some(ep) = open_ep(2) else {
        return say("usb: no endpoint for braille");
    };
    let mut buf = [0u8; 64];
    loop {
        match raw_read(&ep, &mut buf) {
            Ok(n) if n > 0 => handle_output(Target::Usb, false, &buf[..n]),
            _ => msleep(100), // the host left: the next read waits for one
        }
    }
}

/// Sends the latest key state whenever it changes. Writes block until the host
/// polls, so they live here and not in the main loop.
pub(super) fn in_thread() {
    let Some(ep) = open_ep(1) else {
        // USB didn't come up: no keys go out that way, and no tries every 100 ms.
        return say("usb: no endpoint for keys");
    };
    let mut last: Option<Vec<u8>> = None;
    loop {
        let r = {
            let mut st = fw().keys_changed.wait_while(fw().state.lock().unwrap(), |s| !s.keys_dirty).unwrap();
            st.keys_dirty = false;
            st.usb_keys_report()
        };
        // The same standard report again isn't sent, as over Bluetooth. HumanWare's goes as
        // always.
        if r[0] == REP_STANDARD && last.as_ref() == Some(&r) {
            continue;
        }
        if raw_write(&ep, &r).ok() == Some(r.len()) {
            last = Some(r);
        } else {
            last = None;
            msleep(100);
            fw().state.lock().unwrap().keys_dirty = true; // retry once the host is there
        }
    }
}
