// SPDX-License-Identifier: MIT
//! The USB side: the HID gadget on FunctionFS, its control requests and its two endpoints.
//! Each has a thread, as each waits for the host.
//! Reports from the host go to `handle_output`, as those from Bluetooth hosts.
//!
//! On FunctionFS, not the kernel's f_hid: the drivers send cells with SET_REPORT and need an
//! OUT endpoint, and f_hid (6.6) stalls SET_REPORT when there is one.

use super::*;
use dumbfw::sys::raw_write;

const GADGET: &str = "/sys/kernel/config/usb_gadget/dumbfw";
const FFS: &str = "/dev/ffs-hid";

impl Shared {
    /// Nothing while the bus is suspended: the kernel would take the report but might never send
    /// it, nor any later.
    pub(super) fn send_usb_keys(&mut self) {
        if self.hosts.connected(Target::Usb) && !self.usb_asleep {
            let keys = self.usb_keys();
            let protocol = self.hosts.protocol(Target::Usb).unwrap_or(Protocol::HumanWare);
            let _ = fw().braille.send(hid::keys_in(protocol, &keys, cells()));
            if let Some(keyboard) = &fw().keyboard {
                let _ = keyboard.send(hid::keyboard_report(&keys));
                let _ = fw().media.send(hid::media_report(&keys));
            }
        }
    }

    /// A new connection is awake. Returns whether the PC was known already.
    pub(super) fn note_usb_connected(&mut self) -> bool {
        self.usb_asleep = false;
        self.hosts.connected(Target::Usb)
    }

    pub(super) fn note_usb_asleep(&mut self, asleep: bool) {
        if std::mem::replace(&mut self.usb_asleep, asleep) != asleep {
            say_seldom!("usb: bus {}", if asleep { "suspended" } else { "resumed" });
            self.send_usb_keys(); // a key released meanwhile
        }
    }

    /// The keys as the PC on USB may know them: all up with a slot in use.
    fn usb_keys(&self) -> [u8; 256] {
        if self.hosts.active() == Target::Usb { self.pressed } else { [0; 256] }
    }
}

fn put(dir: &str, name: &str, value: &str) -> Option<()> {
    let path = format!("{dir}/{name}");
    dumbfw::write_file(&path, value).map_err(|e| say!("cannot write {path}: {e}")).ok()
}

/// Brings the gadget up, with the threads of its endpoints; returns endpoint 0, for `serve`.
pub(super) fn start(m: &Model, braille: mpsc::Receiver<Vec<u8>>, keyboard: mpsc::Receiver<Vec<u8>>, media: mpsc::Receiver<Vec<u8>>) -> Option<File> {
    let ep0 = setup_gadget(m)?;
    std::thread::spawn(|| in_thread(1, braille));
    if fw().keyboard.is_some() {
        std::thread::spawn(|| in_thread(3, keyboard));
        std::thread::spawn(|| in_thread(3, media));
    }
    Some(ep0)
}

fn controller() -> Option<fs::DirEntry> {
    fs::read_dir("/sys/class/udc").ok()?.find_map(|e| e.ok())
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
    std::os::unix::fs::symlink(format!("{GADGET}/functions/ffs.hid"), format!("{GADGET}/configs/c.1/ffs.hid"))
        .map_err(|e| say!("cannot link function: {e}")).ok()?;
    let _ = fs::create_dir(FFS);
    sys::mount("hid", FFS, "functionfs", 0, "").map_err(|e| say!("cannot mount functionfs: {e}")).ok()?;
    let ep0 = OpenOptions::new().read(true).write(true).open(format!("{FFS}/ep0")).map_err(|e| say!("cannot open ep0: {e}")).ok()?;
    let descs = hid::ffs_descriptors(fw().report_desc.len(), fw().keyboard.is_some());
    let strs = hid::ffs_strings();
    if raw_write(&ep0, &descs).ok() != Some(descs.len()) || raw_write(&ep0, &strs).ok() != Some(strs.len()) {
        say!("FunctionFS descriptors rejected: {}", std::io::Error::last_os_error());
        return None;
    }
    let Some(udc) = controller() else {
        say("no USB device controller to bind");
        return None;
    };
    let udc = udc.file_name().to_string_lossy().into_owned();
    put(GADGET, "UDC", &udc)?;
    say!("gadget 1c71:{:04x} \"{}\" bound to {udc}", m.pid, m.product);
    Some(ep0)
}

/// Answers the control requests, and wakes the main loop for what it must know. Not in that
/// loop: when the cable goes in the middle of a request, the rest of it never comes. The main
/// loop's `soft_connect` then ends the wait.
pub(super) fn serve(ep0: File) -> mpsc::Receiver<Event> {
    let (sender, events) = mpsc::channel();
    std::thread::spawn(out_thread);
    std::thread::spawn(move || loop {
        handle_events(&ep0, |event| {
            let _ = sender.send(event);
            wake_main();
        });
    });
    events
}

#[derive(Debug, PartialEq)]
pub(super) enum Event {
    Connected,
    Disconnected,
    Asleep(bool),
}

/// Answers the control requests that are waiting and passes on the rest, all in order.
pub(super) fn handle_events(ep0: &File, mut on: impl FnMut(Event)) {
    let mut buf = [0u8; 4 * 12]; // struct usb_functionfs_event: 8-byte setup, type, 3 pad
    let n = raw_read(ep0, &mut buf).unwrap_or(0);
    if n == 0 {
        msleep(10); // not over and over
    }
    for ev in buf[..n].chunks_exact(12) {
        match ev[8] {
            2 => on(Event::Connected),    // ENABLE
            3 => on(Event::Disconnected), // DISABLE
            4 => handle_setup(ep0, &ev[..8]),
            5 => on(Event::Asleep(true)),  // SUSPEND
            6 => on(Event::Asleep(false)), // RESUME
            _ => {}
        }
    }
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
        // GET_DESCRIPTOR(report), of the keyboard's interface or the first.
        (0x81, 0x06) if value >> 8 == 0x22 => return reply(if req[4] == 1 { &hid::KEYBOARD_DESCRIPTOR } else { &fw().report_desc }),
        // GET_REPORT
        (0xa1, 0x01) => {
            let keys = fw().state.lock().unwrap().usb_keys();
            match hid::requested((value >> 8) as u8, value as u8, &keys, cells(), fw().keyboard.is_some()) {
                Some(report) => return reply(&report),
                None => say_seldom!("GET_REPORT 0x{value:04x} not supported"),
            }
        }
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

/// The controller's pull-up on or off, as if the cable came or went.
pub(super) fn soft_connect(on: bool) -> std::io::Result<()> {
    let udc = controller().ok_or(std::io::ErrorKind::NotFound)?;
    fs::write(udc.path().join("soft_connect"), if on { "connect" } else { "disconnect" })
}

fn open_ep(n: u32) -> Option<File> {
    OpenOptions::new().read(true).write(true).open(format!("{FFS}/ep{n}")).ok()
}

fn out_thread() {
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

/// Writes block until the host polls, so they live here and not in the main loop.
fn in_thread(n: u32, reports: mpsc::Receiver<Vec<u8>>) {
    match open_ep(n) {
        Some(ep) => send_keys(reports, |r| raw_write(&ep, r).ok() == Some(r.len())),
        None => say!("usb: no endpoint {n}"),
    }
}

/// Every report in order, so that fast typing loses nothing. But not what piled up while no
/// host was reading: of that only the last. The same again isn't sent, as over Bluetooth.
fn send_keys(reports: mpsc::Receiver<Vec<u8>>, mut write: impl FnMut(&[u8]) -> bool) {
    let (mut last, mut piled_up) = (Vec::new(), false);
    while let Ok(mut r) = reports.recv() {
        if std::mem::take(&mut piled_up) {
            r = reports.try_iter().last().unwrap_or(r);
        }
        if r != last {
            let began = now();
            let sent = write(&r);
            piled_up = !sent || now() - began > 0.5;
            last = if sent { r } else { Vec::new() };
        }
    }
}

/// Whether a host has the display over USB. BRLTTY resets the device right after finding it, so
/// the cues, and what a lost host does, wait until a change has held for half a second.
#[derive(Default)]
pub(super) struct Link {
    pub(super) up: bool,
    /// As last told with a cue.
    told: bool,
    changed: f64,
}

impl Link {
    /// A change counts from `since`.
    pub(super) fn set(&mut self, up: bool, since: f64) {
        if up != self.up {
            (self.up, self.changed) = (up, since);
        }
    }

    fn held(&self, now: f64) -> bool {
        now - self.changed >= 0.5
    }

    pub(super) fn gone(&self, now: f64) -> bool {
        !self.up && self.held(now)
    }

    pub(super) fn cue(&mut self, now: f64) -> Option<sound::Cue> {
        if !self.waiting() || !self.held(now) {
            return None;
        }
        self.told = self.up;
        Some(if self.up { sound::Cue::UsbConnected } else { sound::Cue::UsbDisconnected })
    }

    /// Whether a change waits to be told.
    pub(super) fn waiting(&self) -> bool {
        self.up != self.told
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_counts_after_half_a_second() {
        let mut link = Link::default();
        assert!(link.cue(10.0).is_none() && !link.waiting());
        link.set(true, 10.0);
        assert!(link.waiting() && link.cue(10.4).is_none());
        assert!(matches!(link.cue(10.5), Some(sound::Cue::UsbConnected)));
        assert!(!link.waiting() && link.cue(11.0).is_none() && !link.gone(20.0));
        link.set(false, 20.0);
        assert!(!link.gone(20.4) && link.gone(20.5));
        assert!(matches!(link.cue(20.5), Some(sound::Cue::UsbDisconnected)));
        // At once for an unplugged cable, also when the kernel tells it too.
        link.set(true, 30.0);
        link.cue(30.5);
        link.set(false, 0.0);
        link.set(false, 30.7);
        assert!(link.gone(30.7) && matches!(link.cue(30.7), Some(sound::Cue::UsbDisconnected)));
    }

    #[test]
    fn a_reset_in_between_is_not_heard() {
        let mut link = Link::default();
        // One before the first cue starts the half second again.
        link.set(true, 9.7);
        link.set(false, 9.9);
        link.set(true, 10.0);
        assert!(link.cue(10.3).is_none() && link.cue(10.5).is_some());
        link.set(false, 11.0);
        assert!(link.cue(11.3).is_none() && !link.gone(11.3));
        link.set(true, 11.4);
        assert!(!link.waiting() && link.cue(12.0).is_none());
    }

    /// What is written of these reports, all there from the start; the first write goes wrong
    /// or takes long.
    fn written(all: &[u8], first_ok: bool, first_takes: u64) -> Vec<u8> {
        let (sender, reports) = mpsc::channel();
        all.iter().for_each(|&r| sender.send(vec![r]).unwrap());
        drop(sender);
        let mut done = Vec::new();
        send_keys(reports, |r| {
            done.push(r[0]);
            if done.len() == 1 {
                msleep(first_takes);
            }
            first_ok || done.len() > 1
        });
        done
    }

    #[test]
    fn events_and_control_requests() {
        use std::io::Read;
        use std::os::{fd::OwnedFd, unix::net::UnixStream};
        let (mut kernel, ep0) = UnixStream::pair().unwrap();
        let ep0 = File::from(OwnedFd::from(ep0));
        let mut seen = Vec::new();
        // BIND, ENABLE, a request for 8 bytes of the keyboard's descriptor, SUSPEND; then the rest.
        let get_descriptor = [0x81, 0x06, 0, 0x22, 1, 0, 8, 0];
        for kinds in [&[0u8, 2, 4, 5][..], &[6, 3, 1]] {
            let events: Vec<u8> = kinds.iter().flat_map(|&kind| [&get_descriptor[..], &[kind, 0, 0, 0]].concat()).collect();
            kernel.write_all(&events).unwrap();
            handle_events(&ep0, |event| seen.push(event));
        }
        assert_eq!(seen, [Event::Connected, Event::Asleep(true), Event::Asleep(false), Event::Disconnected]);
        drop(ep0);
        let mut reply = Vec::new();
        kernel.read_to_end(&mut reply).unwrap();
        assert_eq!(reply, hid::KEYBOARD_DESCRIPTOR[..8]);
    }

    /// The pile ended in what the host had already: nothing is left of it.
    #[test]
    fn a_press_after_a_pile_goes_too() {
        let (sender, reports) = mpsc::channel();
        [1, 2, 1].into_iter().for_each(|r| sender.send(vec![r]).unwrap());
        let later = std::thread::spawn(move || {
            msleep(1500);
            [3, 1].into_iter().for_each(|r| sender.send(vec![r]).unwrap());
        });
        let mut done = Vec::new();
        send_keys(reports, |r| {
            done.push(r[0]);
            if done.len() == 1 {
                msleep(600);
            }
            true
        });
        later.join().unwrap();
        assert_eq!(done, [1, 3, 1]);
    }

    #[test]
    fn keys_go_in_order_unless_they_piled_up() {
        assert_eq!(written(&[1, 2, 2, 1, 3], true, 0), [1, 2, 1, 3]);
        assert_eq!(written(&[1, 2, 3], true, 600), [1, 3]);
        assert_eq!(written(&[1, 2, 3], false, 0), [1, 3]);
        assert_eq!(written(&[1, 2, 1], false, 0), [1, 1]);
        assert_eq!(written(&[1, 2, 1], true, 600), [1]);
    }

    #[test]
    fn a_release_waits_until_the_bus_wakes() {
        const A: u8 = KEYBOARD + 4;
        let firmware = testing::firmware();
        let (keyboard, _) = firmware.as_ref().unwrap();
        let mut st = testing::state();
        st.hosts.set_connected(Target::Usb, true);
        st.count_key(A, true);
        assert_eq!(keyboard.try_iter().last().unwrap()[2], 4);
        st.note_usb_asleep(true);
        st.count_key(A, false);
        assert!(keyboard.try_recv().is_err());
        st.note_usb_asleep(false);
        assert_eq!(keyboard.try_iter().last().unwrap()[2], 0);
        // Unplugged while asleep: the next connection gets keys at once.
        st.note_usb_asleep(true);
        st.note_usb_connected();
        st.count_key(A, true);
        assert_eq!(keyboard.try_iter().last().unwrap()[2], 4);
        st.count_key(A, false);
        // What is held for a slot is not for the PC.
        testing::pair_two(&mut st);
        st.pressed[usize::from(A)] = 1;
        st.send_usb_keys();
        assert_eq!(keyboard.try_iter().last().unwrap()[2], 0);
    }

    #[test]
    fn events_come_without_waiting_for_a_request_to_be_complete() {
        use std::os::{fd::OwnedFd, unix::net::UnixDatagram};
        let _firmware = testing::firmware();
        let (kernel, ep0) = UnixDatagram::pair().unwrap();
        let events = serve(File::from(OwnedFd::from(ep0)));
        let next = || events.recv_timeout(std::time::Duration::from_secs(5));
        let mut request = vec![0; 8];
        request.extend([2, 0, 0, 0]); // ENABLE, then a SET_REPORT of 5 bytes
        request.extend([0x21, 0x09, hid::REP_CELLS, 2, 0, 0, 5, 0, 4, 0, 0, 0]);
        kernel.send(&request).unwrap();
        assert_eq!(next(), Ok(Event::Connected));
        kernel.send(&[hid::REP_CELLS, 0, 0, 1, 0x55]).unwrap();
        kernel.send(&[0, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0]).unwrap(); // DISABLE
        assert_eq!(next(), Ok(Event::Disconnected));
        assert_eq!(testing::state().hosts.cells()[0], 0x55);
    }

    #[test]
    fn control_requests_are_answered_or_refused() {
        use std::os::{fd::OwnedFd, unix::net::UnixDatagram};
        const DOT1: u8 = 2;
        const INPUT: u8 = 1;
        const FEATURE: u8 = 3;
        let _firmware = testing::firmware();
        testing::pair_two(&mut testing::state());
        testing::state().pressed[DOT1 as usize] = 1;
        let (kernel, ep0) = UnixDatagram::pair().unwrap();
        kernel.set_nonblocking(true).unwrap();
        ep0.set_nonblocking(true).unwrap();
        let ep0 = File::from(OwnedFd::from(ep0));
        let answer = |setup: [u8; 8]| {
            kernel.send(&[&setup[..], &[4, 0, 0, 0]].concat()).unwrap();
            handle_events(&ep0, |_| {});
            let mut buf = [0; 512];
            kernel.recv(&mut buf).ok().map(|n| buf[..n].to_vec())
        };
        let get = |kind, id, len| answer([0xa1, 0x01, id, kind, 0, 0, len, 0]);
        // The PC doesn't learn what is typed for a slot.
        let none = hid::keys_report(&[0; 256]);
        assert_eq!(get(INPUT, hid::REP_KEYS, 64).as_ref(), Some(&none));
        testing::state().hosts.select(Target::Usb);
        let dot1 = hid::keys_report(&testing::state().pressed);
        assert_ne!(dot1, none);
        assert_eq!(get(INPUT, hid::REP_KEYS, 64).as_ref(), Some(&dot1));
        assert_eq!(get(INPUT, hid::REP_KEYS, 3).as_deref(), Some(&dot1[..3]));
        assert_eq!(get(INPUT, 99, 64), None);
        assert_eq!(get(FEATURE, hid::REP_KEYS, 64), None);
        // SET_IDLE and SET_PROTOCOL: read, not stalled.
        assert_eq!([0x0a, 0x0b].map(|request| answer([0x21, request, 0, 0, 0, 0, 0, 0])), [None, None]);
        // More than a report of ours can have, 300 bytes: the stall is an empty write.
        assert_eq!(answer([0x21, 0x09, hid::REP_CELLS, 2, 0, 0, 44, 1]), Some(vec![]));
    }

    #[test]
    fn cells_by_control_request() {
        use std::os::{fd::OwnedFd, unix::net::UnixDatagram};
        let _firmware = testing::firmware();
        // Datagrams keep a request and its data apart, as endpoint 0 does.
        let (kernel, ep0) = UnixDatagram::pair().unwrap();
        ep0.set_nonblocking(true).unwrap();
        let ep0 = File::from(OwnedFd::from(ep0));
        let set_report = |kind: u8, data: &[u8]| {
            kernel.send(&[0x21, 0x09, data[0], kind, 0, 0, data.len() as u8, 0, 4, 0, 0, 0]).unwrap();
            kernel.send(data).unwrap();
            handle_events(&ep0, |_| {});
            testing::state().hosts.cells()[..3].to_vec()
        };
        assert_eq!(set_report(2, &[hid::REP_CELLS, 0, 0, 2, 0x11, 0x22]), [0x11, 0x22, 0]);
        // As a feature report it is read, but it isn't braille.
        assert_eq!(set_report(3, &[hid::REP_CELLS, 0, 0, 2, 0x33, 0x44]), [0x11, 0x22, 0]);
        // Not ours: its data is left unread, which makes FunctionFS stall.
        set_report(2, &[hid::REP_KEYBOARD, 1]);
        assert_eq!(raw_read(&ep0, &mut [0; 8]).unwrap(), 2);
    }
}
