// SPDX-License-Identifier: MIT
//! The kernel's Bluetooth stack without BlueZ's daemon: its management socket
//! (include/net/bluetooth/mgmt.h) and L2CAP sockets.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::time::{Duration, Instant};

const BTPROTO_L2CAP: libc::c_int = 0;
const BTPROTO_HCI: libc::c_int = 1;

/// Management commands.
pub mod op {
    pub const READ_INFO: u16 = 0x0004;
    pub const SET_POWERED: u16 = 0x0005;
    pub const SET_DISCOVERABLE: u16 = 0x0006;
    pub const SET_CONNECTABLE: u16 = 0x0007;
    pub const SET_FAST_CONNECTABLE: u16 = 0x0008;
    pub const SET_BONDABLE: u16 = 0x0009;
    pub const SET_SIMPLE_PAIRING: u16 = 0x000b;
    pub const SET_LE: u16 = 0x000d;
    pub const SET_CLASS: u16 = 0x000e;
    pub const SET_NAME: u16 = 0x000f;
    pub const ADD_UUID: u16 = 0x0010;
    pub const REMOVE_UUID: u16 = 0x0011;
    pub const LOAD_LINK_KEYS: u16 = 0x0012;
    pub const DISCONNECT: u16 = 0x0014;
    pub const PIN_REFUSE: u16 = 0x0017;
    pub const SET_IO_CAPABILITY: u16 = 0x0018;
    pub const UNPAIR: u16 = 0x001b;
    pub const CONFIRM: u16 = 0x001c;
    pub const CONFIRM_REFUSE: u16 = 0x001d;
    pub const SET_SECURE_CONNECTIONS: u16 = 0x002d;
    pub const GET_CONNECTION_INFO: u16 = 0x0031;
    pub const SET_DEF_SYSTEM_CONFIG: u16 = 0x004c;
}

/// Management events. After each comes the peer: address and address type, 7 bytes.
/// In NEW_LINK_KEY one byte goes before it.
pub mod ev {
    pub const COMMAND_COMPLETE: u16 = 0x0001;
    pub const COMMAND_STATUS: u16 = 0x0002;
    pub const NEW_LINK_KEY: u16 = 0x0009;
    pub const CONNECTED: u16 = 0x000b;
    pub const DISCONNECTED: u16 = 0x000c;
    pub const CONNECT_FAILED: u16 = 0x000d;
    pub const PIN_REQUEST: u16 = 0x000e;
    pub const CONFIRM_REQUEST: u16 = 0x000f;
    pub const PAIRING_FAILED: u16 = 0x0011;
}

/// Address, lowest byte first, and address type (0: classic).
pub type Peer = [u8; 7];

/// As people write it, from the lowest byte first.
pub fn address_text(bytes: &[u8]) -> String {
    let hex: Vec<String> = bytes[..6].iter().rev().map(|b| format!("{b:02X}")).collect();
    hex.join(":")
}

/// The reverse; zeros for what is no address.
pub fn address_bytes(text: &str) -> [u8; 6] {
    let mut bytes = [0; 6];
    for (b, hex) in bytes.iter_mut().rev().zip(text.split(':')) {
        *b = u8::from_str_radix(hex, 16).unwrap_or(0);
    }
    bytes
}

/// The device's name in the data that comes with CONNECTED.
pub fn name_in(mut data: &[u8]) -> Option<String> {
    const SHORT: u8 = 8;
    const COMPLETE: u8 = 9;
    while let [len, kind, rest @ ..] = data {
        let len = (*len as usize).checked_sub(1)?;
        let value = rest.get(..len)?;
        if matches!(*kind, SHORT | COMPLETE) {
            let name = String::from_utf8_lossy(value);
            return Some(name.trim_end_matches('\0').to_string()).filter(|n| !n.is_empty());
        }
        data = &rest[len..];
    }
    None
}

pub(crate) fn check(result: libc::c_int) -> io::Result<libc::c_int> {
    if result < 0 { Err(io::Error::last_os_error()) } else { Ok(result) }
}

fn socket(kind: libc::c_int, protocol: libc::c_int) -> io::Result<File> {
    let fd = check(unsafe { libc::socket(libc::AF_BLUETOOTH, kind | libc::SOCK_CLOEXEC, protocol) })?;
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn readable(f: &File, timeout: Duration) -> io::Result<bool> {
    let mut p = libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    match check(unsafe { libc::poll(&mut p, 1, timeout.as_micros().div_ceil(1000) as libc::c_int) }) {
        Ok(n) => Ok(n > 0),
        Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(false),
        Err(e) => Err(e),
    }
}

/// One packet, or None when none came in time. An empty one means the peer closed.
pub fn receive(mut f: &File, timeout: Duration) -> io::Result<Option<Vec<u8>>> {
    if !readable(f, timeout)? {
        return Ok(None);
    }
    let mut buf = vec![0; 2048];
    let n = f.read(&mut buf)?;
    buf.truncate(n);
    Ok(Some(buf))
}

/// One packet, without waiting: false if the queue is full, or encryption is being renewed.
pub fn try_send(f: &File, data: &[u8]) -> io::Result<bool> {
    let n = unsafe { libc::send(f.as_raw_fd(), data.as_ptr().cast(), data.len(), libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL) };
    if n >= 0 {
        return Ok(true);
    }
    let e = io::Error::last_os_error();
    if e.kind() == io::ErrorKind::WouldBlock { Ok(false) } else { Err(e) }
}

// ---- Management ----

pub struct Mgmt {
    socket: File,
    device: u16,
    events: VecDeque<(u16, Vec<u8>)>,
}

pub(crate) fn half(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([data[at], data[at + 1]])
}

impl AsRawFd for Mgmt {
    fn as_raw_fd(&self) -> RawFd {
        self.socket.as_raw_fd()
    }
}

impl Mgmt {
    /// For hci device number `device`.
    pub fn open(device: u16) -> io::Result<Mgmt> {
        #[repr(C)]
        struct Address {
            family: u16,
            device: u16,
            channel: u16,
        }
        let socket = socket(libc::SOCK_RAW, BTPROTO_HCI)?;
        // No device, control channel.
        let a = Address { family: libc::AF_BLUETOOTH as u16, device: 0xffff, channel: 3 };
        check(unsafe { libc::bind(socket.as_raw_fd(), (&raw const a).cast(), size_of::<Address>() as u32) })?;
        Ok(Mgmt { socket, device, events: VecDeque::new() })
    }

    pub fn device(&self) -> u16 {
        self.device
    }

    /// Waits until the kernel has asked the chip what it is. Before that it refuses commands.
    pub fn open_ready(device: u16, limit: Duration) -> Result<Mgmt, String> {
        let mut mgmt = Mgmt::open(device).map_err(|e| format!("management socket: {e}"))?;
        let end = Instant::now() + limit;
        while let Err(e) = mgmt.command(op::READ_INFO, &[]) {
            if Instant::now() > end {
                return Err(format!("hci{device}: {e}"));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(mgmt)
    }

    /// Only what is about our controller, or about all of them.
    fn read(&mut self, timeout: Duration) -> Result<Option<(u16, Vec<u8>)>, String> {
        let packet = receive(&self.socket, timeout).map_err(|e| format!("management socket: {e}"))?;
        Ok(packet.filter(|p| p.len() >= 6 && (half(p, 2) == self.device || half(p, 2) == 0xffff)).map(|p| (half(&p, 0), p[6..].to_vec())))
    }

    /// Events that came while a command waited: the socket is not readable for those.
    pub fn has_events(&self) -> bool {
        !self.events.is_empty()
    }

    /// The next event that does not answer a command.
    pub fn event(&mut self, timeout: Duration) -> Result<Option<(u16, Vec<u8>)>, String> {
        match self.events.pop_front() {
            Some(e) => Ok(Some(e)),
            None => self.read(timeout),
        }
    }

    /// `disconnect` and `unpair` don't wait for the answer, which the device can hold up: it
    /// comes as an event. Only through these two, or `command` could take it for its own.
    pub fn disconnect(&mut self, peer: &[u8]) -> Result<(), String> {
        self.post(op::DISCONNECT, peer)
    }

    pub fn unpair(&mut self, peer: &[u8]) -> Result<(), String> {
        self.post(op::UNPAIR, &[peer, &[1]].concat()) // and disconnect
    }

    fn post(&mut self, opcode: u16, params: &[u8]) -> Result<(), String> {
        let mut packet = Vec::new();
        for v in [opcode, self.device, params.len() as u16] {
            packet.extend(v.to_le_bytes());
        }
        packet.extend_from_slice(params);
        (&self.socket).write_all(&packet).map_err(|e| format!("management socket: {e}"))
    }

    pub fn command(&mut self, opcode: u16, params: &[u8]) -> Result<Vec<u8>, String> {
        self.post(opcode, params)?;
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match self.read(left)? {
                Some((ev::COMMAND_COMPLETE | ev::COMMAND_STATUS, data)) => {
                    if data.len() >= 3 && half(&data, 0) == opcode {
                        return if data[2] == 0 { Ok(data[3..].to_vec()) } else { Err(refusal(data[2])) };
                    }
                }
                Some(event) => self.events.push_back(event),
                None if left.is_zero() => return Err("no answer from the kernel".into()),
                None => (),
            }
        }
    }
}

/// What the kernel says no with, from its status.
fn refusal(status: u8) -> String {
    match status {
        0x0c => "not supported".into(),
        _ => format!("management status {status:02x}"),
    }
}

/// The reader's serial number, like 65-4000-000000, in its EEPROM record. Found by its form:
/// its place, probably byte 8, isn't documented.
pub fn serial_in(record: &[u8]) -> Option<&str> {
    let fits = |w: &&[u8]| w.iter().enumerate().all(|(i, c)| if i == 2 || i == 7 { *c == b'-' } else { c.is_ascii_digit() });
    record.windows(14).find(fits).and_then(|w| std::str::from_utf8(w).ok())
}

/// A keyboard's class of device, as stock.
pub const CLASS_KEYBOARD: [u8; 2] = [5, 0x40];

/// How the firmware and the tester both start: pairing without comparing numbers, as a
/// peripheral with no way to show or enter them. Shared so the tester tests what ships.
pub fn peripheral_setup(name: &str, bondable: bool) -> [(&'static str, u16, Vec<u8>); 5] {
    const NO_INPUT_OUTPUT: u8 = 3;
    [
        ("simple pairing", op::SET_SIMPLE_PAIRING, vec![1]),
        ("secure connections", op::SET_SECURE_CONNECTIONS, vec![1]),
        (if bondable { "bondable" } else { "not pairing" }, op::SET_BONDABLE, vec![bondable as u8]),
        ("io capability", op::SET_IO_CAPABILITY, vec![NO_INPUT_OUTPUT]),
        ("name", op::SET_NAME, name_params(name)),
    ]
}

/// SET_NAME's parameters: the name, and an empty short one.
pub fn name_params(name: &str) -> Vec<u8> {
    let mut v = name.as_bytes().to_vec();
    v.truncate(248);
    v.resize(260, 0);
    v
}

/// What a link key was made with, from its type.
pub fn key_kind(kind: u8) -> &'static str {
    match kind {
        0..=2 => "PIN",
        3 => "debug",
        4 => "P-192, not authenticated",
        5 => "P-192, authenticated",
        7 => "P-256 (Secure Connections), not authenticated",
        8 => "P-256 (Secure Connections), authenticated",
        _ => "unknown",
    }
}

// ---- L2CAP ----

pub const PSM_SDP: u16 = 1;

#[repr(C)]
struct L2capAddress {
    family: u16,
    psm: u16,
    address: [u8; 6],
    cid: u16,
    address_type: u8,
}

impl L2capAddress {
    fn new(address: [u8; 6], psm: u16) -> Self {
        L2capAddress { family: libc::AF_BLUETOOTH as u16, psm: psm.to_le(), address, cid: 0, address_type: 0 }
    }
}

/// The kernel's view of the link to a device.
pub struct Link {
    pub handle: u16,
    /// We lead it (are its central); the device that calls leads unless they switch.
    pub lead: bool,
    /// We called.
    pub ours: bool,
    pub encrypted: bool,
}

#[repr(C)]
struct HciAddress {
    family: u16,
    device: u16,
    channel: u16,
}

/// A raw socket on hci `device`, for what the management API doesn't tell.
pub fn hci_raw(device: u16) -> io::Result<File> {
    hci_socket(device, 0, 0)
}

/// An HCI socket on a `channel` of `device`: 0 raw, 2 the monitor (device 0xffff, all of them).
pub(crate) fn hci_socket(device: u16, channel: u16, flags: libc::c_int) -> io::Result<File> {
    let s = socket(libc::SOCK_RAW | flags, BTPROTO_HCI)?;
    let a = HciAddress { family: libc::AF_BLUETOOTH as u16, device, channel };
    check(unsafe { libc::bind(s.as_raw_fd(), (&raw const a).cast(), size_of::<HciAddress>() as u32) })?;
    Ok(s)
}

/// Which events a raw socket gets, a bit each: none until this is called.
pub(crate) fn hear_events(socket: &File, events: u64) -> io::Result<()> {
    const SOL_HCI: libc::c_int = 0;
    const HCI_FILTER: libc::c_int = 2;
    const EVENT_PACKETS: u32 = 1 << 4;
    // struct hci_ufilter: packet types, events, opcode.
    let mut filter = [0u8; 16];
    filter[..4].copy_from_slice(&EVENT_PACKETS.to_le_bytes());
    filter[4..12].copy_from_slice(&events.to_le_bytes());
    check(unsafe { libc::setsockopt(socket.as_raw_fd(), SOL_HCI, HCI_FILTER, filter.as_ptr().cast(), 16) }).map(drop)
}

/// Sends an HCI command on a raw socket. The answer is an event, for whoever listens.
pub fn hci_command(mut socket: &File, opcode: u16, params: &[u8]) -> io::Result<()> {
    let mut packet = vec![1]; // a command
    packet.extend(opcode.to_le_bytes());
    packet.push(params.len() as u8);
    packet.extend(params);
    socket.write_all(&packet)
}

const COMMAND_COMPLETE: u8 = 0x0e;
pub const LINK_QUALITY: u16 = 0x1403;
pub const RSSI: u16 = 0x1405;
pub const AFH_MAP: u16 = 0x1406;
pub const QOS_SETUP: u16 = 0x0807;
pub const FLOW_SPEC: u16 = 0x0810;
pub const PACKET_TYPE: u16 = 0x040f;
pub const WRITE_PAGE_SCAN_ACTIVITY: u16 = 0x0c1c;
/// Single-slot packets only, basic and EDR: DM1, DH1, 2-DH1, 3-DH1. (The EDR bits say
/// which may NOT be used.)
const ONE_SLOT: u16 = 0x0008 | 0x0010 | 0x0100 | 0x0200 | 0x1000 | 0x2000;
/// What every link asks: best effort, 10 ms at most between turns. (The chip polls every
/// 10 ms whatever is asked: 20, 25 and 40 ms measured the same.)
pub const LATENCY_US: u32 = 10_000;
const TOKEN_RATE: u32 = 8000;

/// What keeps a second device from slowing the first. Not part of the link log: it must
/// stay when the log goes.
pub struct LinkTuning(File);

impl LinkTuning {
    pub fn open(device: u16) -> io::Result<LinkTuning> {
        hci_raw(device).map(LinkTuning)
    }

    /// Single-slot packets, and a turn every 10 ms (best effort): a device can't take
    /// the radio for 3 ms at a time.
    pub fn link(&self, handle: u16) {
        let h = handle.to_le_bytes();
        let t = ONE_SLOT.to_le_bytes();
        let _ = hci_command(&self.0, PACKET_TYPE, &[h[0], h[1], t[0], t[1]]);
        let (service, rate, latency) = (1u8, TOKEN_RATE, LATENCY_US);
        let mut qos = vec![h[0], h[1], 0, service];
        qos.extend(rate.to_le_bytes());
        qos.extend(0u32.to_le_bytes()); // peak: not given
        qos.extend(latency.to_le_bytes());
        qos.extend(u32::MAX.to_le_bytes()); // delay variation: don't care
        let _ = hci_command(&self.0, QOS_SETUP, &qos);
        for direction in [0u8, 1] {
            let mut flow = vec![h[0], h[1], 0, direction, service];
            flow.extend(rate.to_le_bytes());
            flow.extend(0u32.to_le_bytes()); // bucket: none
            flow.extend(0u32.to_le_bytes()); // peak: not given
            flow.extend(latency.to_le_bytes());
            let _ = hci_command(&self.0, FLOW_SPEC, &flow);
        }
    }
}

/// We lead every link. The kernel's link mode, HCI_LM_ACCEPT | HCI_LM_MASTER: no role
/// switch when we call, the lead asked for when a device calls.
const LINK_MODE_LEAD: u32 = 0x8001;
/// The chip's default link policy: hold and sniff, no role switch. Each power-on, the kernel
/// writes its own, with role switch. Ours stays because `lead` runs after the firmware load,
/// while the chip is still up from the kernel's setup, so `SET_POWERED` doesn't run that again.
/// A power-on without `lead` before it would bring role switch back.
const LINK_POLICY_LEAD: u32 = 0x0006;

pub fn lead(device: u16) -> io::Result<()> {
    let s = hci_raw(device)?;
    // hci_dev_req: the device, then at 4 the option.
    const HCISETLINKPOL: u32 = 0x4004_48e1;
    const HCISETLINKMODE: u32 = 0x4004_48e2;
    for (request, option) in [(HCISETLINKMODE, LINK_MODE_LEAD), (HCISETLINKPOL, LINK_POLICY_LEAD)] {
        let mut req = [0u8; 8];
        req[..2].copy_from_slice(&device.to_le_bytes());
        req[4..].copy_from_slice(&option.to_le_bytes());
        check(unsafe { libc::ioctl(s.as_raw_fd(), request as _, req.as_ptr()) })?;
    }
    Ok(())
}

/// Page scan as the kernel's defaults (mgmt_config.c), set by us so a kernel change doesn't
/// change it: standard, not interlaced; every 1.28 s (R1); for 11.25 ms, the shortest. In
/// slots of 0.625 ms.
const PAGE_SCAN: [(u16, u16); 3] = [(0x0000, 0), (0x0001, 0x0800), (0x0002, 0x0012)];
pub const PAGE_SCAN_TEXT: &str = "standard, every 1280 ms for 11.25 ms";

/// SET_DEF_SYSTEM_CONFIG's parameters: type, length and value of each.
pub fn page_scan_config() -> Vec<u8> {
    PAGE_SCAN.iter().flat_map(|&(kind, value)| {
        let ([k0, k1], [v0, v1]) = (kind.to_le_bytes(), value.to_le_bytes());
        [k0, k1, 2, v0, v1]
    }).collect()
}

pub fn link(device: u16, address: &str) -> io::Result<Link> {
    let s = hci_raw(device)?;
    // hci_conn_info_req: the address and link type (ACL), then at 8 hci_conn_info: handle,
    // address, type, out (we called), state, link_mode (bit 0: we lead, bit 2: encrypted).
    let mut req = [0u8; 8 + 16];
    req[..6].copy_from_slice(&address_bytes(address));
    req[6] = 1;
    const HCIGETCONNINFO: u32 = 0x8004_48d5;
    check(unsafe { libc::ioctl(s.as_raw_fd(), HCIGETCONNINFO as _, req.as_mut_ptr()) })?;
    let link_mode = u32::from_le_bytes(req[20..24].try_into().unwrap());
    Ok(Link { handle: half(&req, 8), lead: link_mode & 1 != 0, ours: req[17] != 0, encrypted: link_mode & 4 != 0 })
}

/// How well we hear a device.
pub struct Signal {
    /// In dB.
    pub strength: i8,
    /// How clean its packets come in, of 255. The Realtek doesn't measure it: always 0.
    pub quality: u8,
    /// The link hops over these, of 79: the chip leaves out the ones with interference.
    pub channels: u32,
}

impl Signal {
    /// For the status line.
    pub fn facts(&self) -> Vec<String> {
        let mut facts = vec![format!("{}dB", self.strength)];
        if self.quality > 0 {
            facts.push(format!("quality {}%", self.quality as u32 * 100 / 255));
        }
        facts.push(format!("{} channels", self.channels));
        facts
    }
}

/// Asks the chip, so it takes a few ms.
pub fn signal(device: u16, address: &str) -> io::Result<Signal> {
    let handle = link(device, address)?.handle.to_le_bytes();
    let socket = hci_raw(device)?;
    hear_events(&socket, 1 << COMMAND_COMPLETE)?;
    let ask = |op: u16, len: usize| -> io::Result<Vec<u8>> {
        hci_command(&socket, op, &handle)?;
        let end = Instant::now() + Duration::from_millis(200);
        while let Some(p) = receive(&socket, end.saturating_duration_since(Instant::now()))? {
            if let Some(values) = link_answer(&p, op, handle) {
                return values.filter(|v| v.len() >= len).map(<[u8]>::to_vec).ok_or_else(|| io::Error::other("the chip refused"));
            }
        }
        Err(io::ErrorKind::TimedOut.into())
    };
    Ok(Signal { strength: ask(RSSI, 1)?[0] as i8, quality: ask(LINK_QUALITY, 1)?[0], channels: channels(&ask(AFH_MAP, 11)?) })
}

/// How many channels an answer to `AFH_MAP` has: whether any are left out, then a bit for each.
pub fn channels(answer: &[u8]) -> u32 {
    if answer[0] == 0 { 79 } else { answer[1..11].iter().map(|b| b.count_ones()).sum() }
}

/// The chip's answer to a question about a link, if this packet is that: its values, or None
/// inside when it refused.
fn link_answer(p: &[u8], op: u16, handle: [u8; 2]) -> Option<Option<&[u8]>> {
    // Packet type, event, length, commands allowed, opcode, status, handle, values.
    let ours = p.len() >= 9 && p[1] == COMMAND_COMPLETE && half(p, 4) == op && p[7..9] == handle;
    ours.then(|| (p[6] == 0).then_some(&p[9..]))
}

/// Only for devices we have a key of, and encrypted.
fn require_key(s: &File) -> io::Result<()> {
    const SOL_BLUETOOTH: libc::c_int = 274;
    const BT_SECURITY: libc::c_int = 4;
    let medium = [2u8, 0];
    check(unsafe { libc::setsockopt(s.as_raw_fd(), SOL_BLUETOOTH, BT_SECURITY, medium.as_ptr().cast(), 2) }).map(|_| ())
}

/// Starts connecting. Once the socket is writable, `connect_result` tells how that went.
pub fn connect(address: &str, psm: u16) -> io::Result<File> {
    let s = socket(libc::SOCK_SEQPACKET | libc::SOCK_NONBLOCK, BTPROTO_L2CAP)?;
    require_key(&s)?;
    let a = L2capAddress::new(address_bytes(address), psm);
    match check(unsafe { libc::connect(s.as_raw_fd(), (&raw const a).cast(), size_of::<L2capAddress>() as u32) }) {
        Err(e) if e.raw_os_error() != Some(libc::EINPROGRESS) => Err(e),
        _ => Ok(s),
    }
}

/// False while it still goes on.
pub fn connect_result(s: &File) -> io::Result<bool> {
    let mut p = libc::pollfd { fd: s.as_raw_fd(), events: libc::POLLOUT, revents: 0 };
    if check(unsafe { libc::poll(&mut p, 1, 0) })? == 0 {
        return Ok(false);
    }
    let (mut error, mut len): (libc::c_int, u32) = (0, 4);
    check(unsafe { libc::getsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_ERROR, (&raw mut error).cast(), &mut len) })?;
    match error {
        0 if p.revents & libc::POLLHUP != 0 => Err(io::ErrorKind::ConnectionReset.into()),
        0 => Ok(true),
        e => Err(io::Error::from_raw_os_error(e)),
    }
}

/// The largest packet the other side takes.
pub fn send_limit(s: &File) -> usize {
    const SOL_L2CAP: libc::c_int = 6;
    const L2CAP_OPTIONS: libc::c_int = 1;
    let (mut options, mut len) = ([0u16; 6], 12);
    let r = unsafe { libc::getsockopt(s.as_raw_fd(), SOL_L2CAP, L2CAP_OPTIONS, options.as_mut_ptr().cast(), &mut len) };
    if r < 0 { 48 } else { options[0].max(48) as usize }
}

/// Waits for connections to a service. `accept` once it is readable.
pub struct Listener(File);

impl AsRawFd for Listener {
    fn as_raw_fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }
}

impl Listener {
    /// `secure`: only for devices we have a key of.
    pub fn with(psm: u16, secure: bool) -> io::Result<Listener> {
        // Non-blocking: a channel can go between poll and accept, and accept must not wait then.
        let s = socket(libc::SOCK_SEQPACKET | libc::SOCK_NONBLOCK, BTPROTO_L2CAP)?;
        if secure {
            require_key(&s)?;
        }
        let a = L2capAddress::new([0; 6], psm);
        check(unsafe { libc::bind(s.as_raw_fd(), (&raw const a).cast(), size_of::<L2capAddress>() as u32) })?;
        check(unsafe { libc::listen(s.as_raw_fd(), 5) })?;
        Ok(Listener(s))
    }

    /// The connection and the device's address.
    pub fn accept(&self, timeout: Duration) -> io::Result<Option<(File, String)>> {
        if !readable(&self.0, timeout)? {
            return Ok(None);
        }
        let (mut a, mut len) = (L2capAddress::new([0; 6], 0), size_of::<L2capAddress>() as u32);
        let fd = match check(unsafe { libc::accept4(self.0.as_raw_fd(), (&raw mut a).cast(), &mut len, libc::SOCK_CLOEXEC) }) {
            Err(e) if matches!(e.raw_os_error(), Some(libc::EAGAIN | libc::ECONNABORTED)) => return Ok(None),
            fd => fd?,
        };
        Ok(Some((unsafe { File::from_raw_fd(fd) }, address_text(&a.address))))
    }
}

/// L2CAP echo requests over an existing connection, like l2ping.
pub struct Echo {
    socket: File,
    ident: u8,
}

impl Echo {
    pub fn new(peer: &Peer) -> io::Result<Echo> {
        let s = socket(libc::SOCK_RAW, BTPROTO_L2CAP)?;
        let limit = libc::timeval { tv_sec: 5, tv_usec: 0 };
        let len = size_of::<libc::timeval>() as u32;
        check(unsafe { libc::setsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_SNDTIMEO, (&raw const limit).cast(), len) })?;
        let a = L2capAddress::new(peer[..6].try_into().unwrap(), 0);
        check(unsafe { libc::connect(s.as_raw_fd(), (&raw const a).cast(), size_of::<L2capAddress>() as u32) })?;
        Ok(Echo { socket: s, ident: 199 })
    }

    /// The round trip, or None when the answer did not come or was damaged.
    pub fn ping(&mut self, data: &[u8], timeout: Duration) -> io::Result<Option<Duration>> {
        const REQUEST: u8 = 0x08;
        const ANSWER: u8 = 0x09;
        // The kernel's own requests use the numbers below 129.
        self.ident = if self.ident >= 254 { 200 } else { self.ident + 1 };
        let mut packet = vec![REQUEST, self.ident];
        packet.extend((data.len() as u16).to_le_bytes());
        packet.extend_from_slice(data);
        let begin = Instant::now();
        (&self.socket).write_all(&packet)?;
        while let Some(p) = receive(&self.socket, timeout.saturating_sub(begin.elapsed()))? {
            if p.is_empty() {
                return Err(io::ErrorKind::ConnectionReset.into());
            }
            if p.len() >= 4 && p[0] == ANSWER && p[1] == self.ident {
                return Ok((p[4..] == *data).then(|| begin.elapsed()));
            }
        }
        Ok(None)
    }
}

/// Answers a service discovery request as a device without services.
pub fn sdp_nothing(request: &[u8]) -> Option<Vec<u8>> {
    let (kind, body): (u8, &[u8]) = match request.first()? {
        0x02 => (0x03, &[0, 0, 0, 0, 0]),       // service search: 0 in all, 0 here, no more
        0x04 => (0x01, &[0, 2]),                // attributes: no such record
        0x06 => (0x07, &[0, 2, 0x35, 0, 0]),    // both: 2 bytes, an empty list, no more
        _ => (0x01, &[0, 3]),                   // error: bad request
    };
    let mut v = vec![kind, *request.get(1)?, *request.get(2)?, 0, body.len() as u8];
    v.extend_from_slice(body);
    Some(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals() {
        assert_eq!([0x0c, 0x0b].map(refusal), ["not supported", "management status 0b"]);
    }

    #[test]
    fn signal_facts() {
        let facts = |quality| Signal { strength: -37, quality, channels: 74 }.facts().join(", ");
        assert_eq!(facts(243), "-37dB, quality 95%, 74 channels");
        assert_eq!(facts(0), "-37dB, 74 channels", "not measured");
    }

    #[test]
    fn signal_answers() {
        let answer = |status, value| [4, COMMAND_COMPLETE, 7, 1, 0x05, 0x14, status, 11, 0, value];
        assert_eq!(link_answer(&answer(0, 0xdb), RSSI, [11, 0]), Some(Some(&[0xdb][..])));
        assert_eq!(link_answer(&answer(2, 0), RSSI, [11, 0]), Some(None), "refused");
        assert_eq!(link_answer(&answer(0, 1), LINK_QUALITY, [11, 0]), None, "another question");
        assert_eq!(link_answer(&answer(0, 1), RSSI, [12, 0]), None, "another link");
        assert_eq!(link_answer(&answer(0, 1)[..7], RSSI, [11, 0]), None);
        assert_eq!(channels(&[1, 0xff, 0, 0, 0, 0, 0, 0, 0, 0, 0x7f]), 15);
        assert_eq!(channels(&[0; 11]), 79, "none left out");
    }

    #[test]
    fn link_tuning_is_what_was_measured() {
        assert_eq!(ONE_SLOT, 0x3318);
        assert_eq!(LATENCY_US, 10_000);
        assert_eq!((LINK_MODE_LEAD, LINK_POLICY_LEAD), (0x8001, 0x0006));
    }

    #[test]
    fn page_scan_defaults() {
        assert_eq!(page_scan_config(), [0, 0, 2, 0, 0, 1, 0, 2, 0, 0x08, 2, 0, 2, 0x12, 0]);
    }

    #[test]
    fn kernel_layouts() {
        assert_eq!(size_of::<L2capAddress>(), 14);
        let name = name_params("ab");
        assert_eq!((name.len(), &name[..3]), (260, &[b'a', b'b', 0][..]));
        assert_eq!(name_params(&"x".repeat(300))[247..250], [b'x', 0, 0]);
    }

    #[test]
    fn serial_numbers() {
        let mut record = [0xff; 60];
        assert_eq!(serial_in(&record), None);
        record[8..23].copy_from_slice(b"65-4000-012345\0");
        assert_eq!(serial_in(&record), Some("65-4000-012345"));
        assert_eq!(serial_in(&record[..21]), None);
        record[10] = b'0';
        assert_eq!(serial_in(&record), None);
    }

    #[test]
    fn addresses_and_names() {
        assert_eq!(address_text(&[1, 0x53, 0, 0x5e, 0, 0xa0, 9]), "A0:00:5E:00:53:01");
        assert_eq!(address_bytes("A0:00:5E:00:53:01"), [1, 0x53, 0, 0x5e, 0, 0xa0]);
        assert_eq!(address_bytes("no"), [0; 6]);
        assert_eq!(name_in(&[4, 0x0d, 1, 2, 3, 3, 9, b'P', b'C']).as_deref(), Some("PC"));
        assert_eq!((name_in(&[]), name_in(&[0, 9]), name_in(&[9, 9, b'P']), name_in(&[1, 9])), (None, None, None, None));
    }

    #[test]
    fn sdp_answers() {
        let request = [0x06, 0x12, 0x34, 0, 15, 0x35, 3, 0x19, 0x11, 0x24, 0xff, 0xff, 0x35, 5, 0x0a, 0, 0, 0xff, 0xff, 0];
        assert_eq!(sdp_nothing(&request).unwrap(), [0x07, 0x12, 0x34, 0, 5, 0, 2, 0x35, 0, 0]);
        assert_eq!(sdp_nothing(&[0x02, 0, 1]).unwrap(), [0x03, 0, 1, 0, 5, 0, 0, 0, 0, 0]);
        assert_eq!(sdp_nothing(&[0x04, 0, 1]).unwrap(), [0x01, 0, 1, 0, 2, 0, 2]);
        assert_eq!(sdp_nothing(&[0x06, 0]), None);
        assert_eq!(sdp_nothing(&[]), None);
    }
}
