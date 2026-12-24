//! For finding out why keys and braille of one device get slow when a second device is
//! connected: what the chip says about links, and what it knows of them when asked.
//! Everything comes as text for the log; devices are known by their link's handle.

use crate::btsnoop;
use crate::hci::op::{READ_ADDRESS, READ_BUFFERS as BUFFER_SIZE, READ_FEATURES as LOCAL_FEATURES, READ_LE_HOST as LE_HOST};
use crate::bluez::{address_text, channels, half as h16, hci_command, hci_socket, hear_events, AFH_MAP, FLOW_SPEC, LINK_QUALITY, PACKET_TYPE, QOS_SETUP, RSSI, WRITE_PAGE_SCAN_ACTIVITY};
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
    dead: std::cell::Cell<bool>,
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
        let log = LinkLog { socket: s, dead: false.into() };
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

    fn command(&self, opcode: u16, params: &[u8]) -> io::Result<()> {
        hci_command(&self.socket, opcode, params)
    }

    /// Asks what the chip knows of a link; the answers come as notes. `first`: also what
    /// the device can do, which doesn't change.
    pub fn ask_link(&self, handle: u16, first: bool) {
        let h = handle.to_le_bytes();
        for op in [ROLE_DISCOVERY, LINK_POLICY, SUPERVISION_TIMEOUT, FLUSH_TIMEOUT, RSSI, LINK_QUALITY, FAILED_CONTACTS, AFH_MAP, KEY_SIZE] {
            let _ = self.command(op, &h);
        }
        let _ = self.command(TX_POWER, &[h[0], h[1], 0]);
        if first {
            let _ = self.command(REMOTE_FEATURES, &h);
            let _ = self.command(REMOTE_VERSION, &h);
        }
    }

    /// Asks how the chip itself is set: scanning, paging, buffers.
    pub fn ask_chip(&self) {
        // Our address, so the trace can hide it.
        let _ = self.command(READ_ADDRESS, &[]);
        for op in [SCAN_ENABLE, PAGE_SCAN_ACTIVITY, PAGE_SCAN_TYPE, INQUIRY_SCAN_ACTIVITY, INQUIRY_SCAN_TYPE, DEFAULT_LINK_POLICY, PAGE_TIMEOUT, BUFFER_SIZE, AFH_ASSESSMENT, LOCAL_FEATURES, LE_HOST] {
            let _ = self.command(op, &[]);
        }
    }

    pub fn alive(&self) -> bool {
        !self.dead.get()
    }

    /// The next note, if there is one now.
    pub fn next(&self) -> Option<Note> {
        while self.alive() {
            let mut buf = [0u8; 260];
            let n = match (&self.socket).read(&mut buf) {
                Ok(n) => n,
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => return None,
                Err(e) => {
                    crate::say!("bluetooth: link events failed: {e}");
                    self.dead.set(true);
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
            format!("qos: service {}, rate {}, peak {}, latency {} us, variation {} us (status {:02x})", p[4], u32::from_le_bytes(p[5..9].try_into().unwrap()), u32::from_le_bytes(p[9..13].try_into().unwrap()), u32::from_le_bytes(p[13..17].try_into().unwrap()), u32::from_le_bytes(p[17..21].try_into().unwrap()), p[0]),
        ),
        0x0e if len >= 4 => complete(h16(p, 1), p[3], &p[4..]),
        0x0f if len >= 4 && p[0] != 0 => Some(Note::Chip { text: format!("command {:04x} refused, status {:02x}", h16(p, 2), p[0]), now: true }),
        0x10 if len >= 1 => Some(Note::Chip { text: format!("hardware error {:02x}", p[0]), now: true }),
        0x12 if len >= 8 => Some(Note::Device {
            address: address_text(&p[1..7]),
            text: if p[0] == 0 { (if p[7] == 0 { "we lead now" } else { "it leads now" }).into() } else { format!("didn't switch the lead, status {:02x}", p[0]) },
        }),
        0x13 if len >= 1 => {
            // Handle and count per link, as the kernel reads them (hci_comp_pkts_info).
            let n = p[0] as usize;
            (n >= 1 && len > 4 * n).then_some(())?;
            Some(Note::Sent((0..n).map(|i| (h16(p, 1 + 4 * i) & 0x0fff, h16(p, 3 + 4 * i) as u32)).collect()))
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
            format!("flow {}: service {}, rate {}, bucket {}, peak {}, latency {} us (status {:02x})", if p[4] == 0 { "out" } else { "in" }, p[5], u32::from_le_bytes(p[6..10].try_into().unwrap()), u32::from_le_bytes(p[10..14].try_into().unwrap()), u32::from_le_bytes(p[14..18].try_into().unwrap()), u32::from_le_bytes(p[18..22].try_into().unwrap()), p[0]),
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
    const OURS: [u16; 25] = [LE_HOST, LOCAL_FEATURES, AFH_ASSESSMENT, QOS_SETUP, FLOW_SPEC, PACKET_TYPE, WRITE_PAGE_SCAN_ACTIVITY, ROLE_DISCOVERY, LINK_POLICY, SUPERVISION_TIMEOUT, FLUSH_TIMEOUT, TX_POWER, RSSI, LINK_QUALITY, FAILED_CONTACTS, AFH_MAP, KEY_SIZE, SCAN_ENABLE, PAGE_SCAN_ACTIVITY, INQUIRY_SCAN_ACTIVITY, PAGE_SCAN_TYPE, INQUIRY_SCAN_TYPE, DEFAULT_LINK_POLICY, PAGE_TIMEOUT, BUFFER_SIZE];
    if status != 0 {
        return OURS.contains(&op).then(|| Note::Chip { text: format!("{op:04x} failed {status:02x}"), now: false });
    }
    let len = r.len();
    let on = |need: usize, text: &dyn Fn() -> String| -> Option<Note> {
        if len < need {
            return None;
        }
        Some(Note::Link { handle: h16(r, 0) & 0x0fff, text: text(), now: false })
    };
    let chip = |need: usize, text: &dyn Fn() -> String| -> Option<Note> {
        (len >= need).then(|| Note::Chip { text: text(), now: false })
    };
    match op {
        ROLE_DISCOVERY => on(3, &|| (if r[2] == 0 { "we lead" } else { "it leads" }).into()),
        LINK_POLICY => on(4, &|| format!("allows {}", policy(h16(r, 2)))),
        SUPERVISION_TIMEOUT => on(4, &|| format!("gives up after {}", ms(h16(r, 2)))),
        FLUSH_TIMEOUT => on(4, &|| match h16(r, 2) { 0 => "never flushes".into(), t => format!("flushes after {}", ms(t)) }),
        TX_POWER => on(3, &|| format!("sends at {} dBm", r[2] as i8)),
        RSSI => on(3, &|| format!("rssi {}", r[2] as i8)),
        LINK_QUALITY => on(3, &|| format!("quality {}", r[2])),
        FAILED_CONTACTS => on(4, &|| format!("failed contacts {}", h16(r, 2))),
        AFH_MAP => on(13, &|| format!("hops on {} of 79 channels (afh {})", channels(&r[2..]), r[2])),
        KEY_SIZE => on(3, &|| format!("key {} bytes", r[2])),
        SCAN_ENABLE => chip(1, &|| format!("scans {}", ["nothing", "inquiry", "page", "inquiry+page"].get(r[0] as usize).unwrap_or(&"?"))),
        PAGE_SCAN_ACTIVITY => chip(4, &|| format!("page scan {} every {}", ms(h16(r, 2)), ms(h16(r, 0)))),
        INQUIRY_SCAN_ACTIVITY => chip(4, &|| format!("inquiry scan {} every {}", ms(h16(r, 2)), ms(h16(r, 0)))),
        PAGE_SCAN_TYPE => chip(1, &|| format!("page scan {}", if r[0] == 1 { "interlaced" } else { "standard" })),
        INQUIRY_SCAN_TYPE => chip(1, &|| format!("inquiry scan {}", if r[0] == 1 { "interlaced" } else { "standard" })),
        DEFAULT_LINK_POLICY => chip(2, &|| format!("links allow {}", policy(h16(r, 0)))),
        PAGE_TIMEOUT => chip(2, &|| format!("calls for {}", ms(h16(r, 0)))),
        LE_HOST => chip(2, &|| format!("ble host {}", if r[0] != 0 { "on" } else { "off" })),
        AFH_ASSESSMENT => chip(1, &|| format!("measures channels itself: {}", yes(r[0] == 1))),
        WRITE_PAGE_SCAN_ACTIVITY => chip(0, &|| "page scan set".into()),
        BUFFER_SIZE => chip(7, &|| format!("acl buffers {} of {} bytes", h16(r, 3), h16(r, 0))),
        // LMP feature bits 9, 18 and 58: whether the sending power is ever turned down.
        LOCAL_FEATURES => chip(8, &|| format!(
            "can do {:02x?}: power control requests {}, power control {}, enhanced power control {}",
            &r[..8], yes(r[1] & 0x02 != 0), yes(r[2] & 0x04 != 0), yes(r[7] & 0x04 != 0)
        )),
        _ => None,
    }
}

/// Every packet between the kernel and the chip, as the kernel's monitor channel shows
/// them: data per link and channel counted, a link's channel requests and answers noted.
pub struct Monitor {
    socket: File,
    device: u16,
    /// Channel numbers to services, per link: (handle, channel, ours) to the service.
    channels: Vec<(u16, u16, bool, u16)>,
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

fn service(psm: u16) -> String {
    match psm {
        OTHER => "other".into(),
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
            btsnoop::record(h16(&buf, 0), self.device, p, at);
            match h16(&buf, 0) {
                // Disconnection Complete: a new link may get this handle.
                3 if p.len() >= 5 && p[0] == 0x05 && p[2] == 0 => {
                    let handle = h16(p, 3) & 0x0fff;
                    self.channels.retain(|c| c.0 != handle);
                    self.counts.retain(|c| c.0 != handle);
                }
                op @ (4 | 5) if p.len() >= 4 => self.acl(op == 5, p, &mut notes),
                _ => {}
            }
        }
        notes
    }

    /// Notes a channel, once, and only while the link has fewer than `PER_LINK`.
    fn add_channel(&mut self, handle: u16, cid: u16, ours: bool, psm: u16) {
        if let Some(c) = self.channels.iter_mut().find(|c| c.0 == handle && c.1 == cid && c.2 == ours) {
            c.3 = psm;
        } else if self.channels.iter().filter(|c| c.0 == handle).count() < PER_LINK {
            self.channels.push((handle, cid, ours, psm));
        }
    }

    fn service_of(&self, handle: u16, cid: u16, ours: bool) -> u16 {
        match cid {
            1 | 2 => 0xfff0 + cid,
            _ => self.channels.iter().find(|c| c.0 == handle && c.1 == cid && c.2 == ours).map_or(0xf000 + cid.min(0xeff), |c| c.3),
        }
    }

    fn acl(&mut self, received: bool, p: &[u8], notes: &mut Vec<(u16, String)>) {
        let handle = h16(p, 0) & 0x0fff;
        let start = (h16(p, 0) >> 12) & 3 != 1;
        let len = h16(p, 2) as usize;
        let data = &p[4..p.len().min(4 + len)];
        // Fragments after the first count for the channel last seen on the link.
        let svc = if start && data.len() >= 4 {
            let cid = h16(data, 2);
            if cid == 1 {
                self.signal(handle, received, &data[4..], notes);
            }
            // We receive on our channel, and send to theirs.
            self.service_of(handle, cid, received)
        } else {
            0xffff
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
                    Some(format!("{from} asks for {} (channel {cid})", service(psm)))
                }
                0x03 if c.len() >= 8 => {
                    let (dcid, scid, result) = (h16(c, 0), h16(c, 2), h16(c, 4));
                    // The answerer's channel is dcid; scid is the asker's.
                    // The asker is the one this answer goes to.
                    let psm = self.channels.iter().find(|x| x.0 == handle && x.1 == scid && x.2 == received);
                    let psm = psm.map(|x| x.3);
                    if let (Some(psm), 0) = (psm, result) {
                        self.add_channel(handle, dcid, !received, psm);
                    }
                    let what = psm.map_or(format!("channel {scid}"), service);
                    let result = match result { 0 => "yes".into(), 1 => "pending".into(), 2 => "no: unknown service".into(), 3 => "no: security".into(), 4 => "no: resources".into(), r => format!("no ({r})") };
                    Some(format!("{from} answer {to} on {what}: {result}"))
                }
                0x05 if c.len() >= 6 && h16(c, 4) != 0 => Some(format!("{from} refused a configuration: {}", h16(c, 4))),
                0x06 if c.len() >= 4 => {
                    // dcid is the receiver's channel, scid the sender's.
                    let (ours, theirs) = if received { (h16(c, 0), h16(c, 2)) } else { (h16(c, 2), h16(c, 0)) };
                    let text = format!("{from} close {}", service(self.service_of(handle, ours, true)));
                    self.channels.retain(|x| !(x.0 == handle && ((x.1 == ours && x.2) || (x.1 == theirs && !x.2))));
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
            let name = if *svc == 0xffff { "continued".into() } else { service(*svc) };
            parts.push(format!("{name} in {}/{} B out {}/{} B", c[0], c[1], c[2], c[3]));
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
        // Supervision timeout changed: 3200 slots.
        assert_eq!(text(event(0x38, &[1, 0, 0x80, 0x0c])), "gives up after 2000 ms of silence");
    }

    #[test]
    fn short_events_give_nothing() {
        for code in 0..=0xffu8 {
            for len in 0..4 {
                let _ = event(code, &vec![0; len]);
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
        assert_eq!(said, ["it asks for hid interrupt (channel 65)", "we answer it on hid interrupt: yes", "we asks for hid control (channel 80)", "it answer us on hid control: yes"]);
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
        assert_eq!(m.channels.len(), PER_LINK, "no duplicates, at most {PER_LINK}");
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
        assert_eq!(notes.last().unwrap().1, "it close hid interrupt");
        assert!(m.channels.is_empty());
        // The same from our side.
        m.acl(true, &acl(1, &[0x02, 1, 4, 0, 0x13, 0, 0x41, 0]), &mut notes);
        m.acl(false, &acl(1, &[0x03, 1, 8, 0, 0x40, 0, 0x41, 0, 0, 0, 0, 0]), &mut notes);
        m.acl(false, &acl(1, &[0x06, 4, 4, 0, 0x41, 0, 0x40, 0]), &mut notes);
        assert_eq!(notes.last().unwrap().1, "we close hid interrupt");
        assert!(m.channels.is_empty());
    }
}
