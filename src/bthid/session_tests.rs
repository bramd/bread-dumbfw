// SPDX-License-Identifier: MIT
//! `Session` without a chip: a test plays the kernel's management socket, the chip's link
//! events, the devices that connect or are called, and the firmware.

use super::*;
use std::cell::RefCell;
use std::io::{self, Read, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::net::{UnixDatagram, UnixStream};
use std::sync::Mutex;

const A: &str = "00:00:5E:00:53:01";
const B: &str = "00:00:5E:00:53:02";
const KEY: LinkKey = LinkKey { kind: 7, value: [0xab; 16], pin_len: 0 };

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
}

impl Reader for Fake {
    fn wanted(&self) -> Wanted {
        let w = self.wanted.lock().unwrap();
        Wanted { pairing: w.pairing, keys: w.keys.clone(), connect: w.connect.clone(), presses: w.presses }
    }
    fn reports(&self) -> Vec<(String, Vec<u8>)> {
        Vec::new()
    }
    fn report(&self, _: &str, _: u8, _: u8) -> Option<Vec<u8>> {
        None
    }
    fn output(&self, _: &str, _: bool, _: &[u8]) {}
    fn welcome(&self, _: &str) -> bool {
        true
    }
    fn keep(&self, _: &str) -> u8 {
        0
    }
    fn connected(&self, address: &str, connected: bool) {
        self.tell(format!("{address} connected {connected}"));
    }
    fn paired(&self, address: &str, _: &str, key: LinkKey) -> bool {
        self.want(|w| {
            w.keys.retain(|k| k.0 != address);
            w.keys.push((address.into(), key));
        });
        self.tell(format!("{address} paired"));
        true
    }
    fn named(&self, _: &str, _: &str) {}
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

impl World {
    /// With these devices in slots.
    fn new(devices: &[&str]) -> World {
        PHONE.take();
        let keys: Vec<_> = devices.iter().map(|a| (a.to_string(), KEY)).collect();
        let wanted = Wanted { pairing: false, keys: keys.clone(), connect: None, presses: 0 };
        let firmware: &Fake = Box::leak(Box::new(Fake { wanted: Mutex::new(wanted), told: Mutex::default() }));
        let ((mgmt, kernel), (links, chip)) = (pair(), pair());
        let ((sdp, _), (control, control_door), (interrupt, interrupt_door)) = (Door::open(), Door::open(), Door::open());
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
            names: Vec::new(),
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
        World { session, firmware, kernel, chip, control: control_door, interrupt: interrupt_door }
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
        self.session.event(ev::NEW_LINK_KEY, &[&[1], &peer(address)[..], &[key.kind], &key.value, &[key.pin_len]].concat());
    }

    /// Serves each channel once, as the thread's loop does.
    fn serve(&mut self) {
        for i in (0..self.session.clients.len()).rev() {
            if !matches!(self.session.serve(i), Fate::Stays) {
                self.session.remove(i);
            }
        }
    }

    /// The first call that waits is due.
    fn call_now(&mut self) {
        self.session.calls[0].next = Instant::now();
        self.session.follow();
    }

    /// Whom we called on which channel, since the last look.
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
fn a_device_that_is_away_is_called_five_times_until_a_key() {
    let mut w = World::new(&[A]);
    PHONE.with_borrow_mut(|phone| phone.answers = Answers::Never);
    w.firmware.want(|f| f.connect = Some(A.into()));
    w.session.follow();
    for wait in CALL_AFTER {
        let next = w.session.calls[0].next.saturating_duration_since(Instant::now());
        assert!(next <= wait && next + Duration::from_secs(5) > wait, "{next:?} of {wait:?}");
        w.call_now();
    }
    w.session.follow();
    assert_eq!((w.called().len(), w.session.calls.len()), (5, 0));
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
        w.session.follow();
        assert!(w.called().is_empty(), "not at once");
        assert_eq!(w.session.calls.len(), back as usize, "{reason:02x}");
        if back {
            w.call_now(); // though its slot isn't the active one
            assert_eq!(w.called(), [on(A, PSM_CONTROL)]);
        }
    }
}
