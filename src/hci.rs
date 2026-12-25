// SPDX-License-Identifier: MIT
//! Bluetooth HCI commands and events straight over a serial port (H4), without the
//! kernel's Bluetooth stack: enough to ask a chip what it is and try its radio.

use crate::radio::Uart;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const COMMAND: u8 = 1;
pub const ACL: u8 = 2;
const EVENT: u8 = 4;
const COMMAND_COMPLETE: u8 = 0x0e;
const COMMAND_STATUS: u8 = 0x0f;

/// Command opcodes, group << 10 | command.
pub mod op {
    pub const INQUIRY: u16 = 0x0401;
    pub const INQUIRY_CANCEL: u16 = 0x0402;
    pub const SET_EVENT_MASK: u16 = 0x0c01;
    pub const RESET: u16 = 0x0c03;
    pub const WRITE_NAME: u16 = 0x0c13;
    pub const READ_NAME: u16 = 0x0c14;
    pub const WRITE_INQUIRY_MODE: u16 = 0x0c45;
    pub const READ_TX_POWER: u16 = 0x0c58;
    pub const READ_LE_HOST: u16 = 0x0c6c;
    pub const WRITE_LE_HOST: u16 = 0x0c6d;
    pub const READ_VERSION: u16 = 0x1001;
    pub const READ_COMMANDS: u16 = 0x1002;
    pub const READ_FEATURES: u16 = 0x1003;
    pub const READ_MORE_FEATURES: u16 = 0x1004;
    pub const READ_BUFFERS: u16 = 0x1005;
    pub const READ_ADDRESS: u16 = 0x1009;
    /// 1: the chip sends all data back.
    pub const WRITE_LOOPBACK: u16 = 0x1802;
    pub const LE_SET_EVENT_MASK: u16 = 0x2001;
    pub const LE_READ_BUFFERS: u16 = 0x2002;
    pub const LE_READ_FEATURES: u16 = 0x2003;
    pub const LE_READ_TX_POWER: u16 = 0x2007;
    pub const LE_SCAN_PARAMS: u16 = 0x200b;
    pub const LE_SCAN_ENABLE: u16 = 0x200c;
    pub const LE_READ_STATES: u16 = 0x201c;
    pub const LE_READ_MAX_DATA: u16 = 0x202f;
    /// Marvell/NXP: the serial speed, as 32 bits. Answered at the old speed.
    pub const NXP_SET_SPEED: u16 = 0xfc09;
    /// Marvell/NXP: the firmware revision.
    pub const NXP_FIRMWARE: u16 = 0xfc0f;
}

#[derive(Debug, PartialEq)]
pub enum Packet {
    Event(u8, Vec<u8>),
    Data(Vec<u8>),
}

/// Takes the first whole packet out of `buf`. Counts bytes that start none.
fn take_packet(buf: &mut Vec<u8>, skipped: &mut usize) -> Option<Packet> {
    let start = buf.iter().position(|&b| b == EVENT || b == ACL).unwrap_or(buf.len());
    *skipped += start;
    buf.drain(..start);
    let (header, len) = match *buf.first()? {
        EVENT => (3, *buf.get(2)? as usize),
        _ => (5, u16::from_le_bytes([*buf.get(3)?, *buf.get(4)?]) as usize),
    };
    if buf.len() < header + len {
        return None;
    }
    let body = buf[header..header + len].to_vec();
    let packet = if buf[0] == EVENT { Packet::Event(buf[1], body) } else { Packet::Data(body) };
    buf.drain(..header + len);
    Some(packet)
}

pub struct Hci<'a> {
    pub uart: &'a mut dyn Uart,
    buf: Vec<u8>,
    events: VecDeque<(u8, Vec<u8>)>,
    /// Bytes outside any packet: noise, or a wrong speed.
    pub skipped: usize,
    pub data: VecDeque<Vec<u8>>,
}

impl<'a> Hci<'a> {
    pub fn new(uart: &'a mut dyn Uart) -> Self {
        uart.discard_input();
        Hci { uart, buf: Vec::new(), events: VecDeque::new(), skipped: 0, data: VecDeque::new() }
    }

    pub fn read_packet(&mut self, end: Instant) -> Result<Option<Packet>, String> {
        loop {
            if let Some(packet) = take_packet(&mut self.buf, &mut self.skipped) {
                return Ok(Some(packet));
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            let mut part = [0u8; 2048];
            let n = self.uart.read(&mut part, left.as_millis() as u64 + 1).map_err(|e| format!("read: {e}"))?;
            self.buf.extend_from_slice(&part[..n]);
        }
    }

    fn read_event(&mut self, end: Instant) -> Result<Option<(u8, Vec<u8>)>, String> {
        while let Some(packet) = self.read_packet(end)? {
            match packet {
                Packet::Event(code, data) => return Ok(Some((code, data))),
                Packet::Data(data) => self.data.push_back(data),
            }
        }
        Ok(None)
    }

    /// The next event that does not answer a command.
    pub fn event(&mut self, timeout: Duration) -> Result<Option<(u8, Vec<u8>)>, String> {
        match self.events.pop_front() {
            Some(e) => Ok(Some(e)),
            None => self.read_event(Instant::now() + timeout),
        }
    }

    /// Sends a command and returns its answer without the status byte. A command the
    /// chip only confirms (Command Status) gives an empty answer.
    pub fn command_within(&mut self, opcode: u16, params: &[u8], timeout: Duration) -> Result<Vec<u8>, String> {
        let mut packet = vec![COMMAND];
        packet.extend(opcode.to_le_bytes());
        packet.push(params.len() as u8);
        packet.extend_from_slice(params);
        self.uart.write(&packet).map_err(|e| format!("write: {e}"))?;
        let end = Instant::now() + timeout;
        while let Some((code, data)) = self.read_event(end)? {
            let (status, rest) = match code {
                COMMAND_COMPLETE if data.len() >= 4 && data[1..3] == opcode.to_le_bytes() => (data[3], &data[4..]),
                COMMAND_STATUS if data.len() >= 4 && data[2..4] == opcode.to_le_bytes() => (data[0], &data[4..]),
                // Late answers to an earlier command.
                COMMAND_COMPLETE | COMMAND_STATUS => continue,
                _ => {
                    self.events.push_back((code, data));
                    continue;
                }
            };
            return if status == 0 { Ok(rest.to_vec()) } else { Err(format!("status {status:02x}")) };
        }
        Err("no answer".into())
    }

    pub fn command(&mut self, opcode: u16, params: &[u8]) -> Result<Vec<u8>, String> {
        self.command_within(opcode, params, Duration::from_secs(2))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io;

    /// Answers each command with the next canned bytes.
    pub struct Canned {
        answers: VecDeque<Vec<u8>>,
        out: VecDeque<u8>,
        pub sent: Vec<Vec<u8>>,
    }

    impl Canned {
        pub fn new<const N: usize>(answers: [Vec<u8>; N]) -> Self {
            Canned { answers: answers.into(), out: VecDeque::new(), sent: vec![] }
        }
    }

    impl Uart for Canned {
        fn mode(&mut self, _: u32, _: bool) -> io::Result<()> {
            Ok(())
        }
        fn read(&mut self, buf: &mut [u8], timeout_ms: u64) -> io::Result<usize> {
            if self.out.is_empty() {
                std::thread::sleep(Duration::from_millis(timeout_ms));
            }
            let n = self.out.len().min(buf.len()).min(4);
            buf[..n].iter_mut().for_each(|b| *b = self.out.pop_front().unwrap());
            Ok(n)
        }
        fn write(&mut self, data: &[u8]) -> io::Result<()> {
            self.sent.push(data.to_vec());
            self.out.extend(self.answers.pop_front().unwrap_or_default());
            Ok(())
        }
        fn discard_input(&mut self) {
            self.out.clear();
        }
    }

    #[test]
    fn commands_and_events() {
        let answers = [
            // Noise, an unrelated event, a late answer, then the answer itself.
            vec![0, 0xff, 4, 0x10, 1, 0x42, 4, 0x0e, 4, 1, 0x03, 0x0c, 0, 4, 0x0e, 6, 1, 0x01, 0x10, 0, 9, 8],
            vec![4, 0x0f, 4, 0, 1, 0x01, 0x04],
            vec![2, 1, 0, 2, 0, 7, 7, 4, 0x0e, 4, 1, 0x0f, 0xfc, 0x01],
        ];
        let mut port = Canned::new(answers);
        let mut hci = Hci::new(&mut port);
        assert_eq!(hci.command(op::READ_VERSION, &[]).unwrap(), [9, 8]);
        assert_eq!(hci.skipped, 2);
        assert_eq!(hci.command(op::INQUIRY, &[1, 2, 3]).unwrap(), []);
        assert_eq!(hci.command(op::NXP_FIRMWARE, &[]).unwrap_err(), "status 01");
        assert_eq!(hci.data, [[7, 7]]);
        let short = Duration::from_millis(20);
        assert_eq!(hci.command_within(op::RESET, &[], short).unwrap_err(), "no answer");
        assert_eq!(hci.event(short).unwrap(), Some((0x10, vec![0x42])));
        assert_eq!(hci.event(short).unwrap(), None);
        assert_eq!(port.sent[1], [1, 0x01, 0x04, 3, 1, 2, 3]);
    }
}
