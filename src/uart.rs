// SPDX-License-Identifier: MIT
//! The serial port of the BI 40X's Bluetooth chip. dumbfw only uses it until the kernel gets it.

use crate::sys::ioctl;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::time::{Duration, Instant};

/// Bluetooth's serial port, and the speeds of the chip's boot loader and of Bluetooth.
pub const PORT: &str = "/dev/ttyS1";
pub const SLOW: u32 = 115200;
pub const FAST: u32 = 3000000;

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

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::FromRawFd;

    /// The other end of a line, and the port itself.
    fn line() -> (File, Tty) {
        let mut name = [0u8; 64];
        // SAFETY: a new descriptor, and a name within its buffer.
        let other = unsafe {
            let fd = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
            assert!(fd >= 0 && libc::grantpt(fd) == 0 && libc::unlockpt(fd) == 0);
            assert_eq!(libc::ptsname_r(fd, name.as_mut_ptr().cast(), name.len()), 0);
            File::from_raw_fd(fd)
        };
        let name = std::ffi::CStr::from_bytes_until_nul(&name).unwrap().to_str().unwrap();
        (other, Tty::open(name).unwrap())
    }

    #[test]
    fn bytes_pass_unchanged_and_silence_gives_none() {
        let (mut other, mut port) = line();
        // These a terminal would change or act on.
        let bytes = [b'\n', b'\r', 3, 4, 0x11, 0x13, 0x7f, 0xff, 0];
        let mut buf = [0; 32];
        assert_eq!(port.read(&mut buf, 10).unwrap(), 0);
        other.write_all(&bytes).unwrap();
        let mut got: Vec<u8> = Vec::new();
        while got.len() < bytes.len() {
            let n = port.read(&mut buf, 5000).unwrap();
            assert!(n > 0);
            got.extend(&buf[..n]);
        }
        assert_eq!(got, bytes);
        std::thread::scope(|s| {
            let sent = s.spawn(|| port.write(&bytes));
            let mut got = [0; 9];
            other.read_exact(&mut got).unwrap();
            assert_eq!(got, bytes);
            sent.join().unwrap().unwrap();
        });
        other.write_all(b"x").unwrap();
        assert!(port.wait(libc::POLLIN, Duration::from_secs(5)).unwrap());
        port.discard_input();
        assert_eq!(port.read(&mut buf, 10).unwrap(), 0);
    }

    #[test]
    fn only_the_two_speeds() {
        let (_other, mut port) = line();
        assert!(port.mode(FAST, true).is_ok() && port.mode(SLOW, false).is_ok());
        assert_eq!(port.mode(9600, false).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }
}
