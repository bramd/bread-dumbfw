// SPDX-License-Identifier: MIT
//! `Session` without a chip: a test plays the kernel's management socket, the chip's link
//! events, the devices that connect or are called, and the firmware.

use super::*;
use crate::hosts::{Hosts, Target::Slot};
use std::cell::RefCell;
use std::io::{self, Read, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::net::{UnixDatagram, UnixStream};
use std::sync::Mutex;

const A: &str = "00:00:5E:00:53:01";
const B: &str = "00:00:5E:00:53:02";
const C: &str = "00:00:5E:00:53:03";
const D: &str = "00:00:5E:00:53:04";
const KEY: LinkKey = LinkKey { kind: 7, value: [0xab; 16] };

/// What a device does when we call it.
#[derive(Clone, Copy, Default, PartialEq)]
enum Answers {
    #[default]
    AtOnce,
    /// It rings until `World::pick_up`.
    Later,
    Never,
}

/// Our calls. Per thread, as each test has its own.
#[derive(Default)]
struct Phone {
    answers: Answers,
    /// Whom we called on which channel, since the last look.
    called: Vec<(String, u16)>,
    /// The devices' ends of those channels.
    ends: Vec<UnixStream>,
}

thread_local!(static PHONE: RefCell<Phone> = RefCell::default());

/// In place of `bluez::connect`.
pub fn connect(address: &str, psm: u16) -> io::Result<File> {
    PHONE.with_borrow_mut(|phone| {
        phone.called.push((address.into(), psm));
        if phone.answers == Answers::Never {
            return Err(io::ErrorKind::HostUnreachable.into());
        }
        let (mut ours, theirs) = UnixStream::pair()?;
        ours.set_nonblocking(true)?;
        theirs.set_nonblocking(true)?;
        if phone.answers == Answers::Later {
            while ours.write(&[0; 4096]).is_ok() {} // full: not writable, like a channel that isn't open yet
        }
        phone.ends.push(theirs);
        Ok(File::from(OwnedFd::from(ours)))
    })
}

/// In place of `bluez::link`: the first link, called by us.
pub fn link(_: u16, _: &str) -> io::Result<bluez::Link> {
    Ok(bluez::Link { handle: 1, lead: true, ours: true })
}

/// The firmware: what it wants, and what it was told.
struct Fake {
    wanted: Mutex<Wanted>,
    told: Mutex<Vec<String>>,
    /// Whether a device that pairs is still wanted.
    pairs: Mutex<bool>,
    /// With real slots, these say what is wanted.
    slots: Mutex<Option<Hosts>>,
    reports: Mutex<Vec<(String, Vec<u8>)>>,
    unwelcome: Mutex<Option<String>>,
    keep: Mutex<Vec<(String, u8)>>,
}

impl Fake {
    fn tell(&self, what: String) {
        self.told.lock().unwrap().push(what);
    }

    fn told(&self) -> Vec<String> {
        std::mem::take(&mut self.told.lock().unwrap())
    }

    fn want(&self, change: impl FnOnce(&mut Wanted)) {
        change(&mut self.wanted.lock().unwrap());
    }

    fn slots<T>(&self, change: impl FnOnce(&mut Hosts) -> T) -> T {
        let mut slots = self.slots.lock().unwrap();
        let slots = slots.get_or_insert_default();
        let result = change(slots);
        self.want(|w| (w.pairing, w.keys, w.connect) = (slots.pairing(), slots.keys(), slots.wanted_address(0.0).map(String::from)));
        result
    }
}

impl Reader for Fake {
    fn chip(&self, _: &str) {}
    fn wanted(&self) -> Wanted {
        let w = self.wanted.lock().unwrap();
        Wanted { pairing: w.pairing, keys: w.keys.clone(), connect: w.connect.clone(), presses: w.presses }
    }
    fn reports(&self) -> Vec<(String, Vec<u8>)> {
        std::mem::take(&mut self.reports.lock().unwrap())
    }
    fn report(&self, _: &str, _: u8, _: u8) -> Option<Vec<u8>> {
        None
    }
    fn output(&self, _: &str, _: bool, _: &[u8]) {}
    fn welcome(&self, address: &str) -> bool {
        self.unwelcome.lock().unwrap().as_deref() != Some(address)
    }
    fn keep(&self, address: &str) -> u8 {
        self.keep.lock().unwrap().iter().find(|k| k.0 == address).map_or(0, |k| k.1)
    }
    fn connected(&self, address: &str, connected: bool) {
        self.tell(format!("{address} connected {connected}"));
    }
    fn paired(&self, address: &str, name: &str, class: u32, key: LinkKey) -> bool {
        if !*self.pairs.lock().unwrap() {
            return false;
        }
        if self.slots.lock().unwrap().is_some() {
            if !self.slots(|s| s.paired(address, name, class, key)) {
                return false;
            }
        } else {
            self.want(|w| {
                w.keys.retain(|k| k.0 != address);
                w.keys.push((address.into(), key));
            });
        }
        self.tell(format!("{address} paired {name}{}", if class == 0 { String::new() } else { format!(" {class:x}") }).trim_end().into());
        true
    }
    fn named(&self, address: &str, name: &str) {
        self.tell(format!("{address} named {name}"));
    }
    fn unplugged(&self, address: &str) {
        self.tell(format!("{address} unplugged"));
    }
    fn refused(&self, address: &str, forgotten: bool) {
        self.tell(format!("{address} refused {forgotten}"));
    }
    fn failed(&self) {}
    fn label(&self, _: &str) -> String {
        "a device".into()
    }
}

/// The other ends of a session's sockets.
struct World {
    session: Session,
    firmware: &'static Fake,
    kernel: UnixDatagram,
    chip: UnixDatagram,
    search: Door,
    control: Door,
    interrupt: Door,
}

fn pair() -> (File, UnixDatagram) {
    let (ours, theirs) = UnixDatagram::pair().unwrap();
    ours.set_nonblocking(true).unwrap();
    theirs.set_nonblocking(true).unwrap();
    (File::from(OwnedFd::from(ours)), theirs)
}

/// Where devices connect. Their address is part of the name they bind to, at the place where
/// an L2CAP address has it.
struct Door(libc::sockaddr_un);

const SOCKADDR: libc::socklen_t = 2 + 24;

fn unix_socket(name: [u8; 24]) -> (File, libc::sockaddr_un) {
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC, 0) };
    let mut a: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    a.sun_family = libc::AF_UNIX as u16;
    a.sun_path[..24].iter_mut().zip(name).for_each(|(to, from)| *to = from as _);
    assert_eq!(unsafe { libc::bind(fd, (&raw const a).cast(), SOCKADDR) }, 0);
    (unsafe { File::from_raw_fd(fd) }, a)
}

/// An abstract name, which starts with a zero, for no other socket.
fn unique(address: [u8; 6]) -> [u8; 24] {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut name = [0; 24];
    name[2..8].copy_from_slice(&address);
    name[8..16].copy_from_slice(&NEXT.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    name[16..20].copy_from_slice(&std::process::id().to_le_bytes());
    name
}

impl Door {
    fn open() -> (Listener, Door) {
        let (socket, address) = unix_socket(unique([0; 6]));
        assert_eq!(unsafe { libc::listen(socket.as_raw_fd(), 5) }, 0);
        (bluez::tests::listener(socket), Door(address))
    }

    fn connect(&self, address: &str) -> File {
        let (socket, _) = unix_socket(unique(bluez::address_bytes(address)));
        assert_eq!(unsafe { libc::connect(socket.as_raw_fd(), (&raw const self.0).cast(), SOCKADDR) }, 0);
        socket
    }
}

const LAPTOP: [u8; 5] = [4, 0x0d, 0x0c, 0x41, 0x2e];

impl World {
    fn new(devices: &[&str]) -> World {
        PHONE.take();
        let keys: Vec<_> = devices.iter().map(|a| (a.to_string(), KEY)).collect();
        let wanted = Wanted { pairing: false, keys: keys.clone(), connect: None, presses: 0 };
        let firmware: &Fake = Box::leak(Box::new(Fake {
            wanted: Mutex::new(wanted),
            told: Mutex::default(),
            pairs: Mutex::new(true),
            slots: Mutex::default(),
            reports: Mutex::default(),
            unwelcome: Mutex::default(),
            keep: Mutex::default(),
        }));
        let ((mgmt, kernel), (links, chip)) = (pair(), pair());
        let ((sdp, search), (control, control_door), (interrupt, interrupt_door)) = (Door::open(), Door::open(), Door::open());
        let now = Instant::now();
        let session = Session {
            reader: firmware,
            mgmt: bluez::tests::mgmt(mgmt),
            services: Services::new("test", 40, false),
            sdp,
            control,
            interrupt,
            askers: Vec::new(),
            links: Some(linklog::tests::link_log(links)),
            tuning: None,
            tuned: Vec::new(),
            monitor: None,
            monitor_tried: true,
            diagnosis: Diagnosis::default(),
            shunned: Vec::new(),
            mgmt_errors: 0,
            clients: Vec::new(),
            told: Vec::new(),
            known_links: Vec::new(),
            accept_pause: now,
            keys,
            pairing: Some(false),
            target: None,
            calls: Vec::new(),
            presses: 0,
            last_call: None,
            refused_at: Vec::new(),
            nobody_since: None,
            unreachable: false,
            switch_again: now,
        };
        World { session, firmware, kernel, chip, search, control: control_door, interrupt: interrupt_door }
    }

    /// The kernel's answers to the next commands: which command, and its status.
    fn answers(&self, answers: &[(u16, u8)]) {
        for (opcode, status) in answers {
            let [low, high] = opcode.to_le_bytes();
            self.kernel.send(&[1, 0, 0, 0, 3, 0, low, high, *status]).unwrap();
        }
    }

    /// The commands the kernel got since the last look: which, and what comes with it.
    fn commands(&self) -> Vec<(u16, Vec<u8>)> {
        let mut p = [0; 512];
        std::iter::from_fn(|| self.kernel.recv(&mut p).ok().map(|n| (u16::from_le_bytes([p[0], p[1]]), p[6..n].to_vec()))).collect()
    }

    fn opcodes(&self) -> Vec<u16> {
        self.commands().iter().map(|c| c.0).collect()
    }

    /// An event of the chip, and what the session does with it.
    fn chip_says(&mut self, event: u8, data: &[u8]) {
        self.chip.send(&[&[4, event, data.len() as u8], data].concat()).unwrap();
        self.session.link_events();
    }

    fn link_made(&mut self, handle: u8, address: &str) {
        self.chip_says(0x03, &[&[0, handle, 0][..], &bluez::address_bytes(address), &[1, 0]].concat());
    }

    /// The device pairs: the kernel made a key that lasts.
    fn new_key(&mut self, address: &str, key: LinkKey) {
        self.made_key(address, key, 1);
    }

    fn made_key(&mut self, address: &str, key: LinkKey, lasts: u8) {
        self.session.event(ev::NEW_LINK_KEY, &[&[lasts], &peer(address)[..], &[key.kind], &key.value, &[0]].concat());
    }

    /// A link is made, and the device has told its name and class.
    fn has_name(&mut self, address: &str, name: &str) {
        self.tells(address, &[&[name.len() as u8 + 1, 9], name.as_bytes(), &LAPTOP].concat());
    }

    fn tells(&mut self, address: &str, what: &[u8]) {
        self.session.event(ev::CONNECTED, &[&peer(address)[..], &[0; 6], what].concat());
    }

    /// The device connects by itself: its two channels.
    fn connects(&mut self, address: &str) -> (File, File) {
        let channels = (self.control.connect(address), self.interrupt.connect(address));
        self.session.accept();
        channels
    }

    /// Serves each channel once, as the thread's loop does.
    fn serve(&mut self) {
        for i in (0..self.session.clients.len()).rev() {
            if !matches!(self.session.serve(i), Fate::Stays) {
                self.session.remove(i);
            }
        }
    }

    fn call_now(&mut self) {
        self.session.calls[0].next = Instant::now();
        self.session.follow();
    }

    fn called(&self) -> Vec<(String, u16)> {
        PHONE.with_borrow_mut(|phone| std::mem::take(&mut phone.called))
    }

    /// The device opens the channel that was ringing.
    fn pick_up(&self) {
        PHONE.with_borrow_mut(|phone| while matches!(phone.ends.last_mut().unwrap().read(&mut [0; 4096]), Ok(1..)) {});
    }

    /// Time for what was refused to be tried again.
    fn later(&mut self) {
        self.session.switch_again = Instant::now();
    }
}

const KEY_MISSING: u8 = 6;

#[test]
fn a_device_that_forgets_us_again_after_a_new_pairing_is_told_again() {
    let mut w = World::new(&[A]);
    w.link_made(1, A);
    w.chip_says(0x06, &[KEY_MISSING, 1, 0]);
    assert_eq!(w.firmware.told(), [format!("{A} refused true")]);
    w.chip_says(0x06, &[KEY_MISSING, 1, 0]);
    assert!(w.firmware.told().is_empty(), "told once a minute");
    w.session.pairing = Some(true);
    w.new_key(A, KEY);
    assert_eq!(w.firmware.told(), [format!("{A} paired")]);
    w.chip_says(0x06, &[KEY_MISSING, 1, 0]);
    assert_eq!(w.firmware.told(), [format!("{A} refused true")]);
}

#[test]
fn a_device_that_fails_the_key_check_is_not_called_again() {
    const KEY_FAILED: u8 = 5;
    const TIMEOUT: u8 = 8;
    for (status, goes_on) in [(KEY_FAILED, false), (KEY_MISSING, false), (TIMEOUT, true)] {
        let mut w = World::new(&[A]);
        PHONE.with_borrow_mut(|phone| phone.answers = Answers::Never);
        w.firmware.want(|f| f.connect = Some(A.into()));
        w.session.follow();
        w.link_made(1, A);
        w.chip_says(0x06, &[status, 1, 0]);
        assert_eq!(!w.session.calls.is_empty(), goes_on, "{status:02x}");
    }
}

#[test]
fn two_devices_that_connect_at_once_both_get_in() {
    let mut w = World::new(&[A, B]);
    let _channels = (w.control.connect(A), w.control.connect(B), w.interrupt.connect(B), w.interrupt.connect(A));
    w.session.accept();
    w.session.accept();
    let mut told = w.firmware.told();
    told.sort();
    assert_eq!(told, [format!("{A} connected true"), format!("{B} connected true")]);
}

#[test]
fn a_pairing_that_was_half_switched_on_is_switched_off() {
    const REFUSED: u8 = 3;
    for (bondable, visible) in [(0, REFUSED), (REFUSED, 0)] {
        let mut w = World::new(&[]);
        w.firmware.want(|f| f.pairing = true);
        w.answers(&[(op::SET_BONDABLE, bondable), (op::SET_DISCOVERABLE, visible), (op::SET_FAST_CONNECTABLE, 0)]);
        w.session.follow();
        assert_eq!(w.commands().len(), 3);
        w.firmware.want(|f| f.pairing = false);
        w.later();
        w.answers(&[(op::SET_BONDABLE, 0), (op::SET_DISCOVERABLE, 0), (op::SET_FAST_CONNECTABLE, 0)]);
        w.session.follow();
        assert_eq!(w.commands(), [(op::SET_BONDABLE, vec![0]), (op::SET_DISCOVERABLE, vec![0, 0, 0]), (op::SET_FAST_CONNECTABLE, vec![0])]);
        w.later();
        w.session.follow();
        assert!(w.commands().is_empty(), "once is enough");
    }
}

fn on(address: &str, psm: u16) -> (String, u16) {
    (address.into(), psm)
}

#[test]
fn a_device_we_call_gets_both_channels() {
    let mut w = World::new(&[A]);
    PHONE.with_borrow_mut(|phone| phone.answers = Answers::Later);
    w.firmware.want(|f| f.connect = Some(A.into()));
    w.session.follow();
    w.serve();
    assert_eq!(w.called(), [on(A, PSM_CONTROL)], "the second waits for the first");
    w.pick_up();
    w.serve();
    w.serve();
    assert_eq!((w.called(), w.firmware.told()), (vec![on(A, PSM_INTERRUPT)], vec![]));
    w.pick_up();
    w.serve();
    assert_eq!(w.firmware.told(), [format!("{A} connected true")]);
    w.firmware.want(|f| f.presses += 1);
    w.session.follow();
    assert!(w.called().is_empty() && w.session.calls.is_empty(), "it is there");
}

#[test]
fn a_device_that_is_away_is_called_six_times_until_a_key() {
    let mut w = World::new(&[A]);
    PHONE.with_borrow_mut(|phone| phone.answers = Answers::Never);
    w.firmware.want(|f| f.connect = Some(A.into()));
    w.session.follow();
    for made in 1..TRIES {
        let next = w.session.calls[0].next.saturating_duration_since(Instant::now());
        assert!(next <= TRY * made && next > TRY * (made - 1), "{next:?} after {made}");
        w.call_now();
    }
    w.session.follow();
    assert_eq!((w.called().len(), w.session.calls.len()), (6, 0));
    // A key calls again, but not right after the last call.
    w.firmware.want(|f| f.presses += 1);
    w.session.follow();
    assert!(w.called().is_empty());
    w.call_now();
    assert_eq!(w.called(), [on(A, PSM_CONTROL)]);
}

#[test]
fn a_call_ends_when_its_slot_is_left_or_it_takes_too_long() {
    let mut w = World::new(&[A, B]);
    PHONE.with_borrow_mut(|phone| phone.answers = Answers::Later);
    for (address, other) in [(A, B), (B, A)] {
        w.firmware.want(|f| f.connect = Some(address.into()));
        w.session.follow();
        assert_eq!(w.called(), [on(address, PSM_CONTROL)]);
        assert!(w.session.client(address).is_some() && w.session.client(other).is_none());
    }
    w.session.clients[0].since = Instant::now().checked_sub(SLOW * 2).unwrap();
    w.serve();
    assert!(w.session.clients.is_empty());
    // Left just as the second channel opened.
    w.call_now();
    w.pick_up();
    w.serve();
    w.session.calls.clear();
    w.pick_up();
    w.serve();
    assert!(w.session.clients.is_empty() && w.firmware.told().is_empty());
}

#[test]
fn only_a_link_that_timed_out_is_called_back() {
    const TIMEOUT: u8 = 0x08;
    const NO_ANSWER: u8 = 0x22;
    const HOST_ENDED_IT: u8 = 0x13;
    const WE_ENDED_IT: u8 = 0x16;
    for (reason, back) in [(TIMEOUT, true), (NO_ANSWER, true), (HOST_ENDED_IT, false), (WE_ENDED_IT, false)] {
        let mut w = World::new(&[A]);
        w.link_made(1, A);
        w.chip_says(0x05, &[0, 1, 0, reason]);
        w.session.follow(); // at once, though its slot isn't the active one
        assert_eq!((w.called().len(), w.session.calls.len()), (back as usize, back as usize), "{reason:02x}");
    }
}

#[test]
fn a_connected_device_that_times_out_is_called_back_once_its_channels_are_gone() {
    let mut w = World::new(&[A]);
    let _channels = w.connects(A);
    w.link_made(1, A);
    w.chip_says(0x05, &[0, 1, 0, 0x08]);
    w.session.follow();
    assert!(w.called().is_empty());
    w.session.remove(0);
    w.session.follow();
    assert_eq!(w.called(), [on(A, PSM_CONTROL)]);
}

#[test]
fn a_lost_device_gets_its_turn_while_the_slots_device_is_away() {
    let mut w = World::new(&[A, B]);
    PHONE.with_borrow_mut(|phone| phone.answers = Answers::Never);
    w.firmware.want(|f| f.connect = Some(B.into()));
    w.link_made(1, A);
    w.chip_says(0x05, &[0, 1, 0, 0x08]);
    w.session.follow();
    w.session.follow();
    assert_eq!(w.called(), [on(B, PSM_CONTROL), on(A, PSM_CONTROL)]);
}

#[test]
fn a_key_during_a_try_starts_the_series_again_after_it() {
    let mut w = World::new(&[A]);
    PHONE.with_borrow_mut(|phone| phone.answers = Answers::Later);
    w.firmware.want(|f| f.connect = Some(A.into()));
    w.session.follow();
    assert_eq!(w.called(), [on(A, PSM_CONTROL)]);
    w.firmware.want(|f| f.presses += 1);
    w.session.follow();
    let calls = &w.session.calls[0];
    assert!(w.session.clients.len() == 1 && calls.made == 0 && calls.next > Instant::now() + TRY / 2);
    assert!(w.called().is_empty());
}

fn ago(seconds: u64) -> Instant {
    Instant::now().checked_sub(Duration::from_secs(seconds)).unwrap()
}

#[test]
fn a_key_nobody_asked_for_is_refused_and_ours_go_back() {
    let debug = LinkKey { kind: DEBUG_KEY, ..KEY };
    let other = LinkKey { value: [0xcd; 16], ..KEY };
    for (pairing, key, lasts, wanted) in [(false, other, 1, true), (true, debug, 1, true), (true, other, 0, true), (true, other, 1, false)] {
        let mut w = World::new(&[A]);
        let _channels = w.connects(A);
        w.session.pairing = Some(pairing);
        *w.firmware.pairs.lock().unwrap() = wanted;
        w.answers(&[(op::LOAD_LINK_KEYS, 0)]);
        w.made_key(A, key, lasts);
        assert_eq!(w.commands(), [(op::DISCONNECT, peer(A)), (op::LOAD_LINK_KEYS, key_params(&[(A.into(), KEY)]))]);
        assert_eq!(w.firmware.told(), [format!("{A} connected true"), format!("{A} connected false")]);
        assert!(!w.session.admits(A));
    }
}

#[test]
fn a_name_counts_once_the_device_has_shown_its_key() {
    for (what, named) in [(&[&[3, 9, b'P', b'C'][..], &LAPTOP].concat()[..], true), (&LAPTOP, false), (&[], false)] {
        let mut w = World::new(&[A]);
        w.tells(A, what);
        assert!(w.firmware.told().is_empty());
        let _channels = w.connects(A);
        w.serve();
        let told = w.firmware.told();
        assert_eq!((told.contains(&format!("{A} named PC")), told.len()), (named, 1 + named as usize), "{told:?}");
    }
}

#[test]
fn a_device_pairs_with_its_own_name_or_none() {
    let mut w = World::new(&[]);
    w.session.pairing = Some(true);
    w.has_name(A, "PC");
    w.tells(B, &[]);
    w.new_key(B, KEY);
    assert_eq!(w.firmware.told(), [format!("{B} paired")]);
}

#[test]
fn a_device_that_pairs_is_called_a_little_later() {
    let mut w = World::new(&[]);
    w.session.pairing = Some(true);
    w.session.shun(B, SENT_AWAY);
    w.has_name(B, "Phone");
    w.new_key(B, KEY);
    assert_eq!(w.firmware.told(), [format!("{B} paired Phone 2e410c")]);
    assert!(w.commands().is_empty() && w.session.admits(B));
    assert_eq!(w.session.target.as_deref(), Some(B));
    // Not while it may still be looking at our services.
    assert!(w.session.calls[0].next > Instant::now() + AFTER_PAIRING / 2);
}

#[test]
fn only_while_pairing_a_device_is_confirmed_and_never_a_pin() {
    for (pairing, answer) in [(Some(true), op::CONFIRM), (Some(false), op::CONFIRM_REFUSE), (None, op::CONFIRM_REFUSE)] {
        let mut w = World::new(&[]);
        w.session.pairing = pairing;
        w.answers(&[(answer, 0), (op::PIN_REFUSE, 0)]);
        w.session.event(ev::CONFIRM_REQUEST, &peer(B));
        w.session.event(ev::PIN_REQUEST, &peer(B));
        assert_eq!(w.commands(), [(answer, peer(B)), (op::PIN_REFUSE, peer(B))]);
    }
}

/// With real slots.
#[test]
fn a_pairing_changes_only_its_own_slot() {
    let switched_off = [(op::SET_BONDABLE, 0), (op::SET_DISCOVERABLE, 0), (op::SET_FAST_CONNECTABLE, 0)];
    let paired_in_bt1 = |address| {
        let mut w = World::new(&[address]);
        w.firmware.slots(|s| {
            s.start_pairing(0, 0.0);
            s.paired(address, "", 0, KEY)
        });
        w.session.follow();
        w.called();
        w.session.clients.clear(); // our call: it calls us instead
        let channels = w.connects(address);
        w.firmware.told();
        w.session.pairing = Some(true);
        (w, channels)
    };
    // Two devices pair before the slots are looked at again: the first one has it.
    let (mut w, _channels) = paired_in_bt1(A);
    w.firmware.slots(|s| s.start_pairing(0, 0.0));
    w.answers(&[(op::LOAD_LINK_KEYS, 0)]);
    w.new_key(B, KEY);
    w.new_key(C, KEY);
    assert_eq!(w.commands(), [(op::DISCONNECT, peer(C)), (op::LOAD_LINK_KEYS, key_params(&[(B.into(), KEY)]))]);
    assert!(w.session.admits(B));
    w.answers(&switched_off);
    w.session.follow();
    assert_eq!(w.opcodes(), [op::UNPAIR, op::SET_BONDABLE, op::SET_DISCOVERABLE, op::SET_FAST_CONNECTABLE]);
    assert_eq!(w.firmware.told(), [format!("{B} paired"), format!("{A} connected false")]);
    assert!(w.called().is_empty(), "not yet");
    // To another slot, over the connection it has.
    let (mut w, _channels) = paired_in_bt1(A);
    w.firmware.slots(|s| s.start_pairing(2, 0.0));
    w.new_key(A, KEY);
    w.answers(&switched_off);
    w.session.follow();
    assert_eq!(w.opcodes(), [op::SET_BONDABLE, op::SET_DISCOVERABLE, op::SET_FAST_CONNECTABLE]);
    assert_eq!((w.firmware.told(), w.firmware.slots(|s| s.slot_of(A))), (vec![format!("{A} paired")], Some(Slot(2))));
}

#[test]
fn pairing_waits_for_the_chip_and_is_tried_again() {
    const FAILED: u8 = 3;
    let mut w = World::new(&[]);
    w.session.nobody_since = Some(ago(3));
    // Perhaps it did work, so it is switched on again later.
    w.answers(&[(op::SET_CONNECTABLE, FAILED)]);
    w.session.follow();
    assert_eq!(w.commands(), [(op::SET_CONNECTABLE, vec![0])]);
    w.firmware.want(|f| f.pairing = true);
    w.later();
    w.answers(&[(op::SET_CONNECTABLE, FAILED)]);
    w.session.follow();
    assert_eq!(w.commands(), [(op::SET_CONNECTABLE, vec![1])]);
    w.session.follow();
    assert!(w.commands().is_empty(), "not at once");
    let switches = [op::SET_CONNECTABLE, op::SET_BONDABLE, op::SET_DISCOVERABLE, op::SET_FAST_CONNECTABLE];
    w.later();
    w.answers(&switches.map(|opcode| (opcode, if opcode == op::SET_DISCOVERABLE { FAILED } else { 0 })));
    w.session.follow();
    assert_eq!((w.opcodes(), w.session.pairing), (switches.to_vec(), None));
    w.later();
    w.answers(&switches.map(|opcode| (opcode, 0))[1..]);
    w.session.follow();
    assert_eq!((w.opcodes(), w.session.pairing), (switches[1..].to_vec(), Some(true)));
}

#[test]
fn a_device_sent_away_comes_back_only_when_wanted() {
    let mut w = World::new(&[A]);
    assert!(w.session.admits(A) && !w.session.admits(B));
    *w.firmware.unwelcome.lock().unwrap() = Some(A.into());
    assert!(!w.session.admits(A));
    *w.firmware.unwelcome.lock().unwrap() = None;
    w.session.shun(A, SENT_AWAY);
    w.firmware.want(|f| f.connect = Some(A.into()));
    assert!(!w.session.admits(A), "it would come at once");
    w.session.shunned[0].1 = ago(2);
    assert!(w.session.admits(A));
    w.firmware.want(|f| f.connect = None);
    assert!(!w.session.admits(A));
    w.session.shunned[0].2 = ago(0);
    assert!(w.session.admits(A));
    // Each once, and the newest of them.
    for i in (0..=SHUNNED).chain([SHUNNED]) {
        w.session.shun(&i.to_string(), SENT_AWAY);
    }
    assert!(w.session.shunned.iter().map(|s| s.0.clone()).eq((1..=SHUNNED).map(|i| i.to_string())));
}

#[test]
fn one_too_many_sends_the_idle_one_away() {
    for (keep, goes) in [([2, 0, 1], Some(B)), ([2, 1, 1], Some(B)), ([0, 0, 2], Some(A)), ([2, 2, 2], None)] {
        let mut w = World::new(&[A, B, C, D]);
        *w.firmware.keep.lock().unwrap() = [A, B, C].map(String::from).into_iter().zip(keep).collect();
        let _channels = [A, B, C].map(|a| w.connects(a));
        w.firmware.told();
        let _newcomer = w.connects(D);
        let left = goes.map(|a| format!("{a} connected false"));
        assert_eq!(w.firmware.told(), Vec::from_iter([format!("{D} connected true")].into_iter().chain(left)), "{keep:?}");
        assert_eq!(w.commands(), Vec::from_iter(goes.map(|a| (op::DISCONNECT, peer(a)))));
        assert!(goes.is_none_or(|a| !w.session.admits(a)), "it would push the next one away");
    }
}

/// What a device gets on a channel: None when nothing is there, empty when it was closed.
fn got(mut channel: &File) -> Option<Vec<u8>> {
    let mut p = [0; 64];
    channel.read(&mut p).ok().map(|n| p[..n].to_vec())
}

#[test]
fn a_device_that_connects_again_is_not_told_and_gets_the_keys_of_meanwhile() {
    let mut w = World::new(&[A, B]);
    let (old_control, old_interrupt) = w.connects(A);
    assert_eq!(w.firmware.told(), [format!("{A} connected true")]);
    let _controls = (w.control.connect(A), w.control.connect(B));
    w.session.accept();
    assert_eq!((got(&old_control), got(&old_interrupt)), (Some(vec![]), Some(vec![])));
    // For B, never connected yet, the firmware starts afresh.
    *w.firmware.reports.lock().unwrap() = [(A, 1), (A, 2), (B, 3)].map(|(a, n)| (a.into(), vec![n])).into();
    w.session.send();
    w.session.flush();
    let channels = [A, B].map(|a| w.interrupt.connect(a));
    w.session.accept();
    w.session.accept();
    w.session.flush();
    assert_eq!([got(&channels[0]), got(&channels[0]), got(&channels[0])], [Some(vec![0xa1, 1]), Some(vec![0xa1, 2]), None]);
    assert_eq!(got(&channels[1]), None);
    assert_eq!(w.firmware.told(), [format!("{B} connected true")]);
    // A second channel by itself changes nothing.
    let stray = w.interrupt.connect(A);
    w.session.accept();
    assert_eq!((got(&stray), got(&channels[0])), (Some(vec![]), None));
    // It does go when the second channel doesn't come, or isn't welcome any more.
    for address in [A, B] {
        let _control = w.control.connect(address);
        w.session.accept();
        if address == A {
            let i = w.session.client(A).unwrap();
            w.session.clients[i].since = Instant::now().checked_sub(SLOW * 2).unwrap();
            w.serve();
        } else {
            *w.firmware.unwelcome.lock().unwrap() = Some(B.into());
            let _interrupt = w.interrupt.connect(B);
            w.session.accept();
        }
        assert_eq!(w.firmware.told(), [format!("{address} connected false")]);
    }
}

#[test]
fn keys_and_slots_decide_whom_we_call() {
    let mut w = World::new(&[A, B]);
    PHONE.with_borrow_mut(|phone| phone.answers = Answers::Never);
    w.firmware.want(|f| f.connect = Some(A.into()));
    w.session.follow();
    assert_eq!(w.called(), [on(A, PSM_CONTROL)]);
    // More keys don't put it off.
    let next = [(); 2].map(|_| {
        w.firmware.want(|f| f.presses += 1);
        w.session.follow();
        w.session.calls[0].next
    });
    assert!(next[0] == next[1] && next[0] > Instant::now() + TRY / 2);
    // Another slot: at once, and the first device no more.
    w.firmware.want(|f| f.connect = Some(B.into()));
    w.session.follow();
    assert!(w.called() == [on(B, PSM_CONTROL)] && w.session.calls.iter().all(|c| c.address == B));
    // Keys of before it left don't call it back; the next one does, at once.
    let _channels = w.connects(B);
    w.firmware.want(|f| f.presses += 1);
    w.session.remove(0);
    w.session.follow();
    assert!(w.called().is_empty());
    w.firmware.want(|f| f.presses += 1);
    w.session.follow();
    assert_eq!(w.called(), [on(B, PSM_CONTROL)]);
}

#[test]
fn no_call_for_a_device_that_is_not_welcome_or_not_ours_any_more() {
    // Its link timed out, but by now all places are taken.
    let mut w = World::new(&[A]);
    w.link_made(1, A);
    w.chip_says(0x05, &[0, 1, 0, 0x08]);
    *w.firmware.unwelcome.lock().unwrap() = Some(A.into());
    let made = w.session.calls[0].made;
    w.call_now();
    assert!(w.called().is_empty() && w.session.calls[0].made == made + 1 && w.session.last_call.is_none());
    // Its slot is emptied while we call.
    let mut w = World::new(&[A]);
    PHONE.with_borrow_mut(|phone| phone.answers = Answers::Later);
    w.firmware.want(|f| f.connect = Some(A.into()));
    w.session.follow();
    w.firmware.want(|f| (f.connect, f.keys) = (None, vec![]));
    w.session.follow();
    assert_eq!(w.opcodes(), [op::UNPAIR]);
    assert!(w.session.clients.is_empty() && w.session.calls.is_empty());
    assert!(w.firmware.told().is_empty());
    w.session.follow();
    assert!(w.commands().is_empty(), "unpaired once");
}

#[test]
fn one_search_per_device_and_only_a_quiet_one_makes_room() {
    let mut w = World::new(&[]);
    let mut asks = |address: &str, quiet: Option<usize>| {
        if let Some(i) = quiet {
            w.session.askers[i].last = ago(2);
        }
        let _channel = w.search.connect(address);
        w.session.accept();
        w.session.askers.iter().map(|a| a.address.clone()).collect::<Vec<_>>()
    };
    const E: &str = "00:00:5E:00:53:05";
    for address in [A, B, C, D] {
        asks(address, None);
    }
    assert_eq!(asks(E, None), [A, B, C, D]);
    assert_eq!(asks(A, None), [B, C, D, A]);
    assert_eq!(asks(E, Some(1)), [B, D, A, E]);
}

#[test]
fn a_search_is_answered_and_goes_when_idle_or_wrong() {
    const REQUEST: [u8; 13] = [0x02, 0, 1, 0, 8, 0x35, 3, 0x19, 1, 0, 0, 0x30, 0];
    let services = Services::new("test", 40, false);
    let asker = || {
        let (channel, device) = pair();
        (Asker { channel, address: A.into(), last: Instant::now(), out: Outbox::default() }, device)
    };
    let (mut a, device) = asker();
    a.last = ago(6);
    device.send(&REQUEST).unwrap();
    assert!(a.serve(&services) && a.serve(&services), "it asked just now");
    let mut answer = [0; 64];
    assert_eq!((device.recv(&mut answer).unwrap(), answer[0]), (14, 0x03));
    // An answer that has to wait keeps it.
    while bluez::try_send(&a.channel, &[0]).unwrap() {}
    device.send(&REQUEST).unwrap();
    assert!(a.serve(&services));
    a.last = ago(6);
    assert!(a.serve(&services));
    while device.recv(&mut answer).is_ok() {}
    assert!(!a.serve(&services));
    assert_eq!((device.recv(&mut answer).unwrap(), answer[0]), (14, 0x03));
    for wrong in [&[][..], &REQUEST[..4]] {
        let (mut a, device) = asker();
        device.send(wrong).unwrap();
        assert!(!a.serve(&services));
    }
}

#[test]
fn the_log_names_no_device() {
    const KNOWN: &str = "00:00:5E:00:53:E1";
    const STRANGER: &str = "00:00:5E:00:53:E2";
    let mut w = World::new(&[KNOWN]);
    for (handle, address) in [(1, KNOWN), (2, STRANGER)] {
        w.has_name(address, "Zebedee");
        w.link_made(handle, address);
        w.answers(&[(op::LOAD_LINK_KEYS, 0)]);
        w.new_key(address, KEY);
        w.session.event(ev::PAIRING_FAILED, &[&peer(address)[..], &[5]].concat());
        w.chip_says(0x06, &[KEY_MISSING, handle, 0]);
        w.chip_says(0x05, &[0, handle, 0, 0x08]);
        w.chip_says(0x03, &[&[4, 0, 0][..], &bluez::address_bytes(address), &[1, 0]].concat());
    }
    w.session.shunned.clear();
    for address in [KNOWN, STRANGER] {
        w.connects(address);
    }
    w.serve();
    w.has_name(KNOWN, "Zebedee");
    w.session.pairing = Some(true);
    w.new_key(KNOWN, KEY);
    assert!(w.firmware.told().contains(&format!("{KNOWN} paired Zebedee 2e410c")));
    let log = crate::log_text();
    assert!(log.contains("a device paired"));
    assert!(!log.contains("00:53:E") && !log.contains("Zebedee"));
}
