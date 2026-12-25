// SPDX-License-Identifier: MIT
//! Bluetooth packets that only the tester sends or reads: raw data, the devices in range,
//! echoes, and an empty service discovery.

use dumbfw::bluez::{check, receive, socket, L2capAddress, Peer, BTPROTO_L2CAP};
use dumbfw::hci::{Hci, Packet, ACL};
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

pub fn send_data(hci: &mut Hci, handle: u16, data: &[u8]) -> Result<(), String> {
    const START: u16 = 0x2000;
    let mut packet = vec![ACL];
    packet.extend((handle & 0x0fff | START).to_le_bytes());
    packet.extend((data.len() as u16).to_le_bytes());
    packet.extend_from_slice(data);
    hci.uart.write(&packet).map_err(|e| format!("write: {e}"))
}

/// The next data packet. Drops the events before it.
pub fn receive_data(hci: &mut Hci, timeout: Duration) -> Result<Option<Vec<u8>>, String> {
    let end = Instant::now() + timeout;
    if let Some(data) = hci.data.pop_front() {
        return Ok(Some(data));
    }
    while let Some(packet) = hci.read_packet(end)? {
        if let Packet::Data(data) = packet {
            return Ok(Some(data));
        }
    }
    Ok(None)
}

/// A device's address and signal strength, for counting devices.
pub type Found = ([u8; 6], Option<i8>);

/// The devices in an inquiry result or LE advertising report; empty for other events.
pub fn found_devices(code: u8, data: &[u8]) -> Vec<Found> {
    let addr = |d: &[u8]| -> [u8; 6] { d[..6].try_into().unwrap() };
    let count = data.first().copied().unwrap_or(0) as usize;
    match code {
        // Inquiry Result: address, 3 page scan bytes, class, clock offset.
        0x02 => data.get(1..).unwrap_or_default().chunks_exact(14).take(count).map(|d| (addr(d), None)).collect(),
        // With RSSI: one page scan byte less, RSSI last.
        0x22 => data.get(1..).unwrap_or_default().chunks_exact(14).take(count).map(|d| (addr(d), Some(d[13] as i8))).collect(),
        // Extended: always one device, its name and services follow.
        0x2f if data.len() >= 15 => vec![(addr(&data[1..]), Some(data[14] as i8))],
        // LE Meta, Advertising Report: event type, address type, address, data, RSSI.
        0x3e if data.len() >= 2 && data[0] == 0x02 => {
            let mut found = Vec::new();
            let mut rest = &data[2..];
            for _ in 0..data[1] {
                let Some(&len) = rest.get(8) else { break };
                let end = 9 + len as usize;
                let Some(&rssi) = rest.get(end) else { break };
                found.push((addr(&rest[2..]), Some(rssi as i8)));
                rest = &rest[end + 1..];
            }
            found
        }
        _ => Vec::new(),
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
    use dumbfw::radio::Uart;

    /// Gives its bytes, and keeps what is written.
    struct Port(Vec<u8>, Vec<u8>);

    impl Uart for Port {
        fn mode(&mut self, _: u32, _: bool) -> io::Result<()> {
            Ok(())
        }
        fn read(&mut self, buf: &mut [u8], _: u64) -> io::Result<usize> {
            let n = self.0.len();
            buf[..n].copy_from_slice(&self.0);
            self.0.clear();
            Ok(n)
        }
        fn write(&mut self, data: &[u8]) -> io::Result<()> {
            self.1.extend(data);
            Ok(())
        }
        fn discard_input(&mut self) {}
    }

    #[test]
    fn data_goes_out_and_comes_in_past_events() {
        let mut port = Port(vec![4, 0x13, 1, 0, 2, 1, 0, 2, 0, 7, 7], vec![]);
        let mut hci = Hci::new(&mut port);
        hci.data.push_back(vec![5]);
        let mut receive = || receive_data(&mut hci, Duration::ZERO).unwrap();
        assert_eq!((receive(), receive()), (Some(vec![5]), None));
        assert_eq!(receive_data(&mut hci, Duration::from_millis(20)).unwrap(), Some(vec![7, 7]));
        send_data(&mut hci, 0x0123, &[5, 6]).unwrap();
        assert_eq!(port.1, [2, 0x23, 0x21, 2, 0, 5, 6]);
    }

    #[test]
    fn devices_in_events() {
        let a = [1, 2, 3, 4, 5, 6];
        let mut rssi = vec![1];
        rssi.extend(a);
        rssi.extend([1, 0, 0, 0, 0, 0, 0, 0xc4]);
        assert_eq!(found_devices(0x22, &rssi), [(a, Some(-60))]);
        assert_eq!(found_devices(0x2f, &[rssi.clone(), vec![0; 240]].concat()), [(a, Some(-60))]);
        assert_eq!(found_devices(0x02, &rssi), [(a, None)]);
        let mut le = vec![2, 2, 0, 0];
        le.extend(a);
        le.extend([2, 0xaa, 0xbb, 0xb0, 3, 1]);
        le.extend(a);
        le.extend([0, 0xb1]);
        assert_eq!(found_devices(0x3e, &le), [(a, Some(-80)), (a, Some(-79))]);
        // Damaged events must not crash the tester.
        for code in [0x02, 0x22, 0x2f, 0x3e] {
            for n in 0..le.len() {
                found_devices(code, &le[..n]);
            }
        }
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
