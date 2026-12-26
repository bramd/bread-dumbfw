// SPDX-License-Identifier: MIT
//! Kernel interfaces the libc crate doesn't give in the layout we need. The
//! structs are our own: on armhf, glibc's time_t is 64-bit, but the kernel's
//! input_event keeps 32-bit fields.

use std::ffi::CString;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;

/// The kernel's error, if a call gave one.
pub(crate) fn check(result: libc::c_int) -> io::Result<libc::c_int> {
    if result < 0 { Err(io::Error::last_os_error()) } else { Ok(result) }
}

pub fn mount(src: &str, target: &str, fstype: &str, flags: libc::c_ulong, data: &str) -> io::Result<()> {
    let c = |s: &str| CString::new(s).unwrap();
    let (src, target, fstype, data) = (c(src), c(target), c(fstype), c(data));
    check(unsafe { libc::mount(src.as_ptr(), target.as_ptr(), fstype.as_ptr(), flags, data.as_ptr().cast()) }).map(drop)
}

pub fn unmount(target: &str) -> io::Result<()> {
    let target = CString::new(target).unwrap();
    check(unsafe { libc::umount(target.as_ptr()) }).map(drop)
}

pub fn sync() {
    unsafe { libc::sync() };
}

pub fn reboot() {
    unsafe { libc::reboot(libc::RB_AUTOBOOT) };
}

pub fn kernel_log() -> Option<Vec<u8>> {
    const SYSLOG_ACTION_READ_ALL: libc::c_int = 3;
    const SYSLOG_ACTION_SIZE_BUFFER: libc::c_int = 10;
    let size = unsafe { libc::klogctl(SYSLOG_ACTION_SIZE_BUFFER, std::ptr::null_mut(), 0) };
    if size <= 0 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    let n = unsafe { libc::klogctl(SYSLOG_ACTION_READ_ALL, buf.as_mut_ptr().cast(), size) };
    (n > 0).then(|| {
        buf.truncate(n as usize);
        buf
    })
}

/// read(2) and write(2) as single syscalls, also for 0 bytes: FunctionFS uses a
/// zero-length transfer on ep0 to acknowledge or stall a control request.
pub fn raw_read(f: &File, buf: &mut [u8]) -> io::Result<usize> {
    let n = unsafe { libc::read(f.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
    if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n as usize) }
}

pub fn raw_write(f: &File, buf: &[u8]) -> io::Result<usize> {
    let n = unsafe { libc::write(f.as_raw_fd(), buf.as_ptr().cast(), buf.len()) };
    if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n as usize) }
}

/// To wake a thread that polls: its end to read, and the end to write to. Neither ever blocks.
/// Not an eventfd: the reader's kernel is built without.
pub fn wake_pipe() -> io::Result<(File, File)> {
    let mut fds = [0; 2];
    check(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) })?;
    let [read, write] = fds.map(|fd| unsafe { File::from_raw_fd(fd) });
    Ok((read, write))
}

pub(crate) fn ioctl<T>(f: &File, request: u32, arg: *mut T) -> io::Result<()> {
    check(unsafe { libc::ioctl(f.as_raw_fd(), request as _, arg) }).map(drop)
}

/// _IOC from the kernel's asm-generic/ioctl.h.
pub(crate) const fn ioc(dir: u32, kind: u32, nr: u32, size: usize) -> u32 {
    (dir << 30) | ((size as u32) << 16) | (kind << 8) | nr
}

const WDIOC_SETTIMEOUT: u32 = ioc(3, b'W' as u32, 6, 4);

const BLKROSET: u32 = ioc(0, 0x12, 93, 0);

/// Makes the kernel refuse writes to a block device, or allow them again.
pub(crate) fn set_block_read_only(dev: &str, on: bool) -> io::Result<()> {
    let mut on = on as libc::c_int;
    ioctl(&File::open(dev)?, BLKROSET, &mut on)
}

/// Opens /dev/watchdog with a 30 s timeout where the driver allows it (softdog's
/// default is 60 s). Every write then restarts the countdown.
pub fn open_watchdog() -> Option<File> {
    let f = std::fs::OpenOptions::new().write(true).open("/dev/watchdog").ok()?;
    let mut timeout: libc::c_int = 30;
    let _ = ioctl(&f, WDIOC_SETTIMEOUT, &mut timeout);
    Some(f)
}

/// Cuts power through the shutdown controller, as the bootloader's `shutdowncmd` does.
/// Leaves SHDW_MR, which the power button wakes through, as it is. Returns only on failure.
pub fn power_off() -> io::Error {
    sync();
    let p = match map_page(0xfffff000) {
        Ok(p) => p,
        Err(e) => return e,
    };
    unsafe { p.add(0xe10 / 4).write_volatile(0xa500_0001) }; // SHDW_CR: key, SHDW
    crate::msleep(1000);
    io::Error::new(io::ErrorKind::TimedOut, "still running 1 s after SHDW_CR")
}

/// Has the DDR controller put the RAM in power-down after 64 clocks (0.5 us) without use.
/// Lasts until a restart.
pub fn let_ram_sleep() -> io::Result<()> {
    let p = map_page(0xffffe000)?;
    unsafe {
        let lpr = p.add(0xa1c / 4);
        lpr.write_volatile(lpr.read_volatile() & !0x3003 | 0x1002); // TIMEOUT 1, LPCB 2
        libc::munmap(p.cast(), 4096);
    }
    Ok(())
}

/// Maps one page of physical memory.
pub fn map_page(page: u32) -> io::Result<*mut u32> {
    let mem = std::fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_SYNC).open("/dev/mem")?;
    let p = unsafe { libc::mmap(std::ptr::null_mut(), 4096, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, mem.as_raw_fd(), page as libc::off_t) };
    if p == libc::MAP_FAILED { Err(io::Error::last_os_error()) } else { Ok(p.cast()) }
}

// Input events.
pub const EV_SYN: u16 = 0;
pub const EV_KEY: u16 = 1;
pub const EV_MSC: u16 = 4;
pub const SYN_DROPPED: u16 = 3;
pub const MSC_SCAN: u16 = 4;
pub const KEY_VOLUMEDOWN: u16 = 114;
pub const KEY_VOLUMEUP: u16 = 115;
pub const KEY_POWER: u16 = 116;
pub const KEY_PROG2: u16 = 149;
pub const KEY_CONNECT: u16 = 218;
pub const KEY_BATTERY: u16 = 236;
pub const KEY_OK: u16 = 0x160;
pub const KEY_BRL_DOT8: u16 = 0x1f8;
const EVIOCGKEY: u32 = ioc(2, b'E' as u32, 0x18, 96);
const EVIOCSCLOCKID: u32 = ioc(1, b'E' as u32, 0xa0, 4);
/// Kernel struct input_event on 32-bit ARM: sec, usec, type, code, value.
pub(crate) const INPUT_EVENT_SIZE: usize = 16;

#[derive(Clone, Copy, Debug)]
pub struct InputEvent {
    /// When it happened, on the clock of `now()`.
    pub time: f64,
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

impl InputEvent {
    pub(crate) fn from_bytes(b: &[u8]) -> Self {
        let word = |i: usize| u32::from_ne_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]) as f64;
        InputEvent {
            time: word(0) + word(4) / 1e6,
            kind: u16::from_ne_bytes([b[8], b[9]]),
            code: u16::from_ne_bytes([b[10], b[11]]),
            value: i32::from_ne_bytes([b[12], b[13], b[14], b[15]]),
        }
    }
}

/// Event times on the clock of `now()`, instead of the wall clock.
pub(crate) fn use_boot_time(input: &File) -> io::Result<()> {
    let mut clock: libc::c_int = libc::CLOCK_BOOTTIME;
    ioctl(input, EVIOCSCLOCKID, &mut clock)
}

/// Whether a key of an input device is down now. Drops the key events waiting in `input`, so
/// not for a file whose events are read.
pub(crate) fn key_down(input: &File, code: u16) -> Option<bool> {
    let mut keys = [0u8; 96]; // KEY_CNT bits
    ioctl(input, EVIOCGKEY, &mut keys).ok()?;
    Some(is_bit_set(&keys, code))
}

/// The kernel's bits are in 32-bit words, little-endian here, so also in bytes.
fn is_bit_set(bits: &[u8], n: u16) -> bool {
    bits[n as usize / 8] & (1 << (n % 8)) != 0
}

pub fn key_name(code: u16) -> String {
    match code {
        KEY_POWER => "power".into(),
        KEY_VOLUMEUP => "volume up".into(),
        KEY_VOLUMEDOWN => "volume down".into(),
        KEY_OK => "home".into(), // the Mantis's
        c => format!("key {c}"),
    }
}

// I2C (linux/i2c-dev.h, linux/i2c.h).
const I2C_SLAVE: u32 = 0x0703;
const I2C_SLAVE_FORCE: u32 = 0x0706;
const I2C_SMBUS: u32 = 0x0720;
const I2C_SMBUS_BYTE_DATA: u32 = 2;

#[repr(C)]
struct I2cSmbusIoctlData {
    read_write: u8,
    command: u8,
    size: u32,
    data: *mut [u8; 34],
}

/// Opens the I2C bus whose device-tree node path contains `node` and selects `addr`.
pub fn i2c_open(node: &str, addr: u32) -> Option<File> {
    i2c_open_with(I2C_SLAVE, node, addr)
}

/// Like `i2c_open`, also for a chip a kernel driver is using. Only for registers that
/// driver doesn't need.
pub fn i2c_open_shared(node: &str, addr: u32) -> Option<File> {
    i2c_open_with(I2C_SLAVE_FORCE, node, addr)
}

fn i2c_open_with(select: u32, node: &str, addr: u32) -> Option<File> {
    for bus in 0..8 {
        let link = format!("/sys/class/i2c-dev/i2c-{bus}/device/of_node");
        let Ok(target) = std::fs::read_link(&link) else { continue };
        if !target.to_string_lossy().contains(node) {
            continue;
        }
        let f = std::fs::OpenOptions::new().read(true).write(true).open(format!("/dev/i2c-{bus}")).ok()?;
        ioctl(&f, select, addr as usize as *mut u8).ok()?;
        return Some(f);
    }
    None
}

fn i2c_read(f: &File, reg: u8, size: u32) -> Option<[u8; 34]> {
    const I2C_SMBUS_READ: u8 = 1;
    let mut data = [0u8; 34];
    let mut args = I2cSmbusIoctlData { read_write: I2C_SMBUS_READ, command: reg, size, data: &mut data };
    ioctl(f, I2C_SMBUS, &mut args).ok()?;
    Some(data)
}

pub fn i2c_write_byte(f: &File, reg: u8, value: u8) -> io::Result<()> {
    const I2C_SMBUS_WRITE: u8 = 0;
    let mut data = [0u8; 34];
    data[0] = value;
    let mut args = I2cSmbusIoctlData { read_write: I2C_SMBUS_WRITE, command: reg, size: I2C_SMBUS_BYTE_DATA, data: &mut data };
    ioctl(f, I2C_SMBUS, &mut args)
}

pub fn i2c_read_byte(f: &File, reg: u8) -> Option<u8> {
    i2c_read(f, reg, I2C_SMBUS_BYTE_DATA).map(|d| d[0])
}

/// A 16-bit register of a chip that sends the high byte first.
pub fn i2c_read_word(f: &File, reg: u8) -> Option<u16> {
    const I2C_SMBUS_WORD_DATA: u32 = 3;
    i2c_read(f, reg, I2C_SMBUS_WORD_DATA).map(|d| u16::from_be_bytes([d[0], d[1]]))
}

// The kernel's Bluetooth stack on a serial port (drivers/bluetooth/hci_uart.h).
const HCIUARTSETPROTO: u32 = ioc(1, b'U' as u32, 200, 4);
const HCIUARTGETDEVICE: u32 = ioc(2, b'U' as u32, 202, 4);

fn set_line_discipline(tty: &File, mut number: libc::c_int) -> io::Result<()> {
    ioctl(tty, libc::TIOCSETD as u32, &mut number)
}

/// Gives the port to the Bluetooth stack and returns the number of the new hci device.
/// Undo with `bluetooth_detach`, also after an error.
pub(crate) fn bluetooth_attach(tty: &File) -> io::Result<i32> {
    const N_HCI: libc::c_int = 15;
    const H4: usize = 0;
    set_line_discipline(tty, N_HCI)?;
    ioctl(tty, HCIUARTSETPROTO, H4 as *mut u8)?;
    check(unsafe { libc::ioctl(tty.as_raw_fd(), HCIUARTGETDEVICE as _, 0) })
}

pub(crate) fn bluetooth_detach(tty: &File) -> io::Result<()> {
    set_line_discipline(tty, 0)
}

/// Gives a device to its driver, or takes it back.
pub(crate) fn bind(driver: &str, device: &str, on: bool) -> io::Result<()> {
    let dir = format!("/sys/bus/platform/drivers/{driver}");
    if std::path::Path::new(&format!("{dir}/{device}")).exists() == on {
        return Ok(());
    }
    crate::write_file(&format!("{dir}/{}", if on { "bind" } else { "unbind" }), device)
}

// GPIO character device, v2 uAPI (linux/gpio.h).
#[repr(C)]
struct GpioChipInfo {
    name: [u8; 32],
    label: [u8; 32],
    lines: u32,
}

#[repr(C)]
struct GpioV2LineAttribute {
    id: u32,
    padding: u32,
    value: u64,
}

#[repr(C)]
struct GpioV2LineConfigAttribute {
    attr: GpioV2LineAttribute,
    mask: u64,
}

#[repr(C)]
struct GpioV2LineConfig {
    flags: u64,
    num_attrs: u32,
    padding: [u32; 5],
    attrs: [GpioV2LineConfigAttribute; 10],
}

#[repr(C)]
struct GpioV2LineRequest {
    offsets: [u32; 64],
    consumer: [u8; 32],
    config: GpioV2LineConfig,
    num_lines: u32,
    event_buffer_size: u32,
    padding: [u32; 5],
    fd: i32,
}

#[repr(C)]
struct GpioV2LineValues {
    bits: u64,
    mask: u64,
}

const _: () = assert!(size_of::<GpioChipInfo>() == 68);
const _: () = assert!(size_of::<GpioV2LineRequest>() == 592);
const _: () = assert!(size_of::<GpioV2LineValues>() == 16);
const GPIO_GET_CHIPINFO_IOCTL: u32 = ioc(2, 0xb4, 0x01, size_of::<GpioChipInfo>());
const GPIO_V2_GET_LINE_IOCTL: u32 = ioc(3, 0xb4, 0x07, size_of::<GpioV2LineRequest>());
const GPIO_V2_LINE_SET_VALUES_IOCTL: u32 = ioc(3, 0xb4, 0x0f, size_of::<GpioV2LineValues>());
const GPIO_V2_LINE_FLAG_INPUT: u64 = 1 << 2;
const GPIO_V2_LINE_FLAG_OUTPUT: u64 = 1 << 3;
const GPIO_V2_LINE_FLAG_EDGE_FALLING: u64 = 1 << 5;
const GPIO_V2_LINE_ATTR_ID_OUTPUT_VALUES: u32 = 2;

/// One output line, held while this lives. The kernel keeps the last value set.
pub struct GpioOut(File);

impl GpioOut {
    /// Requests line `line` of the chip labelled `chip` as an output at `value`.
    pub fn request(chip: &str, line: u32, value: bool) -> Option<GpioOut> {
        gpio_line(chip, line, |req| {
            req.config.flags = GPIO_V2_LINE_FLAG_OUTPUT;
            req.config.num_attrs = 1;
            req.config.attrs[0].attr.id = GPIO_V2_LINE_ATTR_ID_OUTPUT_VALUES;
            req.config.attrs[0].attr.value = value as u64;
            req.config.attrs[0].mask = 1;
        })
        .map(GpioOut)
    }

    pub fn set(&self, value: bool) -> bool {
        let mut v = GpioV2LineValues { bits: value as u64, mask: 1 };
        ioctl(&self.0, GPIO_V2_LINE_SET_VALUES_IOCTL, &mut v).is_ok()
    }
}

/// Line `line` of the chip labelled `chip`, set up by `config`.
fn gpio_line(chip: &str, line: u32, config: impl Fn(&mut GpioV2LineRequest)) -> Option<File> {
    for n in 0..16 {
        let Ok(f) = File::open(format!("/dev/gpiochip{n}")) else { continue };
        let mut info: GpioChipInfo = unsafe { std::mem::zeroed() };
        if ioctl(&f, GPIO_GET_CHIPINFO_IOCTL, &mut info).is_err() {
            continue;
        }
        let label = info.label.split(|&b| b == 0).next().unwrap_or(&[]);
        if label != chip.as_bytes() {
            continue;
        }
        let mut req: GpioV2LineRequest = unsafe { std::mem::zeroed() };
        req.offsets[0] = line;
        req.num_lines = 1;
        req.consumer[..6].copy_from_slice(b"dumbfw");
        config(&mut req);
        ioctl(&f, GPIO_V2_GET_LINE_IOCTL, &mut req).ok()?;
        return Some(unsafe { File::from_raw_fd(req.fd) });
    }
    None
}

/// The kernel's messages about devices that come and go (uevents), as udev gets them.
pub struct Uevents(File);

impl Uevents {
    pub fn open() -> Option<Uevents> {
        let fd = check(unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK, libc::NETLINK_KOBJECT_UEVENT) }).ok()?;
        let f = unsafe { File::from_raw_fd(fd) };
        let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        (addr.nl_family, addr.nl_groups) = (libc::AF_NETLINK as libc::sa_family_t, 1);
        check(unsafe { libc::bind(fd, (&raw const addr).cast(), size_of::<libc::sockaddr_nl>() as u32) }).ok()?;
        Some(Uevents(f))
    }

    pub fn as_raw_fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }

    /// Takes the messages waiting; returns whether one was about a disk or partition, or
    /// some may have been lost (a full buffer), so a look is needed anyway.
    pub fn take_block(&self) -> bool {
        let mut block = false;
        let mut buf = [0u8; 8192];
        loop {
            match raw_read(&self.0, &mut buf) {
                Ok(0) => return block,
                Ok(n) => block |= buf[..n].split(|&b| b == 0).any(|f| f == b"SUBSYSTEM=block"),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return block,
                Err(_) => return true,
            }
        }
    }
}

/// An input line whose falling edges wake a `poll`: its file is readable then.
pub struct GpioFalling(File);

impl GpioFalling {
    pub fn request(chip: &str, line: u32) -> Option<GpioFalling> {
        gpio_line(chip, line, |req| req.config.flags = GPIO_V2_LINE_FLAG_INPUT | GPIO_V2_LINE_FLAG_EDGE_FALLING).map(GpioFalling)
    }

    pub fn as_raw_fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }

    /// After `poll` said it is readable: takes the edges seen (struct gpio_v2_line_event).
    pub fn take(&self) {
        let _ = raw_read(&self.0, &mut [0; 48 * 16]);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_key_is_one_bit() {
        let mut bits = [0u8; 96];
        bits[27] = 0x04; // 218
        assert!(super::is_bit_set(&bits, super::KEY_CONNECT));
        assert!(!super::is_bit_set(&bits, super::KEY_BATTERY));
    }

    #[test]
    fn ioctl_numbers_match_the_kernel_headers() {
        assert_eq!(super::GPIO_GET_CHIPINFO_IOCTL, 0x8044_b401);
        assert_eq!([super::EVIOCGKEY, super::EVIOCSCLOCKID], [0x8060_4518, 0x4004_45a0]);
        assert_eq!(super::GPIO_V2_GET_LINE_IOCTL, 0xc250_b407);
        assert_eq!(super::GPIO_V2_LINE_SET_VALUES_IOCTL, 0xc010_b40f);
        assert_eq!(super::WDIOC_SETTIMEOUT, 0xc004_5706);
        assert_eq!(super::BLKROSET, 0x125d);
        assert_eq!([super::HCIUARTSETPROTO, super::HCIUARTGETDEVICE], [0x4004_55c8, 0x8004_55ca]);
    }

    #[test]
    fn a_wake_pipe_never_blocks() {
        let (read, write) = super::wake_pipe().unwrap();
        let ready = || {
            let mut p = libc::pollfd { fd: std::os::fd::AsRawFd::as_raw_fd(&read), events: libc::POLLIN, revents: 0 };
            unsafe { libc::poll(&mut p, 1, 0) == 1 }
        };
        assert!(!ready());
        // Also when nobody reads for long.
        (0..100_000).for_each(|_| drop(super::raw_write(&write, &[0])));
        assert!(ready());
        while super::raw_read(&read, &mut [0; 4096]).is_ok_and(|n| n > 0) {}
        assert!(!ready());
    }

    #[test]
    fn an_input_event_is_read_as_the_kernel_lays_it_out() {
        let mut b = Vec::new();
        b.extend([12u32, 500_000].iter().flat_map(|word| word.to_ne_bytes()));
        b.extend([super::EV_KEY, super::KEY_POWER].iter().flat_map(|half| half.to_ne_bytes()));
        b.extend((-2i32).to_ne_bytes());
        assert_eq!(b.len(), super::INPUT_EVENT_SIZE);
        let e = super::InputEvent::from_bytes(&b);
        assert_eq!((e.time, e.kind, e.code, e.value), (12.5, super::EV_KEY, super::KEY_POWER, -2));
    }

    #[test]
    fn a_disk_is_noticed_among_other_devices() {
        let (kernel, ours) = std::os::unix::net::UnixDatagram::pair().unwrap();
        ours.set_nonblocking(true).unwrap();
        let uevents = super::Uevents(std::os::fd::OwnedFd::from(ours).into());
        let usb = b"add@/devices/usb1\0ACTION=add\0SUBSYSTEM=usb\0";
        assert!(!uevents.take_block());
        kernel.send(usb).unwrap();
        assert!(!uevents.take_block());
        // Also when it isn't the last message; and all are taken.
        kernel.send(b"add@/devices/sda\0ACTION=add\0SUBSYSTEM=block\0").unwrap();
        kernel.send(usb).unwrap();
        assert!(uevents.take_block());
        assert!(!uevents.take_block());
        // An error, as when messages were lost: reading a folder gives one.
        assert!(super::Uevents(std::fs::File::open("/").unwrap()).take_block());
    }
}
