// SPDX-License-Identifier: MIT
//! The chip's SDIO side, through /dev/radio (device/radio/radio.c).

use crate::sys::{ioc, ioctl};
use std::fs::File;
use std::io;
use std::time::{Duration, Instant};

pub trait Sdio {
    fn read(&mut self, addr: u32) -> io::Result<u8>;
    fn write(&mut self, addr: u32, value: u8) -> io::Result<()>;
    /// Whole 256-byte blocks.
    fn send(&mut self, port: u32, data: &[u8]) -> io::Result<()>;
    /// Whole 256-byte blocks, from the chip.
    fn recv(&mut self, port: u32, data: &mut [u8]) -> io::Result<()>;
}

/// Structs and numbers as in device/radio/radio.c.
#[repr(C)]
#[derive(Debug, Default)]
pub struct RadioInfo {
    pub vendor: u16,
    pub device: u16,
    pub functions: u32,
    pub clock_hz: u32,
    pub bus_width: u32,
}

#[repr(C)]
struct RadioReg {
    addr: u32,
    value: u32,
}

#[repr(C)]
struct RadioBlock {
    addr: u32,
    len: u32,
    data: u64,
}

const RADIO_INFO: u32 = ioc(2, b'r' as u32, 1, size_of::<RadioInfo>());
const RADIO_READ: u32 = ioc(3, b'r' as u32, 2, size_of::<RadioReg>());
const RADIO_WRITE: u32 = ioc(1, b'r' as u32, 3, size_of::<RadioReg>());
const RADIO_SEND: u32 = ioc(1, b'r' as u32, 4, size_of::<RadioBlock>());
const RADIO_RECV: u32 = ioc(1, b'r' as u32, 5, size_of::<RadioBlock>());

/// Attaches or detaches the chip's SDIO controller, so that the kernel looks for the chip
/// again. The eMMC has another one.
pub fn bind_sdio(on: bool) -> io::Result<()> {
    crate::sys::bind("atmel_mci", "f8000000.mmc", on)
}

pub struct Radio(File);

impl Radio {
    pub fn open() -> io::Result<Radio> {
        Ok(Radio(File::open("/dev/radio")?))
    }

    /// Fails while the kernel sees no chip on the bus.
    pub fn info(&self) -> io::Result<RadioInfo> {
        let mut info = RadioInfo::default();
        ioctl(&self.0, RADIO_INFO, &mut info)?;
        Ok(info)
    }

    /// Waits until the kernel has found the chip.
    pub fn wait(&self, limit: Duration) -> Option<RadioInfo> {
        let end = Instant::now() + limit;
        loop {
            match self.info() {
                Ok(info) => return Some(info),
                Err(_) if Instant::now() > end => return None,
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    }
}

impl Sdio for Radio {
    fn read(&mut self, addr: u32) -> io::Result<u8> {
        let mut r = RadioReg { addr, value: 0 };
        ioctl(&self.0, RADIO_READ, &mut r)?;
        Ok(r.value as u8)
    }

    fn write(&mut self, addr: u32, value: u8) -> io::Result<()> {
        ioctl(&self.0, RADIO_WRITE, &mut RadioReg { addr, value: value as u32 })
    }

    fn send(&mut self, port: u32, data: &[u8]) -> io::Result<()> {
        let mut b = RadioBlock { addr: port, len: data.len() as u32, data: data.as_ptr() as usize as u64 };
        ioctl(&self.0, RADIO_SEND, &mut b)
    }

    fn recv(&mut self, port: u32, data: &mut [u8]) -> io::Result<()> {
        let mut b = RadioBlock { addr: port, len: data.len() as u32, data: data.as_mut_ptr() as usize as u64 };
        ioctl(&self.0, RADIO_RECV, &mut b)
    }
}

/// Function 1 registers of the 88W8997, as in Linux's mwifiex driver.
pub mod reg {
    pub const CONFIG: u32 = 0x00;
    pub const INT_RESET: u32 = 0x04;
    /// Which of INT_STATUS's bits the firmware may set.
    pub const INT_MASK: u32 = 0x08;
    /// What the firmware has for the host, cleared by reading (INT_RESET).
    pub const INT_STATUS: u32 = 0x0c;
    /// The length of what waits on the command port.
    pub const CMD_LEN_0: u32 = 0xc0;
    pub const CMD_LEN_1: u32 = 0xc1;
    pub const CARD_STATUS: u32 = 0x5c;
    pub const CMD_CONFIG_0: u32 = 0xc4;
    pub const CMD_CONFIG_1: u32 = 0xc5;
    pub const MISC_CONFIG: u32 = 0xd8;
    pub const CONFIG_2_1: u32 = 0xd9;
    pub const FW_STATUS_0: u32 = 0xe8;
    pub const FW_STATUS_1: u32 = 0xe9;
    /// Bit 0 clear: Bluetooth is wired to the serial port.
    pub const STRAP: u32 = 0xf4;
    pub const WANTED_0: u32 = 0xf8;
    pub const WANTED_1: u32 = 0xf9;
}

pub(super) const DATA_PORT: u32 = 0x10000;
/// Commands and their answers, once the firmware runs (Laird's lrdmwl driver, sdio.c).
pub(super) const CMD_PORT: u32 = DATA_PORT | 0x8000;
/// In INT_STATUS.
pub(super) const CMD_ANSWERED: u8 = 0x40;

/// Polls until `check` gives a value. The kernel's tick makes every sleep 10 ms or more,
/// and the chip is ready far sooner, so this only sleeps once the chip is slow.
pub(super) fn poll<T>(what: &str, limit: Duration, mut check: impl FnMut() -> io::Result<Option<T>>) -> Result<T, String> {
    let begin = Instant::now();
    loop {
        // Looked at before the check, so a slow check still counts once after the deadline.
        let waited = begin.elapsed();
        if let Some(v) = check().map_err(|e| format!("{what}: {e}"))? {
            return Ok(v);
        }
        if waited > limit {
            return Err(format!("{what}: timeout"));
        }
        if waited > Duration::from_millis(5) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

#[cfg(test)]
pub(super) mod testing {
    use super::*;

    /// The SDIO boot loader.
    #[derive(Default)]
    pub struct SdioRom {
        pub regs: std::collections::HashMap<u32, u8>,
        pub got: Vec<u8>,
        pub image: Vec<u8>,
        pub bad: Vec<usize>,
        pub erred: bool,
        pub sends: usize,
        pub never_ready: bool,
        pub wanted: Vec<usize>,
        /// Answers waiting on the command port.
        pub answers: Vec<Vec<u8>>,
        pub commands: Vec<Vec<u8>>,
    }

    impl Sdio for SdioRom {
        fn read(&mut self, addr: u32) -> io::Result<u8> {
            let done = self.got.len() == self.image.len();
            let want = self.wanted.first().map_or(0, |w| *w | self.erred as usize) as u16;
            Ok(match addr {
                reg::CARD_STATUS => 0x09,
                reg::WANTED_0 => want.to_le_bytes()[0],
                reg::WANTED_1 => want.to_le_bytes()[1],
                reg::FW_STATUS_0 if done && !self.never_ready => 0xdc,
                reg::FW_STATUS_1 if done && !self.never_ready => 0xfe,
                reg::INT_STATUS => if self.answers.is_empty() { 0 } else { CMD_ANSWERED },
                reg::CMD_LEN_0 => self.answers.first().map_or(0, |a| a.len() as u8),
                reg::CMD_LEN_1 => self.answers.first().map_or(0, |a| (a.len() >> 8) as u8),
                _ => self.regs.get(&addr).copied().unwrap_or(0),
            })
        }
        fn write(&mut self, addr: u32, value: u8) -> io::Result<()> {
            self.regs.insert(addr, value);
            Ok(())
        }
        fn send(&mut self, port: u32, data: &[u8]) -> io::Result<()> {
            if port == CMD_PORT {
                self.commands.push(data.to_vec());
                return Ok(());
            }
            assert_eq!((port, data.len() % 256), (0x10000, 0));
            self.sends += 1;
            self.erred = self.bad.contains(&self.sends);
            if !self.erred {
                let want = self.wanted.remove(0);
                self.got.extend_from_slice(&data[..want]);
            }
            Ok(())
        }
        fn recv(&mut self, port: u32, data: &mut [u8]) -> io::Result<()> {
            assert_eq!((port, data.len() % 256), (CMD_PORT, 0));
            let a = self.answers.remove(0);
            data[..a.len()].copy_from_slice(&a);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_numbers_match_the_driver() {
        assert_eq!([RADIO_INFO, RADIO_READ, RADIO_WRITE, RADIO_SEND, RADIO_RECV], [0x8010_7201, 0xc008_7202, 0x4008_7203, 0x4010_7204, 0x4010_7205]);
    }

    #[test]
    fn polls_until_a_value_an_error_or_the_deadline() {
        let mut tries = 0;
        let third = poll("it", Duration::from_secs(10), || {
            tries += 1;
            Ok((tries == 3).then_some(tries))
        });
        assert_eq!(third, Ok(3));
        let limit = Duration::from_millis(20);
        assert_eq!(poll::<()>("it", limit, || Ok(None)), Err("it: timeout".into()));
        assert!(poll::<()>("it", limit, || Err(io::ErrorKind::NotFound.into())).unwrap_err().starts_with("it: "));
    }
}
