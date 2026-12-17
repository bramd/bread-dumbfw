// SPDX-License-Identifier: MIT
//! The BI 40X's WiFi/Bluetooth chip, a Marvell/NXP 88W8997: its serial port, its SDIO
//! side (through /dev/radio, device/radio/radio.c), and loading firmware over either.
//!
//! A firmware image is a row of blocks: a 16-byte header (command, address, payload
//! length, checksum; little-endian) and the payload. The last block has command 4. The
//! chip's boot loader asks for the pieces by length, and for the same piece again when
//! the checksum is wrong.

use crate::sys::{ioc, ioctl};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::time::{Duration, Instant};

/// Bluetooth's serial port, and the speeds of the chip's boot loader and of Bluetooth.
pub const PORT: &str = "/dev/ttyS1";
pub const SLOW: u32 = 115200;
pub const FAST: u32 = 3000000;

const HEADER: usize = 16;
const CMD_LAST: u32 = 4;
/// Opens the images that hold WiFi and Bluetooth together; its length field is not a payload.
const CMD_COMBINED: u32 = 7;

fn word(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(data[at..at + 4].try_into().unwrap())
}

/// A checked firmware image, with the offsets where its headers and payloads start.
pub struct Image {
    data: Vec<u8>,
    starts: Vec<usize>,
}

impl Image {
    pub fn parse(data: Vec<u8>) -> Result<Image, String> {
        let mut starts = Vec::new();
        let mut at = 0;
        let mut command = 0;
        while at < data.len() {
            if data.len() - at < HEADER {
                return Err(format!("cut off in the header at {at}"));
            }
            command = word(&data, at);
            let payload = if command == CMD_COMBINED { 0 } else { word(&data, at + 8) as usize };
            if command == 0 || command > 0xff || payload > data.len() - at - HEADER {
                return Err(format!("no firmware block at {at}"));
            }
            starts.push(at);
            at += HEADER;
            if payload > 0 {
                starts.push(at);
                at += payload;
            }
        }
        if command != CMD_LAST {
            return Err("no closing block".into());
        }
        Ok(Image { data, starts })
    }

    pub fn size(&self) -> usize {
        self.data.len()
    }

    /// The length of the header or payload from `at` on.
    fn piece(&self, at: usize) -> usize {
        let next = self.starts.partition_point(|&s| s <= at);
        self.starts.get(next).copied().unwrap_or(self.data.len()) - at
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct Loaded {
    pub bytes: usize,
    pub pieces: usize,
    /// Pieces sent again: the chip reported a wrong checksum or lost its place.
    pub resent: usize,
    /// Requests for another length than the image's own layout.
    pub odd_lengths: usize,
    pub restarts: usize,
    /// SDIO only. Waiting until the chip takes data and says how much, sending it, and
    /// waiting for the firmware to start.
    pub waited: Duration,
    pub sent: Duration,
    pub started: Duration,
}

const MAX_RESENT: usize = 50;
const MAX_LOAD: Duration = Duration::from_secs(60);

// ---- Serial port ----

pub trait Uart {
    fn mode(&mut self, baud: u32, flow: bool) -> io::Result<()>;
    /// Up to `buf.len()` bytes; 0 when nothing came within `timeout_ms`.
    fn read(&mut self, buf: &mut [u8], timeout_ms: u64) -> io::Result<usize>;
    /// Returns once the bytes have left the port.
    fn write(&mut self, data: &[u8]) -> io::Result<()>;
    fn discard_input(&mut self);
}

pub struct Tty(File);

/// The kernel's struct termios. glibc's calls to set a speed have versioned symbols that
/// a static build can't link.
#[repr(C)]
#[derive(Default)]
struct Termios {
    iflag: u32,
    oflag: u32,
    cflag: u32,
    lflag: u32,
    line: u8,
    cc: [u8; 19],
}

/// uart_icount in linux/serial.h, in part: what the serial driver counted so far.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LineCounts {
    pub received: i32,
    pub sent: i32,
    pub frame: i32,
    pub overrun: i32,
    pub breaks: i32,
    pub lost: i32,
}

impl Tty {
    pub fn open(path: &str) -> io::Result<Tty> {
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
            .open(path)?;
        let mut tty = Tty(f);
        tty.mode(115200, false)?;
        Ok(tty)
    }

    pub fn file(&self) -> &File {
        &self.0
    }

    /// Whether the chip lets us send (CTS).
    pub fn cts(&self) -> Option<bool> {
        let mut lines: libc::c_int = 0;
        ioctl(&self.0, libc::TIOCMGET as u32, &mut lines).ok()?;
        Some(lines & libc::TIOCM_CTS != 0)
    }

    pub fn counts(&self) -> Option<LineCounts> {
        const TIOCGICOUNT: u32 = 0x545d;
        // cts dsr rng dcd rx tx frame overrun parity brk buf_overrun reserved[9]
        let mut c = [0i32; 20];
        ioctl(&self.0, TIOCGICOUNT, &mut c).ok()?;
        Some(LineCounts { received: c[4], sent: c[5], frame: c[6], overrun: c[7], breaks: c[9], lost: c[10] })
    }

    fn wait(&self, events: i16, timeout: Duration) -> io::Result<bool> {
        let mut p = libc::pollfd { fd: self.0.as_raw_fd(), events, revents: 0 };
        // Rounded up, so a wait never turns into a busy loop.
        let ms = timeout.as_micros().div_ceil(1000) as libc::c_int;
        match unsafe { libc::poll(&mut p, 1, ms) } {
            n if n >= 0 => Ok(n > 0),
            _ => match io::Error::last_os_error() {
                e if e.kind() == io::ErrorKind::Interrupted => Ok(false),
                e => Err(e),
            },
        }
    }

    fn unsent(&self) -> i32 {
        let mut n: libc::c_int = 0;
        let _ = ioctl(&self.0, libc::TIOCOUTQ as u32, &mut n);
        n
    }

    fn held_off(&self) -> io::Error {
        unsafe { libc::tcflush(self.0.as_raw_fd(), libc::TCOFLUSH) };
        io::Error::new(io::ErrorKind::TimedOut, "the chip does not let us send (CTS)")
    }
}

impl Uart for Tty {
    fn mode(&mut self, baud: u32, flow: bool) -> io::Result<()> {
        let speed = match baud {
            SLOW => libc::B115200,
            FAST => libc::B3000000,
            _ => return Err(io::ErrorKind::InvalidInput.into()),
        };
        // Raw: no input, output or local flags. Reads return what there is.
        let mut t = Termios { cflag: speed | libc::CS8 | libc::CREAD | libc::CLOCAL, ..Default::default() };
        if flow {
            t.cflag |= libc::CRTSCTS;
        }
        t.cc[libc::VMIN] = 1;
        ioctl(&self.0, libc::TCSETS as u32, &mut t)
    }

    fn read(&mut self, buf: &mut [u8], timeout_ms: u64) -> io::Result<usize> {
        if !self.wait(libc::POLLIN, Duration::from_millis(timeout_ms))? {
            return Ok(0);
        }
        match (&self.0).read(buf) {
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => Ok(0),
            r => r,
        }
    }

    /// Never waits for a chip that holds us off for good: both the write and the
    /// draining have a deadline.
    fn write(&mut self, mut data: &[u8]) -> io::Result<()> {
        let end = Instant::now() + Duration::from_secs(3);
        while !data.is_empty() {
            match (&self.0).write(data) {
                Ok(n) => data = &data[n..],
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {
                    self.wait(libc::POLLOUT, Duration::from_millis(50))?;
                }
                Err(e) => return Err(e),
            }
            if Instant::now() > end && !data.is_empty() {
                return Err(self.held_off());
            }
        }
        while self.unsent() > 0 {
            if Instant::now() > end {
                return Err(self.held_off());
            }
            std::thread::sleep(Duration::from_micros(200));
        }
        // Only the last byte or two are left, so this returns at once.
        unsafe { libc::tcdrain(self.0.as_raw_fd()) };
        Ok(())
    }

    fn discard_input(&mut self) {
        unsafe { libc::tcflush(self.0.as_raw_fd(), libc::TCIFLUSH) };
    }
}

// ---- Boot loader on the serial port ----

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
        uart.write(&image.data[range.clone()]).map_err(|e| format!("write at {next}: {e}"))?;
        stats.pieces += 1;
        next = range.end;
        last = range;
        progress(next);
    }
    stats.bytes = next;
    Ok(stats)
}

// ---- SDIO ----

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
    const HOST: &str = "f8000000.mmc";
    const DRIVER: &str = "/sys/bus/platform/drivers/atmel_mci";
    if std::path::Path::new(&format!("{DRIVER}/{HOST}")).exists() == on {
        return Ok(());
    }
    crate::write_file(&format!("{DRIVER}/{}", if on { "bind" } else { "unbind" }), HOST)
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

const DATA_PORT: u32 = 0x10000;
/// Commands and their answers, once the firmware runs (Laird's lrdmwl driver, sdio.c).
const CMD_PORT: u32 = DATA_PORT | 0x8000;
const CMD_ANSWERED: u8 = 0x40;
/// lrdmwl's host_int_enable: data and command port, both ways.
const INT_ALL: u8 = 0xc3;
const TYPE_CMD: u16 = 1;
const TYPE_EVENT: u16 = 3;
const CMD_DEEPSLEEP: u16 = 0x1209;
const CMD_ANSWER: u16 = 0x8000;
const FIRMWARE_READY: u16 = 0xfedc;
/// Events read before a command's answer, at most.
const EVENTS_MAX: usize = 8;
const MAX_WANTED: usize = 2312;

/// Polls until `check` gives a value. The kernel's tick makes every sleep 10 ms or more,
/// and the chip is ready far sooner, so this only sleeps once the chip is slow.
fn poll<T>(what: &str, limit: Duration, mut check: impl FnMut() -> io::Result<Option<T>>) -> Result<T, String> {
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

pub fn firmware_status(sdio: &mut dyn Sdio) -> io::Result<u16> {
    Ok(u16::from_le_bytes([sdio.read(reg::FW_STATUS_0)?, sdio.read(reg::FW_STATUS_1)?]))
}

/// Loads an image through the SDIO boot loader and waits until it runs.
pub fn load_sdio(sdio: &mut dyn Sdio, image: &Image, progress: &mut dyn FnMut(usize)) -> Result<Loaded, String> {
    let begin = Instant::now();
    if firmware_status(sdio).map_err(|e| format!("firmware status: {e}"))? == FIRMWARE_READY {
        return Err("the chip already runs firmware".into());
    }
    // What mwifiex and stock's driver set before loading: one data port, and status bits
    // that clear themselves.
    for (addr, bits) in [
        (reg::CONFIG_2_1, 0x01),
        (reg::CMD_CONFIG_0, 0x04),
        (reg::CMD_CONFIG_1, 0x01),
        (reg::INT_RESET, 0xff),
        (reg::MISC_CONFIG, 0x10),
    ] {
        let set = sdio.read(addr).and_then(|v| sdio.write(addr, v | bits));
        set.map_err(|e| format!("setting register {addr:02x}: {e}"))?;
    }
    let mut stats = Loaded::default();
    let mut next = 0;
    let mut last = 0..0;
    let second = Duration::from_secs(1);
    // Like mwifiex, no look at the length register after the last block: the firmware
    // that starts then may use it for something else.
    while next < image.size() {
        let at = format!("at {next} of {}", image.size());
        if begin.elapsed() > MAX_LOAD {
            return Err(format!("too slow, {at}: {stats:?}"));
        }
        let waiting = Instant::now();
        poll(&format!("ready for data {at}"), second, || {
            Ok((sdio.read(reg::CARD_STATUS)? & 0x09 == 0x09).then_some(()))
        })?;
        let wanted = poll(&format!("length wanted {at}"), second, || {
            let len = u16::from_le_bytes([sdio.read(reg::WANTED_0)?, sdio.read(reg::WANTED_1)?]) as usize;
            Ok((len > 0).then_some(len))
        })?;
        let again = wanted & 1 == 1 && !last.is_empty();
        if wanted > MAX_WANTED {
            return Err(format!("chip wants {wanted} bytes {at}"));
        }
        let range = if again {
            stats.resent += 1;
            if stats.resent > MAX_RESENT {
                return Err(format!("too many errors {at}: {stats:?}"));
            }
            last.clone()
        } else {
            let len = wanted & !1;
            if len != image.piece(next) {
                stats.odd_lengths += 1;
            }
            next..(next + len).min(image.size())
        };
        let mut block = image.data[range.clone()].to_vec();
        block.resize(block.len().next_multiple_of(256), 0);
        stats.waited += waiting.elapsed();
        let sending = Instant::now();
        if let Err(e) = sdio.send(DATA_PORT, &block) {
            let _ = sdio.write(reg::CONFIG, 0x04); // end the broken transfer
            return Err(format!("sending {at}: {e}"));
        }
        stats.sent += sending.elapsed();
        stats.pieces += 1;
        next = range.end;
        last = range;
        progress(next);
    }
    stats.bytes = next;
    let starting = Instant::now();
    let mut status = 0;
    poll("firmware start", Duration::from_secs(10), || {
        status = firmware_status(sdio)?;
        Ok((status == FIRMWARE_READY).then_some(()))
    })
    .map_err(|e| format!("{e}, status {status:04x}, {stats:?}"))?;
    stats.started = starting.elapsed();
    Ok(stats)
}

/// WiFi is never used, but its firmware runs once loaded. This sends it the command
/// Laird's driver sends a second after WiFi falls idle: deep sleep (lrdmwl's
/// HOSTCMD_CMD_DEEPSLEEP). Bluetooth goes on, over the serial port. Gives the firmware's
/// result, 0 when it took the command.
pub fn wifi_deep_sleep(sdio: &mut dyn Sdio) -> Result<u16, String> {
    // The firmware only reports an answer through a status bit the host allows, as
    // lrdmwl does before its first command; taken back afterwards, so nothing is pending.
    sdio.write(reg::INT_MASK, INT_ALL).map_err(|e| format!("mask: {e}"))?;
    let result = wifi_command(sdio, CMD_DEEPSLEEP, &[1]);
    let _ = sdio.write(reg::INT_MASK, 0);
    result
}

/// Sends a command to WiFi's firmware and waits for its answer: the firmware's result.
fn wifi_command(sdio: &mut dyn Sdio, code: u16, body: &[u8]) -> Result<u16, String> {
    // A status left over from the boot loader: read once, which clears it.
    sdio.read(reg::INT_STATUS).map_err(|e| format!("status: {e}"))?;
    // A 4-byte SDIO header (whole length, type), then the command: code, length, sequence
    // number, MAC id, result, and its one byte, 1 = enter.
    let mut block = vec![0u8; 256];
    block[0..2].copy_from_slice(&256u16.to_le_bytes());
    block[2..4].copy_from_slice(&TYPE_CMD.to_le_bytes());
    block[4..6].copy_from_slice(&code.to_le_bytes());
    block[6..8].copy_from_slice(&(8 + body.len() as u16).to_le_bytes());
    block[8] = 1;
    block[12..12 + body.len()].copy_from_slice(body);
    sdio.send(CMD_PORT, &block).map_err(|e| format!("sending: {e}"))?;
    let begin = Instant::now();
    let mut events = 0;
    loop {
        // The length too: an answer whose status bit was missed still has one.
        let mut seen = 0u8;
        let waited = poll("answer", Duration::from_secs(2).saturating_sub(begin.elapsed()), || {
            let status = sdio.read(reg::INT_STATUS)?;
            let len = u16::from_le_bytes([sdio.read(reg::CMD_LEN_0)?, sdio.read(reg::CMD_LEN_1)?]) as usize;
            seen |= status;
            Ok((status & CMD_ANSWERED != 0 || len > 0).then_some(len))
        });
        let len = waited.map_err(|e| {
            let card = sdio.read(reg::CARD_STATUS).map_or("?".into(), |c| format!("{c:02x}"));
            format!("{e}; status bits seen {seen:02x}, card {card}, firmware {:04x?}", firmware_status(sdio).ok())
        })?;
        if !(12..=4096).contains(&len) {
            return Err(format!("answer of {len} bytes"));
        }
        let mut answer = vec![0u8; len.next_multiple_of(256)];
        sdio.recv(CMD_PORT, &mut answer).map_err(|e| format!("reading the answer: {e}"))?;
        let word = |at: usize| u16::from_le_bytes([answer[at], answer[at + 1]]);
        match (word(2), word(4)) {
            (TYPE_CMD, answered) if answered == code | CMD_ANSWER => return Ok(word(10)),
            // An event the firmware had waiting; the answer comes after it. Not forever:
            // the same event read again and again would keep Bluetooth from starting.
            (TYPE_EVENT, _) if events < EVENTS_MAX && begin.elapsed() < Duration::from_secs(2) => events += 1,
            (TYPE_EVENT, _) => return Err(format!("only events, {} of them", events + 1)),
            (kind, code) => return Err(format!("unexpected answer: type {kind}, code {code:04x}")),
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::collections::VecDeque;

    pub fn image_bytes(payloads: &[usize], combined: bool) -> Vec<u8> {
        let mut v = Vec::new();
        let mut block = |cmd: u32, len: u32, payload: usize| {
            for w in [cmd, 0x1000, len, 0] {
                v.extend_from_slice(&w.to_le_bytes());
            }
            v.extend((0..payload).map(|i| (i * 7) as u8));
        };
        if combined {
            block(7, 3, 0);
        }
        for &p in payloads {
            block(1, p as u32, p);
        }
        block(4, 0, 0);
        v
    }

    #[test]
    fn image_layout_is_checked() {
        let good = image_bytes(&[2048, 100], true);
        let image = Image::parse(good.clone()).unwrap();
        assert_eq!(image.starts, [0, 16, 32, 2080, 2096, 2196]);
        assert_eq!([image.piece(0), image.piece(16), image.piece(32), image.piece(2196)], [16, 16, 2048, 16]);
        assert!(Image::parse(good[..good.len() - 1].to_vec()).is_err());
        assert!(Image::parse(good[..good.len() - 16].to_vec()).is_err());
        assert!(Image::parse(Vec::new()).is_err());
        assert!(Image::parse(b"<html>this is not firmware</html>".to_vec()).is_err());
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
                let len = word(&piece, 8) as usize;
                if word(&piece, 0) == 4 {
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
        let data = image_bytes(&[2048, 16, 300, 2048], false);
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

    /// The SDIO boot loader.
    #[derive(Default)]
    struct SdioRom {
        regs: std::collections::HashMap<u32, u8>,
        got: Vec<u8>,
        image: Vec<u8>,
        bad: Vec<usize>,
        erred: bool,
        sends: usize,
        never_ready: bool,
        wanted: Vec<usize>,
        /// Answers waiting on the command port.
        answers: Vec<Vec<u8>>,
        commands: Vec<Vec<u8>>,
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

    fn answer(kind: u16, code: u16, result: u16) -> Vec<u8> {
        let mut a = vec![0u8; 13];
        a[2..4].copy_from_slice(&kind.to_le_bytes());
        a[4..6].copy_from_slice(&code.to_le_bytes());
        a[10..12].copy_from_slice(&result.to_le_bytes());
        a
    }

    #[test]
    fn wifi_deep_sleep_after_an_event() {
        let mut chip = SdioRom { answers: vec![answer(TYPE_EVENT, 5, 0), answer(TYPE_CMD, 0x9209, 0)], ..Default::default() };
        assert_eq!(wifi_deep_sleep(&mut chip), Ok(0));
        let c = &chip.commands[0];
        assert_eq!((c.len(), &c[..13]), (256, &[0, 1, 1, 0, 0x09, 0x12, 9, 0, 1, 0, 0, 0, 1][..]));
        let mut chip = SdioRom { answers: vec![answer(TYPE_CMD, 0x9209, 2)], ..Default::default() };
        assert_eq!(wifi_deep_sleep(&mut chip), Ok(2));
        let mut silent = SdioRom::default();
        assert!(wifi_deep_sleep(&mut silent).unwrap_err().starts_with("answer: timeout; status bits seen 00"));
        // The mask is given for the command and taken back after.
        assert_eq!(silent.regs[&reg::INT_MASK], 0);
        // A firmware that only sends events doesn't keep Bluetooth waiting.
        let mut chatty = SdioRom { answers: vec![answer(TYPE_EVENT, 5, 0); EVENTS_MAX + 2], ..Default::default() };
        assert_eq!(wifi_deep_sleep(&mut chatty), Err(format!("only events, {} of them", EVENTS_MAX + 1)));
        assert_eq!(chatty.regs[&reg::INT_MASK], 0);
    }

    #[test]
    fn sdio_load_with_errors() {
        let data = image_bytes(&[2048, 300], true);
        let image = Image::parse(data.clone()).unwrap();
        let rom = || SdioRom { image: data.clone(), wanted: vec![16, 16, 2048, 16, 300, 16], ..Default::default() };
        let mut chip = SdioRom { bad: vec![1, 4, 5], ..rom() };
        let stats = load_sdio(&mut chip, &image, &mut |_| ()).unwrap();
        assert_eq!(chip.got, data);
        assert_eq!((stats.bytes, stats.resent, stats.pieces, stats.odd_lengths), (data.len(), 3, 9, 0));
        assert_eq!(chip.regs[&reg::MISC_CONFIG], 0x10);
        // Loaders that take a header and its payload in one go work too.
        let mut chip = SdioRom { wanted: vec![16, 2064, 316, 16], ..rom() };
        assert_eq!(load_sdio(&mut chip, &image, &mut |_| ()).unwrap().odd_lengths, 2);
        assert_eq!(chip.got, data);
        assert_eq!(load_sdio(&mut chip, &image, &mut |_| ()).unwrap_err(), "the chip already runs firmware");
    }

    #[test]
    fn ioctl_numbers_match_the_driver() {
        assert_eq!([RADIO_INFO, RADIO_READ, RADIO_WRITE, RADIO_SEND, RADIO_RECV], [0x8010_7201, 0xc008_7202, 0x4008_7203, 0x4010_7204, 0x4010_7205]);
    }
}
