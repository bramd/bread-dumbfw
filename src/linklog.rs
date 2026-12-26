//! What the chip says about links, and what it knows of them when asked: for the log, and
//! for `bthid` to act on when a link comes up, fails or ends, or its key is refused.
//! Everything comes as text for the log; devices are known by their link's handle.

use crate::btsnoop;
use crate::bluez::{address_text, channels, half as h16, hci_command, hci_socket, hear_events, AFH_MAP, FLOW_SPEC, LINK_QUALITY, PACKET_TYPE, QOS_SETUP, READ_ADDRESS, RSSI};
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, RawFd};

pub enum Note {
    /// About one link; `now` when it is news, else part of a snapshot.
    Link { handle: u16, text: String, now: bool },
    /// About a device by address (a role change).
    Device { address: String, text: String },
    /// About the chip itself.
    Chip { text: String, now: bool },
    /// Packets the chip got sent, per link.
    Sent(Vec<(u16, u32)>),
    /// A link came up, to this device: what is said about the link can name it from here.
    Made { handle: u16, address: String, text: String },
    /// A link ended, with the chip's reason.
    Gone { handle: u16, reason: u8 },
    /// The key check on a link failed, with the chip's status.
    Refused { handle: u16, status: u8 },
    /// A link to this device didn't come, with the chip's status: when it called, nothing
    /// else says so.
    Failed { address: String, status: u8 },
}

/// HCI events, as the chip sends them, on a raw socket.
pub struct LinkLog {
    socket: File,
    /// The socket failed: no more polling it.
    dead: bool,
}

impl AsRawFd for LinkLog {
    fn as_raw_fd(&self) -> RawFd {
        self.socket.as_raw_fd()
    }
}

// Commands asked of every link, and of the chip.
const ROLE_DISCOVERY: u16 = 0x0809;
const LINK_POLICY: u16 = 0x080c;
const DEFAULT_LINK_POLICY: u16 = 0x080e;
const PAGE_TIMEOUT: u16 = 0x0c17;
const SCAN_ENABLE: u16 = 0x0c19;
const PAGE_SCAN_ACTIVITY: u16 = 0x0c1b;
const INQUIRY_SCAN_ACTIVITY: u16 = 0x0c1d;
const FLUSH_TIMEOUT: u16 = 0x0c27;
const TX_POWER: u16 = 0x0c2d;
const SUPERVISION_TIMEOUT: u16 = 0x0c36;
const INQUIRY_SCAN_TYPE: u16 = 0x0c42;
const PAGE_SCAN_TYPE: u16 = 0x0c46;
const AFH_ASSESSMENT: u16 = 0x0c48;
const FAILED_CONTACTS: u16 = 0x1401;
const KEY_SIZE: u16 = 0x1408;
const REMOTE_FEATURES: u16 = 0x041b;
const REMOTE_VERSION: u16 = 0x041d;
const LOCAL_FEATURES: u16 = 0x1003;
const BUFFER_SIZE: u16 = 0x1005;
const LE_HOST: u16 = 0x0c6c;
/// Sent by the kernel; its answer reaches our socket too.
const WRITE_PAGE_SCAN_ACTIVITY: u16 = 0x0c1c;

/// Asked with only the link's handle.
const LINK_QUESTIONS: [u16; 9] = [ROLE_DISCOVERY, LINK_POLICY, SUPERVISION_TIMEOUT, FLUSH_TIMEOUT, RSSI, LINK_QUALITY, FAILED_CONTACTS, AFH_MAP, KEY_SIZE];
const CHIP_QUESTIONS: [u16; 11] = [SCAN_ENABLE, PAGE_SCAN_ACTIVITY, PAGE_SCAN_TYPE, INQUIRY_SCAN_ACTIVITY, INQUIRY_SCAN_TYPE, DEFAULT_LINK_POLICY, PAGE_TIMEOUT, BUFFER_SIZE, AFH_ASSESSMENT, LOCAL_FEATURES, LE_HOST];

fn ms(slots: u16) -> String {
    format!("{} ms", slots as u32 * 5 / 8)
}

fn policy(p: u16) -> String {
    let names = [(1, "role switch"), (2, "hold"), (4, "sniff"), (8, "park")];
    let on: Vec<&str> = names.iter().filter(|n| p & n.0 != 0).map(|n| n.1).collect();
    if on.is_empty() { "nothing".into() } else { on.join("+") }
}

impl LinkLog {
    pub fn open(device: u16) -> io::Result<LinkLog> {
        let s = hci_socket(device, 0, libc::SOCK_NONBLOCK)?;
        let log = LinkLog { socket: s, dead: false };
        log.filter(false)?;
        Ok(log)
    }

    /// The events read. `sent`: also Number of Completed Packets, which comes for nearly every
    /// packet we send, so only with the trace.
    pub fn filter(&self, sent: bool) -> io::Result<()> {
        let mut events = if sent { 1u64 << 0x13 } else { 0 };
        for e in [0x03, 0x05, 0x06, 0x08, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f, 0x10, 0x12, 0x14, 0x1a, 0x1b, 0x1d, 0x21, 0x2e, 0x30, 0x38] {
            events |= 1 << e;
        }
        hear_events(&self.socket, events)
    }

    fn ask(&self, opcode: u16, params: &[u8]) {
        let _ = hci_command(&self.socket, opcode, params);
    }

    /// Asks what the chip knows of a link; the answers come as notes. `first`: also what
    /// the device can do, which doesn't change.
    pub fn ask_link(&self, handle: u16, first: bool) {
        let h = handle.to_le_bytes();
        for op in LINK_QUESTIONS {
            self.ask(op, &h);
        }
        self.ask(TX_POWER, &[h[0], h[1], 0]);
        if first {
            self.ask(REMOTE_FEATURES, &h);
            self.ask(REMOTE_VERSION, &h);
        }
    }

    /// Asks how the chip itself is set: scanning, paging, buffers.
    pub fn ask_chip(&self) {
        // Our address, so the trace can hide it.
        self.ask(READ_ADDRESS, &[]);
        for op in CHIP_QUESTIONS {
            self.ask(op, &[]);
        }
    }

    pub fn alive(&self) -> bool {
        !self.dead
    }

    /// The next note, if there is one now.
    pub fn next_note(&mut self) -> Option<Note> {
        while self.alive() {
            let mut buf = [0u8; 260];
            let n = match self.socket.read(&mut buf) {
                Ok(n) => n,
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => return None,
                Err(e) => {
                    crate::say!("bluetooth: link events failed: {e}");
                    self.dead = true;
                    return None;
                }
            };
            if n < 3 || buf[0] != 4 {
                continue;
            }
            if let Some(note) = event(buf[1], &buf[3..n]) {
                return Some(note);
            }
        }
        None
    }
}

/// An HCI reason or status, with a name for those that tell what happened to a link.
pub fn why(code: u8) -> String {
    let name = match code {
        0x04 => "not reached",
        0x05 => "key check failed",
        0x06 => "key missing",
        0x08 => "timeout",
        0x13 => "host ended it",
        0x14 => "host low on resources",
        0x15 => "host powered off",
        0x16 => "we ended it",
        0x22 => "no answer",
        _ => return format!("{code:02x}"),
    };
    format!("{code:02x} ({name})")
}

fn link(handle: u16, text: String) -> Option<Note> {
    Some(Note::Link { handle: handle & 0x0fff, text, now: true })
}

/// An event's parameters as a note, if it is one of interest.
fn event(code: u8, p: &[u8]) -> Option<Note> {
    let len = p.len();
    let word = |at: usize| u32::from_le_bytes(p[at..at + 4].try_into().unwrap());
    match code {
        0x03 if len >= 11 => {
            let address = address_text(&p[3..9]);
            Some(match p[0] {
                0 => Note::Made { handle: h16(p, 1) & 0x0fff, address, text: format!("link made, encrypted {}", p[10]) },
                status => Note::Failed { address, status },
            })
        }
        0x05 if len >= 4 && p[0] == 0 => Some(Note::Gone { handle: h16(p, 1) & 0x0fff, reason: p[3] }),
        0x06 if len >= 3 && p[0] != 0 => Some(Note::Refused { handle: h16(p, 1) & 0x0fff, status: p[0] }),
        0x08 if len >= 4 => link(h16(p, 1), format!("encryption {} (status {:02x})", p[3], p[0])),
        0x0b if len >= 11 => link(h16(p, 1), format!("can do {:02x?} (status {:02x})", &p[3..11], p[0])),
        0x0c if len >= 8 => link(h16(p, 1), format!("version {} by maker {} rev {} (status {:02x})", p[3], h16(p, 4), h16(p, 6), p[0])),
        0x0d if len >= 21 => link(
            h16(p, 1),
            format!("qos: service {}, rate {}, peak {}, latency {} us, variation {} us (status {:02x})", p[4], word(5), word(9), word(13), word(17), p[0]),
        ),
        0x0e if len >= 4 => complete(h16(p, 1), p[3], &p[4..]),
        0x0f if len >= 4 && p[0] != 0 => Some(Note::Chip { text: format!("command {:04x} refused, status {:02x}", h16(p, 2), p[0]), now: true }),
        0x10 if len >= 1 => Some(Note::Chip { text: format!("hardware error {:02x}", p[0]), now: true }),
        0x12 if len >= 8 => Some(Note::Device {
            address: address_text(&p[1..7]),
            text: if p[0] == 0 { (if p[7] == 0 { "we lead now" } else { "it leads now" }).into() } else { format!("didn't switch the lead, status {:02x}", p[0]) },
        }),
        // Handle and count per link, as the kernel reads them.
        0x13 if len >= 1 && p[0] != 0 && len > 4 * p[0] as usize => {
            let links = p[1..1 + 4 * p[0] as usize].chunks_exact(4);
            Some(Note::Sent(links.map(|l| (h16(l, 0) & 0x0fff, h16(l, 2) as u32)).collect()))
        }
        0x14 if len >= 6 => {
            let what = match p[3] {
                0 => "awake".into(),
                1 => format!("on hold {}", ms(h16(p, 4))),
                2 => format!("asleep, wakes every {}", ms(h16(p, 4))),
                m => format!("mode {m}"),
            };
            link(h16(p, 1), format!("{what} (status {:02x})", p[0]))
        }
        0x21 if len >= 22 => link(
            h16(p, 1),
            format!("flow {}: service {}, rate {}, bucket {}, peak {}, latency {} us (status {:02x})", if p[4] == 0 { "out" } else { "in" }, p[5], word(6), word(10), word(14), word(18), p[0]),
        ),
        0x1a if len >= 1 => Some(Note::Chip { text: format!("buffer overflow, link type {}", p[0]), now: true }),
        0x1b if len >= 3 => link(h16(p, 0), format!("packets up to {} slots", p[2])),
        0x1d if len >= 5 => link(h16(p, 1), format!("packet types {:04x} (status {:02x})", h16(p, 3), p[0])),
        0x2e if len >= 11 => link(h16(p, 1), format!("sniff subrating: send {}, receive {} (status {:02x})", ms(h16(p, 3)), ms(h16(p, 5)), p[0])),
        0x30 if len >= 3 => link(h16(p, 1), format!("key refreshed (status {:02x})", p[0])),
        0x38 if len >= 4 => link(h16(p, 0), format!("gives up after {} of silence", ms(h16(p, 2)))),
        _ => None,
    }
}

fn yes(on: bool) -> &'static str {
    if on { "yes" } else { "no" }
}

/// An answer to one of our questions.
fn complete(op: u16, status: u8, r: &[u8]) -> Option<Note> {
    if status != 0 {
        let ours = LINK_QUESTIONS.contains(&op)
            || CHIP_QUESTIONS.contains(&op)
            || matches!(op, TX_POWER | QOS_SETUP | FLOW_SPEC | PACKET_TYPE | WRITE_PAGE_SCAN_ACTIVITY);
        return ours.then(|| Note::Chip { text: format!("{op:04x} failed {status:02x}"), now: false });
    }
    let len = r.len();
    let of_link = |text: String| Some(Note::Link { handle: h16(r, 0) & 0x0fff, text, now: false });
    let of_chip = |text: String| Some(Note::Chip { text, now: false });
    match op {
        ROLE_DISCOVERY if len >= 3 => of_link((if r[2] == 0 { "we lead" } else { "it leads" }).into()),
        LINK_POLICY if len >= 4 => of_link(format!("allows {}", policy(h16(r, 2)))),
        SUPERVISION_TIMEOUT if len >= 4 => of_link(format!("gives up after {}", ms(h16(r, 2)))),
        FLUSH_TIMEOUT if len >= 4 => of_link(match h16(r, 2) { 0 => "never flushes".into(), t => format!("flushes after {}", ms(t)) }),
        TX_POWER if len >= 3 => of_link(format!("sends at {} dBm", r[2] as i8)),
        RSSI if len >= 3 => of_link(format!("rssi {}", r[2] as i8)),
        LINK_QUALITY if len >= 3 => of_link(format!("quality {}", r[2])),
        FAILED_CONTACTS if len >= 4 => of_link(format!("failed contacts {}", h16(r, 2))),
        AFH_MAP if len >= 13 => of_link(format!("hops on {} of 79 channels (afh {})", channels(&r[2..]), r[2])),
        KEY_SIZE if len >= 3 => of_link(format!("key {} bytes", r[2])),
        SCAN_ENABLE if len >= 1 => of_chip(format!("scans {}", ["nothing", "inquiry", "page", "inquiry+page"].get(r[0] as usize).unwrap_or(&"?"))),
        PAGE_SCAN_ACTIVITY if len >= 4 => of_chip(format!("page scan {} every {}", ms(h16(r, 2)), ms(h16(r, 0)))),
        INQUIRY_SCAN_ACTIVITY if len >= 4 => of_chip(format!("inquiry scan {} every {}", ms(h16(r, 2)), ms(h16(r, 0)))),
        PAGE_SCAN_TYPE if len >= 1 => of_chip(format!("page scan {}", if r[0] == 1 { "interlaced" } else { "standard" })),
        INQUIRY_SCAN_TYPE if len >= 1 => of_chip(format!("inquiry scan {}", if r[0] == 1 { "interlaced" } else { "standard" })),
        DEFAULT_LINK_POLICY if len >= 2 => of_chip(format!("links allow {}", policy(h16(r, 0)))),
        PAGE_TIMEOUT if len >= 2 => of_chip(format!("calls for {}", ms(h16(r, 0)))),
        LE_HOST if len >= 2 => of_chip(format!("ble host {}", if r[0] != 0 { "on" } else { "off" })),
        AFH_ASSESSMENT if len >= 1 => of_chip(format!("measures channels itself: {}", yes(r[0] == 1))),
        WRITE_PAGE_SCAN_ACTIVITY => of_chip("page scan set".into()),
        BUFFER_SIZE if len >= 7 => of_chip(format!("acl buffers {} of {} bytes", h16(r, 3), h16(r, 0))),
        // LMP feature bits 9, 18 and 58: whether the sending power is ever turned down.
        LOCAL_FEATURES if len >= 8 => of_chip(format!(
            "can do {:02x?}: power control requests {}, power control {}, enhanced power control {}",
            &r[..8], yes(r[1] & 0x02 != 0), yes(r[2] & 0x04 != 0), yes(r[7] & 0x04 != 0)
        )),
        _ => None,
    }
}

/// An L2CAP channel: its number on our side or on theirs, and the service it is for.
struct Channel {
    handle: u16,
    cid: u16,
    ours: bool,
    psm: u16,
}

/// Every packet between the kernel and the chip, as the kernel's monitor channel shows
/// them: data per link and channel counted, a link's channel requests and answers noted.
pub struct Monitor {
    socket: File,
    device: u16,
    channels: Vec<Channel>,
    /// Per link and service: packets and bytes received, and sent.
    counts: Vec<(u16, u16, [u32; 4])>,
    /// The socket failed: no more polling it.
    dead: bool,
}

impl AsRawFd for Monitor {
    fn as_raw_fd(&self) -> RawFd {
        self.socket.as_raw_fd()
    }
}

/// Most channels and counted services kept per link: anyone in range can ask for more.
const PER_LINK: usize = 32;
/// Where traffic of services past `PER_LINK` is counted.
const OTHER: u16 = 0xfffe;
/// Where fragments after the first are counted: they don't say their channel.
const CONTINUED: u16 = 0xffff;

fn service(psm: u16) -> String {
    match psm {
        OTHER => "other".into(),
        CONTINUED => "continued".into(),
        1 => "sdp".into(),
        3 => "rfcomm".into(),
        0x11 => "hid control".into(),
        0x13 => "hid interrupt".into(),
        0x17 => "avctp".into(),
        0x19 => "avdtp".into(),
        0x1f => "att".into(),
        0xfff1 => "signalling".into(),
        0xfff2 => "connectionless".into(),
        p if p >= 0xf000 => format!("channel {}", p - 0xf000),
        p => format!("psm {p:#x}"),
    }
}

impl Monitor {
    pub fn open(device: u16) -> io::Result<Monitor> {
        let socket = hci_socket(0xffff, 2, libc::SOCK_NONBLOCK)?;
        let on: libc::c_int = 1;
        let _ = unsafe { libc::setsockopt(socket.as_raw_fd(), libc::SOL_SOCKET, libc::SO_TIMESTAMP, (&raw const on).cast(), 4) };
        Ok(Monitor { socket, device, channels: Vec::new(), counts: Vec::new(), dead: false })
    }

    pub fn alive(&self) -> bool {
        !self.dead
    }

    /// What happened since the last time: notes about channels, per link.
    pub fn read(&mut self) -> Vec<(u16, String)> {
        let mut notes = Vec::new();
        while !self.dead {
            let mut buf = [0u8; 2048];
            let (n, at) = match receive(&self.socket, &mut buf) {
                Ok(Some(got)) => got,
                Ok(None) => return notes,
                Err(e) => {
                    crate::say!("bluetooth: monitor failed: {e}");
                    self.dead = true;
                    return notes;
                }
            };
            // hci_mon_hdr: opcode, index, length; then the packet.
            if n < 6 || h16(&buf, 2) != self.device {
                continue;
            }
            let p = &buf[6..n];
            let opcode = h16(&buf, 0);
            btsnoop::record(opcode, self.device, p, at);
            self.packet(opcode, p, &mut notes);
        }
        notes
    }

    fn packet(&mut self, opcode: u16, p: &[u8], notes: &mut Vec<(u16, String)>) {
        match opcode {
            // Disconnection Complete: a new link may get this handle.
            3 if p.len() >= 5 && p[0] == 0x05 && p[2] == 0 => {
                let handle = h16(p, 3) & 0x0fff;
                self.channels.retain(|c| c.handle != handle);
                self.counts.retain(|c| c.0 != handle);
            }
            4 | 5 if p.len() >= 4 => self.acl(opcode == 5, p, notes),
            _ => {}
        }
    }

    fn channel(&mut self, handle: u16, cid: u16, ours: bool) -> Option<&mut Channel> {
        self.channels.iter_mut().find(|c| c.handle == handle && c.cid == cid && c.ours == ours)
    }

    /// Notes a channel, once, and only while the link has fewer than `PER_LINK`.
    fn add_channel(&mut self, handle: u16, cid: u16, ours: bool, psm: u16) {
        if let Some(c) = self.channel(handle, cid, ours) {
            c.psm = psm;
        } else if self.channels.iter().filter(|c| c.handle == handle).count() < PER_LINK {
            self.channels.push(Channel { handle, cid, ours, psm });
        }
    }

    fn service_of(&mut self, handle: u16, cid: u16, ours: bool) -> u16 {
        match cid {
            1 | 2 => 0xfff0 + cid,
            _ => self.channel(handle, cid, ours).map_or(0xf000 + cid.min(0xeff), |c| c.psm),
        }
    }

    fn acl(&mut self, received: bool, p: &[u8], notes: &mut Vec<(u16, String)>) {
        let handle = h16(p, 0) & 0x0fff;
        let start = (h16(p, 0) >> 12) & 3 != 1;
        let len = h16(p, 2) as usize;
        let data = &p[4..p.len().min(4 + len)];
        let svc = if start && data.len() >= 4 {
            let cid = h16(data, 2);
            if cid == 1 {
                self.signal(handle, received, &data[4..], notes);
            }
            // We receive on our channel, and send to theirs.
            self.service_of(handle, cid, received)
        } else {
            CONTINUED
        };
        // A link with many services gets the rest under one.
        let full = self.counts.iter().filter(|c| c.0 == handle).count() >= PER_LINK - 1;
        let svc = if full && !self.counts.iter().any(|c| c.0 == handle && c.1 == svc) { OTHER } else { svc };
        let i = match self.counts.iter().position(|c| c.0 == handle && c.1 == svc) {
            Some(i) => i,
            None => {
                self.counts.push((handle, svc, [0; 4]));
                self.counts.len() - 1
            }
        };
        let at = if received { 0 } else { 2 };
        self.counts[i].2[at] += 1;
        self.counts[i].2[at + 1] += len as u32;
    }

    /// L2CAP signalling: what is asked and answered about channels.
    fn signal(&mut self, handle: u16, received: bool, mut d: &[u8], notes: &mut Vec<(u16, String)>) {
        let (from, to) = if received { ("it", "us") } else { ("we", "it") };
        while d.len() >= 4 {
            let (code, len) = (d[0], h16(d, 2) as usize);
            let c = &d[4..d.len().min(4 + len)];
            let text = match code {
                0x01 if c.len() >= 2 => Some(format!("{from} rejected a signal, reason {}", h16(c, 0))),
                0x02 if c.len() >= 4 => {
                    let (psm, cid) = (h16(c, 0), h16(c, 2));
                    // The asker's own channel.
                    self.add_channel(handle, cid, !received, psm);
                    Some(format!("{from} asked for {} (channel {cid})", service(psm)))
                }
                0x03 if c.len() >= 8 => {
                    let (dcid, scid, result) = (h16(c, 0), h16(c, 2), h16(c, 4));
                    // dcid is the answerer's channel; scid that of the asker, whom this answer goes to.
                    let psm = self.channel(handle, scid, received).map(|c| c.psm);
                    if let (Some(psm), 0) = (psm, result) {
                        self.add_channel(handle, dcid, !received, psm);
                    }
                    let what = psm.map_or(format!("channel {scid}"), service);
                    let result = match result { 0 => "yes".into(), 1 => "pending".into(), 2 => "no: unknown service".into(), 3 => "no: security".into(), 4 => "no: resources".into(), r => format!("no ({r})") };
                    Some(format!("{from} answered {to} on {what}: {result}"))
                }
                0x05 if c.len() >= 6 && h16(c, 4) != 0 => Some(format!("{from} refused a configuration: {}", h16(c, 4))),
                0x06 if c.len() >= 4 => {
                    // dcid is the receiver's channel, scid the sender's.
                    let (ours, theirs) = if received { (h16(c, 0), h16(c, 2)) } else { (h16(c, 2), h16(c, 0)) };
                    let text = format!("{from} closed {}", service(self.service_of(handle, ours, true)));
                    self.channels.retain(|x| !(x.handle == handle && x.cid == if x.ours { ours } else { theirs }));
                    Some(text)
                }
                0x08 => Some(format!("{from} echo")),
                0x0a if c.len() >= 2 => Some(format!("{from} asks info {}", h16(c, 0))),
                _ => None,
            };
            if let Some(text) = text {
                notes.push((handle, text));
            }
            d = &d[(4 + len).min(d.len())..];
        }
    }

    /// Received and sent on a link since the last time, per service.
    pub fn counts(&mut self, handle: u16) -> String {
        let mut parts = Vec::new();
        for (_, svc, c) in self.counts.iter().filter(|c| c.0 == handle) {
            parts.push(format!("{} in {}/{} B out {}/{} B", service(*svc), c[0], c[1], c[2], c[3]));
        }
        self.counts.retain(|c| c.0 != handle);
        if parts.is_empty() { "no data".into() } else { parts.join("; ") }
    }
}

/// One packet and when the kernel saw it, in µs on the log's clock;
/// None when there is none now.
fn receive(socket: &File, buf: &mut [u8]) -> io::Result<Option<(usize, u64)>> {
    let mut iov = libc::iovec { iov_base: buf.as_mut_ptr().cast(), iov_len: buf.len() };
    let mut control = [0u64; 8];
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = size_of_val(&control) as _;
    let n = unsafe { libc::recvmsg(socket.as_raw_fd(), &mut msg, 0) };
    if n < 0 {
        let e = io::Error::last_os_error();
        return if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) { Ok(None) } else { Err(e) };
    }
    let now = |clock| {
        let mut t: libc::timespec = unsafe { std::mem::zeroed() };
        unsafe { libc::clock_gettime(clock, &mut t) };
        t.tv_sec as i64 * 1_000_000 + t.tv_nsec as i64 / 1000
    };
    let (real, boot) = (now(libc::CLOCK_REALTIME), now(libc::CLOCK_BOOTTIME));
    let mut at = boot;
    let mut c = unsafe { libc::CMSG_FIRSTHDR(&msg) };
    while !c.is_null() {
        let h = unsafe { &*c };
        // SO_TIMESTAMP_OLD (29) has a timeval of the kernel's word size, _NEW (63) of 64 bits.
        let size = h.cmsg_len as usize - unsafe { libc::CMSG_LEN(0) } as usize;
        if h.cmsg_level == libc::SOL_SOCKET && matches!(h.cmsg_type, 29 | 63) {
            let d = unsafe { std::slice::from_raw_parts(libc::CMSG_DATA(c), size.min(16)) };
            let stamp = match size {
                16 => Some((i64::from_ne_bytes(d[..8].try_into().unwrap()), i64::from_ne_bytes(d[8..16].try_into().unwrap()))),
                8 => Some((i32::from_ne_bytes(d[..4].try_into().unwrap()) as i64, i32::from_ne_bytes(d[4..8].try_into().unwrap()) as i64)),
                _ => None,
            };
            if let Some((s, us)) = stamp {
                at = boot - (real - (s * 1_000_000 + us));
            }
        }
        c = unsafe { libc::CMSG_NXTHDR(&msg, c) };
    }
    Ok(Some((n as usize, at.max(0) as u64)))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// On a test's own socket.
    pub fn link_log(socket: File) -> LinkLog {
        LinkLog { socket, dead: false }
    }

    fn text(note: Option<Note>) -> String {
        match note {
            Some(Note::Link { text, .. } | Note::Chip { text, .. } | Note::Device { text, .. } | Note::Made { text, .. }) => text,
            Some(Note::Sent(links)) => format!("{links:?}"),
            Some(Note::Gone { handle, reason }) => format!("gone {handle}, {}", why(reason)),
            Some(Note::Refused { handle, status }) => format!("refused {handle}, {}", why(status)),
            Some(Note::Failed { status, .. }) => format!("failed {status:02x}"),
            None => "none".into(),
        }
    }

    #[test]
    fn a_link_made_names_its_device_and_its_end_is_seen() {
        let made = [0x00, 0x0c, 0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x01, 0x00];
        match event(0x03, &made) {
            Some(Note::Made { handle, address, text }) => {
                assert_eq!((handle, text.as_str()), (12, "link made, encrypted 0"));
                assert_eq!(address, address_text(&made[3..9]));
            }
            _ => panic!("no link made"),
        }
        assert_eq!(text(event(0x05, &[0x00, 0x0c, 0x00, 0x13])), "gone 12, 13 (host ended it)");
        assert_eq!(text(event(0x05, &[0x00, 0x0c, 0x00, 0x08])), "gone 12, 08 (timeout)");
        assert_eq!(text(event(0x05, &[0x00, 0x0c, 0x00, 0x3e])), "gone 12, 3e");
        assert_eq!(text(event(0x06, &[0x06, 0x0c, 0x00])), "refused 12, 06 (key missing)");
        assert_eq!(text(event(0x06, &[0x00, 0x0c, 0x00])), "none", "a key check that worked");
        assert_eq!(text(event(0x05, &[0x0c, 0x0c, 0x00, 0x13])), "none", "a failed disconnect");
        // Role Switch Failed: who it was, to tell a device in a slot from others.
        let failed = [0x35, 0x00, 0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x01, 0x00];
        match event(0x03, &failed) {
            Some(Note::Failed { address, status }) => assert_eq!((address, status), (address_text(&failed[3..9]), 0x35)),
            _ => panic!("no failed link"),
        }
    }

    #[test]
    fn completed_packets_count_every_link() {
        // Two links: handle 1 sent 3, handle 2 sent 5 (handle and count per link).
        let p = [2, 1, 0x20, 3, 0, 2, 0x20, 5, 0];
        assert_eq!(text(event(0x13, &p)), "[(1, 3), (2, 5)]");
        assert_eq!(text(event(0x13, &p[..5])), "none");
    }

    #[test]
    fn events_read_the_spec_layouts() {
        // Mode Change: status, handle, mode 2 (sniff), interval 160 slots.
        assert_eq!(text(event(0x14, &[0, 1, 0, 2, 160, 0])), "asleep, wakes every 100 ms (status 00)");
        // Flow Specification Complete: 22 bytes, latency at the end.
        let mut flow = vec![0, 2, 0, 0, 1, 1];
        flow.extend(8000u32.to_le_bytes());
        flow.extend(0u32.to_le_bytes());
        flow.extend(0u32.to_le_bytes());
        flow.extend(10_000u32.to_le_bytes());
        assert_eq!(text(event(0x21, &flow)), "flow in: service 1, rate 8000, bucket 0, peak 0, latency 10000 us (status 00)");
        assert_eq!(text(event(0x21, &flow[..21])), "none");
        // Role Change: we lead.
        assert_eq!(text(event(0x12, &[0, 1, 2, 3, 4, 5, 6, 0])), "we lead now");
        assert_eq!(text(event(0x12, &[0, 1, 2, 3, 4, 5, 6, 1])), "it leads now");
        assert_eq!(text(event(0x12, &[0x0c, 1, 2, 3, 4, 5, 6, 1])), "didn't switch the lead, status 0c");
        // Supervision timeout changed: 3200 slots.
        assert_eq!(text(event(0x38, &[1, 0, 0x80, 0x0c])), "gives up after 2000 ms of silence");
    }

    #[test]
    fn no_length_panics() {
        for (fill, len) in [0, 1].into_iter().flat_map(|fill| (0..=32).map(move |len| (fill, len))) {
            let p = vec![fill; len];
            for code in 0..=0xff {
                let _ = event(code, &p);
            }
            for op in LINK_QUESTIONS.into_iter().chain(CHIP_QUESTIONS).chain([TX_POWER, WRITE_PAGE_SCAN_ACTIVITY]) {
                let _ = complete(op, 0, &p);
            }
        }
    }

    #[test]
    fn events_name_their_link() {
        let qos = [&[0, 0x0c, 0x20, 0, 1][..], &8000u32.to_le_bytes(), &0u32.to_le_bytes(), &10_000u32.to_le_bytes(), &20_000u32.to_le_bytes()].concat();
        for (code, p, says) in [
            (0x1b, &[0x0c, 0x20, 5][..], "packets up to 5 slots"),
            (0x38, &[0x0c, 0x20, 0x80, 0x0c], "gives up after 2000 ms of silence"),
            (0x08, &[0, 0x0c, 0x20, 1], "encryption 1 (status 00)"),
            (0x1d, &[0, 0x0c, 0x20, 0x18, 0x33], "packet types 3318 (status 00)"),
            (0x2e, &[0, 0x0c, 0x20, 160, 0, 0x40, 1, 0, 0, 0, 0], "sniff subrating: send 100 ms, receive 200 ms (status 00)"),
            (0x0d, &qos, "qos: service 1, rate 8000, peak 0, latency 10000 us, variation 20000 us (status 00)"),
        ] {
            match event(code, p) {
                Some(Note::Link { handle, text, now: true }) => assert_eq!((handle, text.as_str()), (12, says)),
                _ => panic!("{code:02x}: no link"),
            }
        }
    }

    #[test]
    fn answers_read_the_spec_layouts() {
        // Command Complete: ncmd, opcode, status, return parameters.
        let rssi = [1, 0x05, 0x14, 0, 1, 0, 0xf6];
        assert_eq!(text(event(0x0e, &rssi)), "rssi -10");
        let mut afh = vec![1, 0x06, 0x14, 0, 1, 0, 1];
        afh.extend([0xff; 9]);
        afh.push(0x7f);
        assert_eq!(text(event(0x0e, &afh)), "hops on 79 of 79 channels (afh 1)");
        assert_eq!(text(event(0x0e, &[1, 0x1c, 0x0c, 0])), "page scan set");
        assert_eq!(text(event(0x0e, &[1, 0x6c, 0x0c, 0, 0, 0])), "ble host off");
        assert_eq!(text(event(0x0e, &[1, 0x07, 0x08, 0x2d])), "0807 failed 2d");
        assert_eq!(text(event(0x0e, &[1, 0x13, 0x0c, 0x01])), "none", "not our command");
        assert_eq!(text(event(0x0e, &[1, 0x0c, 0x08, 0, 1, 0, 0x05, 0])), "allows role switch+sniff");
    }

    #[test]
    fn no_policy_is_nothing() {
        assert_eq!(policy(0), "nothing");
    }

    fn monitor() -> Monitor {
        Monitor { socket: File::open("/dev/null").unwrap(), device: 0, channels: Vec::new(), counts: Vec::new(), dead: false }
    }

    /// An ACL packet on handle 1 with an L2CAP frame for `cid`.
    pub(crate) fn acl(cid: u16, payload: &[u8]) -> Vec<u8> {
        let mut p = vec![1, 0x20];
        p.extend(((payload.len() + 4) as u16).to_le_bytes());
        p.extend((payload.len() as u16).to_le_bytes());
        p.extend(cid.to_le_bytes());
        p.extend(payload);
        p
    }

    #[test]
    fn channels_map_to_services_both_ways() {
        let mut m = monitor();
        let mut notes = Vec::new();
        // It asks for hid interrupt (0x13) from its channel 0x41; we answer with ours, 0x40.
        m.acl(true, &acl(1, &[0x02, 1, 4, 0, 0x13, 0, 0x41, 0]), &mut notes);
        m.acl(false, &acl(1, &[0x03, 1, 8, 0, 0x40, 0, 0x41, 0, 0, 0, 0, 0]), &mut notes);
        // We ask for hid control (0x11) from our 0x50; it answers with its 0x60.
        m.acl(false, &acl(1, &[0x02, 2, 4, 0, 0x11, 0, 0x50, 0]), &mut notes);
        m.acl(true, &acl(1, &[0x03, 2, 8, 0, 0x60, 0, 0x50, 0, 0, 0, 0, 0]), &mut notes);
        let said: Vec<&str> = notes.iter().map(|n| n.1.as_str()).collect();
        assert_eq!(said, ["it asked for hid interrupt (channel 65)", "we answered it on hid interrupt: yes", "we asked for hid control (channel 80)", "it answered us on hid control: yes"]);
        // Data in on our channels and out to theirs.
        m.acl(true, &acl(0x40, &[0xa2, 1]), &mut Vec::new());
        m.acl(false, &acl(0x41, &[0xa1, 1, 2]), &mut Vec::new());
        m.acl(true, &acl(0x50, &[0x52]), &mut Vec::new());
        m.acl(false, &acl(0x60, &[0x00]), &mut Vec::new());
        let counts = m.counts(1);
        assert!(counts.contains("hid interrupt in 1/6 B out 1/7 B"), "{counts}");
        assert!(counts.contains("hid control in 1/5 B out 1/5 B"), "{counts}");
        assert_eq!(m.counts(1), "no data");
    }

    #[test]
    fn a_device_asking_for_channels_without_end_is_capped() {
        let mut m = monitor();
        let mut notes = Vec::new();
        for i in 0..1000u16 {
            let cid = (0x40 + i % 300).to_le_bytes();
            m.acl(true, &acl(1, &[0x02, 1, 4, 0, 0x01, 0, cid[0], cid[1]]), &mut notes);
            m.acl(true, &acl(0x40 + i, &[0]), &mut Vec::new());
        }
        assert_eq!(m.channels.len(), PER_LINK, "at most {PER_LINK}");
        assert!(m.counts.len() <= PER_LINK, "{}", m.counts.len());
        assert!(m.counts(1).contains("other in "));
    }

    #[test]
    fn a_closed_channel_is_forgotten() {
        let mut m = monitor();
        let mut notes = Vec::new();
        m.acl(true, &acl(1, &[0x02, 1, 4, 0, 0x13, 0, 0x41, 0]), &mut notes);
        m.acl(false, &acl(1, &[0x03, 1, 8, 0, 0x40, 0, 0x41, 0, 0, 0, 0, 0]), &mut notes);
        assert_eq!(m.channels.len(), 2);
        // It closes: dcid is ours (0x40), scid its own (0x41).
        m.acl(true, &acl(1, &[0x06, 3, 4, 0, 0x40, 0, 0x41, 0]), &mut notes);
        assert_eq!(notes.last().unwrap().1, "it closed hid interrupt");
        assert!(m.channels.is_empty());
        // The same from our side.
        m.acl(true, &acl(1, &[0x02, 1, 4, 0, 0x13, 0, 0x41, 0]), &mut notes);
        m.acl(false, &acl(1, &[0x03, 1, 8, 0, 0x40, 0, 0x41, 0, 0, 0, 0, 0]), &mut notes);
        m.acl(false, &acl(1, &[0x06, 4, 4, 0, 0x41, 0, 0x40, 0]), &mut notes);
        assert_eq!(notes.last().unwrap().1, "we closed hid interrupt");
        assert!(m.channels.is_empty());
    }

    #[test]
    fn a_channel_asked_for_again_is_the_same_one() {
        let mut m = monitor();
        m.add_channel(1, 0x41, false, 0x11);
        m.add_channel(1, 0x41, false, 0x13);
        assert_eq!(m.channels.len(), 1);
        assert_eq!(m.service_of(1, 0x41, false), 0x13);
    }

    #[test]
    fn a_new_link_inherits_nothing() {
        let (mut m, mut notes) = (monitor(), Vec::new());
        m.packet(5, &acl(1, &[0x02, 1, 4, 0, 0x13, 0, 0x41, 0]), &mut notes);
        m.packet(3, &[0x05, 4, 0x0c, 1, 0, 0x13], &mut notes);
        assert_eq!(m.channels.len(), 1, "a failed disconnect");
        m.packet(3, &[0x05, 4, 0, 1, 0, 0x13], &mut notes);
        assert_eq!((m.channels.len(), m.counts(1)), (0, "no data".into()));
    }

    #[test]
    fn cut_signals_dont_panic() {
        let mut m = monitor();
        for code in 0..=0xff {
            let whole = acl(1, &[code, 1, 8, 0, 0x40, 0, 0x41, 0, 0, 0, 0, 0]);
            for end in 4..=whole.len() {
                m.acl(true, &whole[..end], &mut Vec::new());
            }
        }
    }
}
