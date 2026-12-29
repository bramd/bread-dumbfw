//! Every HCI packet of the session, in btsnoop form (Linux monitor), for the stick. What is
//! typed or read stays out: data keeps only its headers, except channel signalling. Events not
//! known to be safe, and commands known to be unsafe, keep only their headers. Keys, PINs, passkeys and
//! names are blanked; device addresses become 01:00:00:00:00:00, 02:….

use crate::bluez::{half as h16, READ_ADDRESS};
use std::fs::File;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

struct Trace {
    data: Vec<u8>,
    addresses: Vec<[u8; 6]>,
    full: bool,
}

static TRACE: Mutex<Trace> = Mutex::new(Trace::new());
/// `MARKER` was on the stick: the monitor socket is opened and every packet traced.
static TRACING: AtomicBool = AtomicBool::new(false);
/// On the stick at boot, or when it goes in later: the trace from then on, until switched off.
pub const MARKER: &str = "dumbfw-hci-trace";

pub fn start() {
    TRACING.store(true, Ordering::Relaxed);
}

pub fn tracing() -> bool {
    TRACING.load(Ordering::Relaxed)
}

const TRACE_MAX: usize = 8 << 20;
/// 1970 in btsnoop's µs since year 0. The time since boot is added, so a trace starts in 1970.
const BTSNOOP_EPOCH: u64 = 0x00dc_ddb3_0f2f_8000;
/// More devices than this get one shared stand-in address.
const ADDRESSES_MAX: usize = 200;

pub(crate) fn record(opcode: u16, device: u16, p: &[u8], at: u64) {
    TRACE.lock().unwrap_or_else(|e| e.into_inner()).add(opcode, device, p, at);
}

/// Writes the trace so far to `path`, if there is one.
pub fn write(path: &str) -> io::Result<()> {
    let t = TRACE.lock().unwrap_or_else(|e| e.into_inner());
    if t.data.is_empty() {
        return Ok(());
    }
    let mut f = File::create(path)?;
    f.write_all(HEADER)?;
    f.write_all(&t.data)?;
    drop(t); // Bluetooth goes on meanwhile
    f.sync_all()
}

/// Version 1, type 2001: Linux monitor.
const HEADER: &[u8] = b"btsnoop\0\0\0\0\x01\0\0\x07\xd1";

/// Commands that start with a device's address. A Command Complete that repeats it has it after the status.
fn has_address(op: u16) -> bool {
    matches!(op, 0x0405 | 0x0408..=0x040e | 0x0419 | 0x041a | 0x0429..=0x0430 | 0x0433 | 0x0434 | 0x080b | 0x0c0d | 0x0c12)
}

/// Where a device's address is in a command (opcode, length, parameters) or an event
/// (code, length, parameters).
fn address_at(opcode: u16, p: &[u8]) -> Option<usize> {
    let at = match opcode {
        2 if p.len() >= 3 && has_address(h16(p, 0)) => 3,
        3 if p.len() >= 2 => match p[0] {
            0x04 | 0x16..=0x18 | 0x20 | 0x31..=0x35 | 0x3b..=0x3d => 2,
            0x07 | 0x12 | 0x36 => 3,
            0x03 | 0x2c => 5,
            // Command Complete: our own, or the one the command had.
            0x0e if p.len() >= 6 && (h16(p, 3) == READ_ADDRESS || has_address(h16(p, 3))) => 6,
            _ => return None,
        },
        _ => return None,
    };
    (p.len() >= at + 6).then_some(at)
}

/// Events kept whole: no key or name in them, and an address only in 0x0e (see `address_at`).
const SAFE_EVENTS: [u8; 20] = [0x05, 0x06, 0x08, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f, 0x10, 0x13, 0x14, 0x1a, 0x1b, 0x1d, 0x21, 0x2e, 0x30, 0x38, 0x09, 0x0a];

impl Trace {
    const fn new() -> Trace {
        Trace { data: Vec::new(), addresses: Vec::new(), full: false }
    }

    /// How much of a packet may be kept, with its secrets blanked.
    fn scrub(&mut self, opcode: u16, p: &mut [u8]) -> usize {
        fn blank(p: &mut [u8], from: usize, to: usize) {
            let n = p.len();
            p[from.min(n)..to.min(n)].fill(0);
        }
        let mut keep = p.len();
        match opcode {
            2 if p.len() >= 3 => {
                let op = h16(p, 0);
                match op {
                    0x040b => blank(p, 9, 25),
                    0x040d => blank(p, 10, 26),
                    0x042e => blank(p, 9, 13),
                    // Stored keys, event filters (with addresses), our name and extended
                    // inquiry response (with the serial number), LE and vendor commands.
                    0x0c11 | 0x0c05 | 0x0c13 | 0x0c52 => keep = 3,
                    _ if op >> 10 == 0x08 || op >> 10 == 0x3f => keep = 3,
                    _ => {}
                }
            }
            3 if p.len() >= 2 => match p[0] {
                0x07 => keep = keep.min(9),
                0x18 => blank(p, 8, 24),
                0x33 | 0x3b => blank(p, 8, 12),
                // Our name read back: the answer's header and status only.
                0x0e if p.len() >= 6 && h16(p, 3) == 0x0c14 => keep = 6,
                c if SAFE_EVENTS.contains(&c) || address_at(3, p).is_some() => {}
                _ => keep = 2,
            },
            // Data: the ACL and L2CAP headers; signalling whole.
            4 | 5 if p.len() >= 4 => {
                let start = (h16(p, 0) >> 12) & 3 != 1;
                if !(start && p.len() >= 8 && h16(p, 6) == 1) {
                    keep = keep.min(if start { 8 } else { 4 });
                }
            }
            _ => keep = 0,
        }
        if let Some(i) = address_at(opcode, p) {
            let a: [u8; 6] = p[i..i + 6].try_into().unwrap();
            if a != [0; 6] && !self.addresses.contains(&a) {
                if self.addresses.len() < ADDRESSES_MAX {
                    self.addresses.push(a);
                } else {
                    p[i..i + 6].copy_from_slice(&[0xff, 0, 0, 0, 0, 0]);
                }
            }
        }
        let p = &mut p[..keep];
        for (n, a) in self.addresses.iter().enumerate() {
            let mut i = 0;
            while i + 6 <= p.len() {
                if &p[i..i + 6] == a {
                    p[i..i + 6].copy_from_slice(&[n as u8 + 1, 0, 0, 0, 0, 0]);
                    i += 6;
                } else {
                    i += 1;
                }
            }
        }
        keep
    }

    fn add(&mut self, opcode: u16, device: u16, packet: &[u8], at: u64) {
        if !(2..=5).contains(&opcode) || packet.is_empty() || self.full {
            return;
        }
        let mut p = packet.to_vec();
        let keep = self.scrub(opcode, &mut p);
        p.truncate(keep);
        if self.data.len() + p.len() + 24 > TRACE_MAX {
            self.full = true;
            return;
        }
        let flags = (((device as u32) << 16) | opcode as u32).to_be_bytes();
        let time = (BTSNOOP_EPOCH + at).to_be_bytes();
        let (whole, kept) = ((packet.len() as u32).to_be_bytes(), (p.len() as u32).to_be_bytes());
        for part in [&whole[..], &kept[..], &flags[..], &[0; 4][..], &time[..], &p[..]] {
            self.data.extend_from_slice(part);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linklog::tests::acl;

    const ADDRESS: [u8; 6] = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66];
    const KEY: [u8; 16] = [0xab; 16];

    fn contains(hay: &[u8], needle: &[u8]) -> bool {
        hay.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn the_trace_keeps_no_address_key_name_or_text() {
        let mut t = Trace::new();
        // Link Key Request Reply: address and key.
        let mut cmd = vec![0x0b, 0x04, 22];
        cmd.extend(ADDRESS);
        cmd.extend(KEY);
        t.add(2, 0, &cmd, 1);
        // Link Key Notification: address, key, type.
        let mut ev = vec![0x18, 23];
        ev.extend(ADDRESS);
        ev.extend(KEY);
        ev.push(4);
        t.add(3, 0, &ev, 2);
        // Remote Name Request Complete: status, address, name.
        let mut name = vec![0x07, 255, 0];
        name.extend(ADDRESS);
        name.extend(b"Secret phone");
        t.add(3, 0, &name, 3);
        // An address in a command complete, learned before.
        let mut cc = vec![0x0e, 10, 1, 0x0b, 0x04, 0];
        cc.extend(ADDRESS);
        t.add(3, 0, &cc, 4);
        // An unknown event with an address: header only.
        let mut inquiry = vec![0x02, 15, 1];
        inquiry.extend([9, 8, 7, 6, 5, 4]);
        t.add(3, 0, &inquiry, 5);
        // LE commands: header only.
        let mut le = vec![0x0d, 0x20, 25];
        le.extend([0; 6]);
        le.extend([9, 8, 7, 6, 5, 4]);
        t.add(2, 0, &le, 6);
        // Our own name, with the serial number: written, and read back.
        let mut named = vec![0x13, 0x0c, 248];
        named.extend(b"Brailliant BI 40X 12345");
        t.add(2, 0, &named, 6);
        let mut eir = vec![0x52, 0x0c, 241, 0, 24, 9];
        eir.extend(b"Brailliant BI 40X 12345");
        t.add(2, 0, &eir, 6);
        let mut read = vec![0x0e, 252, 1, 0x14, 0x0c, 0];
        read.extend(b"Brailliant BI 40X 12345");
        t.add(3, 0, &read, 6);
        // Typed text on the interrupt channel: headers only.
        t.add(5, 0, &acl(0x40, b"\xa1\x01password"), 7);
        // Signalling whole.
        t.add(5, 0, &acl(1, &[0x02, 1, 4, 0, 0x13, 0, 0x41, 0]), 8);
        assert!(!contains(&t.data, &ADDRESS));
        assert!(!contains(&t.data, &KEY));
        assert!(!contains(&t.data, b"Secret"));
        assert!(!contains(&t.data, b"password"));
        assert!(!contains(&t.data, b"12345"));
        assert!(!contains(&t.data, &[9, 8, 7, 6, 5, 4]));
        assert!(contains(&t.data, &[1, 0, 0, 0, 0, 0]));
        assert!(contains(&t.data, &[0x02, 1, 4, 0, 0x13, 0, 0x41, 0]));
    }

    #[test]
    fn a_later_fragment_keeps_no_text() {
        // Its text looks like the signalling channel's header.
        let mut t = Trace::new();
        t.add(5, 0, b"\x01\x10\x08\x00ab\x01\x00text", 0);
        assert_eq!(t.data[24..], [1, 0x10, 8, 0]);
    }

    #[test]
    fn each_packet_hides_its_own_address_and_key() {
        // What comes before the address, between address and secret, and the secret's length.
        let packets: [(u16, &[u8], &[u8], usize); 13] = [
            (2, &[0x0b, 0x04, 22], &[], 16),
            (2, &[0x0d, 0x04, 23], &[16], 16),
            (2, &[0x2e, 0x04, 10], &[], 4),
            (3, &[0x18, 22], &[], 16),
            (3, &[0x33, 10], &[], 4),
            (3, &[0x3b, 10], &[], 4),
            (3, &[0x04, 6], &[], 0),
            (3, &[0x07, 7, 0], &[], 0),
            (3, &[0x12, 7, 0], &[], 0),
            (3, &[0x36, 7, 0], &[], 0),
            (3, &[0x03, 9, 0, 1, 0], &[], 0),
            (3, &[0x0e, 10, 1, 0x09, 0x10, 0], &[], 0),
            (3, &[0x0e, 10, 1, 0x0b, 0x04, 0], &[], 0),
        ];
        for (opcode, before, between, secret) in packets {
            let mut t = Trace::new();
            t.add(opcode, 0, &[before, &ADDRESS, between, &KEY[..secret]].concat(), 0);
            let hidden = [before, &[1, 0, 0, 0, 0, 0], between, &[0; 16][..secret]].concat();
            assert_eq!(t.data[24..], hidden, "{before:x?}");
        }
    }

    #[test]
    fn a_first_packet_with_an_address_hides_it() {
        let commands = [0x0405u16, 0x0408, 0x040e, 0x0419, 0x041a, 0x0429, 0x0430, 0x0433, 0x0434, 0x080b, 0x0c0d, 0x0c12];
        let commands = commands.map(|op| (2, vec![op as u8, (op >> 8) as u8, 6]));
        let events = [0x16u8, 0x17, 0x20, 0x31, 0x35, 0x3c, 0x3d].map(|code| (3, vec![code, 6]));
        for (opcode, header) in commands.into_iter().chain(events) {
            let mut t = Trace::new();
            t.add(opcode, 0, &[&header[..], &ADDRESS].concat(), 0);
            assert_eq!(t.data[24..], [&header[..], &[1, 0, 0, 0, 0, 0]].concat(), "{header:x?}");
        }
    }

    #[test]
    fn commands_with_keys_or_addresses_keep_only_their_header() {
        // A stored key, an event filter, and one of the chip's maker.
        for command in [[0x11, 0x0c], [0x05, 0x0c], [0x22, 0xfc]] {
            let mut t = Trace::new();
            t.add(2, 0, &[&command[..], &[22], &ADDRESS, &KEY].concat(), 0);
            assert_eq!((&t.data[..8], &t.data[24..]), (&[0, 0, 0, 25, 0, 0, 0, 3][..], &[command[0], command[1], 22][..]));
            assert!(t.addresses.is_empty());
        }
    }

    #[test]
    fn the_trace_is_btsnoop() {
        // Version 1, type 2001.
        assert_eq!(HEADER, [&b"btsnoop\0"[..], &1u32.to_be_bytes(), &2001u32.to_be_bytes()].concat());
        let mut t = Trace::new();
        t.add(5, 3, &acl(0x40, &[1, 2, 3, 4]), 1_500_000);
        // Original length 12, kept 8, flags: index 3, opcode 5, no drops, time.
        assert_eq!(&t.data[..16], &[0, 0, 0, 12, 0, 0, 0, 8, 0, 3, 0, 5, 0, 0, 0, 0]);
        assert_eq!(u64::from_be_bytes(t.data[16..24].try_into().unwrap()), BTSNOOP_EPOCH + 1_500_000);
        assert_eq!(t.data.len(), 24 + 8);
        // Nothing for other kinds, or nothing at all.
        t.add(0, 3, &[1, 2, 3], 0);
        t.add(3, 3, &[], 0);
        assert_eq!(t.data.len(), 32);
    }

    #[test]
    fn the_trace_stops_when_full() {
        let mut t = Trace::new();
        let signal = acl(1, &vec![0; 1000]);
        while !t.full {
            t.add(5, 0, &signal, 0);
        }
        assert!(t.data.len() <= TRACE_MAX);
        // Nor one that would still fit: no gap in the trace.
        let len = t.data.len();
        t.add(3, 0, &[0x05, 4, 0, 1, 0, 0x13], 0);
        assert_eq!(t.data.len(), len);
    }

    #[test]
    fn a_crowd_of_devices_leaves_no_address() {
        let mut t = Trace::new();
        let asks = |n: u16| [&[0x04, 10, n as u8, (n >> 8) as u8][..], &[0x77; 4], &[0, 0, 0, 1]].concat();
        for n in 0..=ADDRESSES_MAX as u16 {
            t.add(3, 0, &asks(n), 0);
        }
        // One more, in the answer to a Link Key Request Reply.
        t.add(3, 0, &[0x0e, 10, 1, 0x0b, 0x04, 0, 0xfe, 0xfe, 0x77, 0x77, 0x77, 0x77], 0);
        assert_eq!(t.addresses.len(), ADDRESSES_MAX);
        assert!(!contains(&t.data, &[0x77; 4]));
        assert!(contains(&t.data, &[0xff, 0, 0, 0, 0, 0]));
    }

    #[test]
    fn written_with_its_header_once_there_is_something() {
        let path = std::env::temp_dir().join(format!("dumbfw-btsnoop-{}", std::process::id()));
        let path = path.to_str().unwrap();
        write(path).unwrap();
        assert!(!std::path::Path::new(path).exists());
        record(3, 0, &[0x05, 4, 0, 1, 0, 0x13], 0);
        write(path).unwrap();
        let file = std::fs::read(path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(file.starts_with(HEADER));
        assert!(file.ends_with(&[0x05, 4, 0, 1, 0, 0x13]));
    }
}
