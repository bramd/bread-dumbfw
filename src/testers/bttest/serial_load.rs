// SPDX-License-Identifier: MIT
//! Loads firmware through the chip's boot loader on the serial port. dumbfw does it over SDIO.

use dumbfw::nxp88w8997::firmware::{Image, Loaded, HEADER, MAX_LOAD, MAX_RESENT};
use dumbfw::uart::Uart;
use std::time::{Duration, Instant};

const REQUEST: u8 = 0xa5;
const CHIP: u8 = 0xaa;
const ACK: u8 = 0x5a;

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Boot {
    /// The boot loader wants this many bytes.
    Request(u16),
    /// The boot loader started; the chip's ID.
    Chip(u16),
}

/// Takes the first boot loader message out of `buf`, dropping what comes before it. Each
/// is a type byte, a 16-bit value and the value's complement.
pub fn take_boot(buf: &mut Vec<u8>) -> Option<Boot> {
    while let Some(start) = buf.iter().position(|&b| b == REQUEST || b == CHIP) {
        buf.drain(..start);
        if buf.len() < 5 {
            return None;
        }
        let value = u16::from_le_bytes([buf[1], buf[2]]);
        if value == !u16::from_le_bytes([buf[3], buf[4]]) {
            let kind = buf[0];
            buf.drain(..5);
            return Some(if kind == REQUEST { Boot::Request(value) } else { Boot::Chip(value) });
        }
        buf.remove(0);
    }
    buf.clear();
    None
}

fn next_boot(uart: &mut dyn Uart, buf: &mut Vec<u8>, timeout: Duration) -> Result<Option<Boot>, String> {
    let end = Instant::now() + timeout;
    loop {
        if let Some(b) = take_boot(buf) {
            return Ok(Some(b));
        }
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(None);
        }
        let mut part = [0u8; 256];
        let n = uart.read(&mut part, left.as_millis() as u64 + 1).map_err(|e| format!("read: {e}"))?;
        buf.extend_from_slice(&part[..n]);
    }
}

/// Loads an image through the serial boot loader, at the port's current speed.
/// `progress` gets the bytes sent so far.
pub fn load_uart(uart: &mut dyn Uart, image: &Image, progress: &mut dyn FnMut(usize)) -> Result<Loaded, String> {
    let begin = Instant::now();
    let mut stats = Loaded::default();
    // Unanswered requests may have piled up. Read them all, until a pause: one answer is
    // enough, and a loader that asks only once must not lose its request.
    let mut buf = Vec::new();
    for _ in 0..1000 {
        let mut part = [0u8; 256];
        match uart.read(&mut part, 5).map_err(|e| format!("read: {e}"))? {
            0 => break,
            n => buf.extend_from_slice(&part[..n]),
        }
    }
    let mut next = 0; // first byte not sent yet
    let mut last = 0..0;
    loop {
        if begin.elapsed() > MAX_LOAD {
            return Err(format!("too slow, at {next} of {}: {stats:?}", image.size()));
        }
        let mut message = next_boot(uart, &mut buf, Duration::from_secs(2))?;
        // The chip waits for our answer, so more messages are repeats of the same request.
        while let Some(newer) = take_boot(&mut buf) {
            message = Some(newer);
        }
        let len = match message {
            Some(Boot::Request(len)) => len as usize,
            Some(Boot::Chip(_)) if next == 0 => continue,
            Some(Boot::Chip(id)) => {
                stats.restarts += 1;
                if stats.restarts > 3 {
                    return Err(format!("chip {id:04x} keeps restarting: {stats:?}"));
                }
                (next, last) = (0, 0..0);
                uart.write(&[ACK]).map_err(|e| format!("write: {e}"))?;
                continue;
            }
            // Some loaders jump to the new code without asking for 0 bytes first.
            None if next == image.size() => break,
            None if next == 0 => return Err("no request from the boot loader".into()),
            None => return Err(format!("silent at {next} of {}: {stats:?}", image.size())),
        };
        uart.write(&[ACK]).map_err(|e| format!("write: {e}"))?;
        if len == 0 {
            if next < image.size() {
                return Err(format!("chip stopped at {next} of {}: {stats:?}", image.size()));
            }
            break;
        }
        let again = len & 1 == 1 && !last.is_empty();
        let lost_place = len == HEADER && last.len() == HEADER && next < image.size() && image.piece(next) != HEADER;
        let range = if again || lost_place {
            stats.resent += 1;
            if stats.resent > MAX_RESENT {
                return Err(format!("too many errors at {next} of {}: {stats:?}", image.size()));
            }
            last.clone()
        } else {
            let len = len & !1;
            if next == image.size() {
                return Err(format!("asked for {len} bytes after the end: {stats:?}"));
            }
            if len != image.piece(next) {
                stats.odd_lengths += 1;
            }
            next..(next + len).min(image.size())
        };
        uart.write(&image.data()[range.clone()]).map_err(|e| format!("write at {next}: {e}"))?;
        stats.pieces += 1;
        next = range.end;
        last = range;
        progress(next);
    }
    stats.bytes = next;
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::io;

    fn word(data: &[u8]) -> u32 {
        u32::from_le_bytes(data[..4].try_into().unwrap())
    }

    fn image_bytes(payloads: &[usize]) -> Vec<u8> {
        let mut v = Vec::new();
        let mut block = |cmd: u32, payload: usize| {
            for w in [cmd, 0x1000, payload as u32, 0] {
                v.extend_from_slice(&w.to_le_bytes());
            }
            v.extend((0..payload).map(|i| (i * 7) as u8));
        };
        payloads.iter().for_each(|&p| block(1, p));
        block(4, 0);
        v
    }

    #[test]
    fn boot_messages_are_found_between_noise() {
        let mut buf = vec![0, 0xa5, 0xa5, 0x10, 0x00, 0xef, 0xff, 0xaa, 0x41, 0x50, 0xbe, 0xaf, 0xa5, 0x10];
        assert_eq!(take_boot(&mut buf), Some(Boot::Request(16)));
        assert_eq!(take_boot(&mut buf), Some(Boot::Chip(0x5041)));
        assert_eq!(take_boot(&mut buf), None);
        assert_eq!(buf, [0xa5, 0x10]); // the rest may still come
    }

    /// The serial boot loader; `bad` pieces (by count) get a checksum error first.
    struct BootRom {
        got: Vec<u8>,
        out: VecDeque<u8>,
        want: usize,
        incoming: Vec<u8>,
        acked: bool,
        pieces: usize,
        bad: Vec<usize>,
        lose_place_at: usize,
        silent_end: bool,
        payload_next: bool,
        done: bool,
        die_at: usize,
    }

    impl BootRom {
        fn new() -> Self {
            let mut rom = BootRom {
                got: vec![], out: VecDeque::new(), want: 16, incoming: vec![], acked: false, pieces: 0,
                bad: vec![], lose_place_at: 0, silent_end: false, payload_next: false, done: false, die_at: usize::MAX,
            };
            rom.out.extend([0xaa, 0x41, 0x50, 0xbe, 0xaf]);
            for _ in 0..300 {
                rom.ask(16);
            }
            rom
        }
        fn ask(&mut self, len: u16) {
            self.out.push_back(0xa5);
            self.out.extend(len.to_le_bytes());
            self.out.extend((!len).to_le_bytes());
            self.acked = false;
        }
        fn piece(&mut self) {
            let piece = std::mem::take(&mut self.incoming);
            self.pieces += 1;
            if self.pieces == self.die_at {
                return;
            }
            if self.bad.contains(&self.pieces) {
                return self.ask(self.want as u16 | 1);
            }
            if self.pieces == self.lose_place_at {
                assert!(!self.payload_next);
                return self.ask(16);
            }
            self.got.extend_from_slice(&piece);
            let was_payload = std::mem::replace(&mut self.payload_next, false);
            self.want = 16;
            if !was_payload {
                let len = word(&piece[8..]) as usize;
                if word(&piece) == 4 {
                    self.done = true;
                    if !self.silent_end {
                        self.ask(0);
                    }
                    return;
                }
                self.payload_next = len > 0;
                self.want = if len > 0 { len } else { 16 };
            }
            self.ask(self.want as u16);
        }
    }

    impl Uart for BootRom {
        fn mode(&mut self, _: u32, _: bool) -> io::Result<()> {
            Ok(())
        }
        fn read(&mut self, buf: &mut [u8], timeout_ms: u64) -> io::Result<usize> {
            if self.out.is_empty() {
                std::thread::sleep(Duration::from_millis(timeout_ms));
            }
            // In dribs, as from a real port.
            let n = self.out.len().min(buf.len()).min(3);
            buf[..n].iter_mut().for_each(|b| *b = self.out.pop_front().unwrap());
            Ok(n)
        }
        fn write(&mut self, data: &[u8]) -> io::Result<()> {
            for &b in data {
                if !self.acked {
                    assert_eq!(b, 0x5a, "data without an ACK");
                    self.acked = true;
                } else {
                    assert!(!self.done);
                    self.incoming.push(b);
                    if self.incoming.len() == self.want {
                        self.piece();
                    }
                }
            }
            Ok(())
        }
        fn discard_input(&mut self) {
            unreachable!("this chip asks only once");
        }
    }

    #[test]
    fn serial_load_with_errors() {
        let data = image_bytes(&[2048, 16, 300, 2048]);
        let image = Image::parse(data.clone()).unwrap();
        for silent_end in [false, true] {
            let mut rom = BootRom { bad: vec![2, 3, 9], lose_place_at: 7, silent_end, ..BootRom::new() };
            let mut seen = 0;
            let stats = load_uart(&mut rom, &image, &mut |n| seen = n).unwrap();
            assert!(rom.done);
            assert_eq!(rom.got, data);
            assert_eq!((stats.bytes, seen, stats.resent, stats.odd_lengths), (data.len(), data.len(), 4, 0));
        }
        let mut rom = BootRom { die_at: 3, ..BootRom::new() };
        assert!(load_uart(&mut rom, &image, &mut |_| ()).unwrap_err().starts_with("silent at 2080"));
        let mut rom = BootRom { bad: (1..100).collect(), ..BootRom::new() };
        assert!(load_uart(&mut rom, &image, &mut |_| ()).unwrap_err().starts_with("too many errors"));
    }
}
