// SPDX-License-Identifier: MIT
//! The kernel's sound card: setting its controls and playing on it, through its ioctls, with
//! no alsa-lib. The layouts are those of <sound/asound.h> on armhf, from
//! arm-linux-gnueabihf-gcc (Debian trixie).

use crate::sys::{ioc, ioctl};
use std::fs::{File, OpenOptions};
use std::io;

/// The control device of the first sound card, there once the codec has started.
pub(super) const CONTROL: &str = "/dev/snd/controlC0";
pub(super) const RATE: u32 = 48000;

const ELEM_INFO_SIZE: usize = 272;
const ELEM_VALUE_SIZE: usize = 712;
const HW_PARAMS_SIZE: usize = 604;
const XFERI_SIZE: usize = 12;
const SNDRV_CTL_IOCTL_ELEM_INFO: u32 = ioc(3, b'U' as u32, 0x11, ELEM_INFO_SIZE);
const SNDRV_CTL_IOCTL_ELEM_WRITE: u32 = ioc(3, b'U' as u32, 0x13, ELEM_VALUE_SIZE);
const SNDRV_PCM_IOCTL_HW_PARAMS: u32 = ioc(3, b'A' as u32, 0x11, HW_PARAMS_SIZE);
const SNDRV_PCM_IOCTL_PREPARE: u32 = ioc(0, b'A' as u32, 0x40, 0);
const SNDRV_PCM_IOCTL_WRITEI_FRAMES: u32 = ioc(1, b'A' as u32, 0x50, XFERI_SIZE);
const SNDRV_PCM_IOCTL_DRAIN: u32 = ioc(0, b'A' as u32, 0x44, 0);

#[derive(Clone, Copy, Debug)]
pub(super) enum Value {
    On,
    Off,
    Int(u32),
    Item(&'static str),
}

fn u32_at(b: &[u8], off: usize) -> u32 {
    u32::from_ne_bytes(b[off..off + 4].try_into().unwrap())
}

fn put_u32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_ne_bytes());
}

/// snd_ctl_elem_info: id (iface at 4, name at 16), type at 64, count at 72,
/// enumerated items at 80, item at 84, item name at 88.
fn elem_info(ctl: &File, name: &str, item: u32) -> io::Result<[u8; ELEM_INFO_SIZE]> {
    const SNDRV_CTL_ELEM_IFACE_MIXER: u32 = 2;
    let mut info = [0u8; ELEM_INFO_SIZE];
    put_u32(&mut info, 4, SNDRV_CTL_ELEM_IFACE_MIXER);
    info[16..16 + name.len()].copy_from_slice(name.as_bytes());
    put_u32(&mut info, 84, item);
    ioctl(ctl, SNDRV_CTL_IOCTL_ELEM_INFO, info.as_mut_ptr())?;
    Ok(info)
}

pub(super) fn set_control(ctl: &File, name: &str, value: Value) -> io::Result<()> {
    const BOOLEAN: u32 = 1;
    const INTEGER: u32 = 2;
    const ENUMERATED: u32 = 3;
    let info = elem_info(ctl, name, 0)?;
    let (kind, count) = (u32_at(&info, 64), u32_at(&info, 72).min(128));
    let v: u32 = match (kind, value) {
        (BOOLEAN, Value::On) => 1,
        (BOOLEAN, Value::Off) => 0,
        (INTEGER, Value::Int(n)) => n,
        (ENUMERATED, Value::Item(wanted)) => (0..u32_at(&info, 80))
            .find(|&i| {
                elem_info(ctl, name, i).is_ok_and(|e| {
                    e[88..152].split(|&b| b == 0).next() == Some(wanted.as_bytes())
                })
            })
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("no item {wanted}")))?,
        _ => return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("type {kind} vs {value:?}"))),
    };
    // snd_ctl_elem_value: the id, then one long (32-bit here) or unsigned int per channel at 72.
    let mut val = [0u8; ELEM_VALUE_SIZE];
    val[..64].copy_from_slice(&info[..64]);
    for ch in 0..count as usize {
        put_u32(&mut val, 72 + 4 * ch, v);
    }
    ioctl(ctl, SNDRV_CTL_IOCTL_ELEM_WRITE, val.as_mut_ptr())
}

/// snd_pcm_hw_params for interleaved 16-bit stereo at 48 kHz, the way tinyalsa
/// builds it: everything open, then the wanted values pinned.
fn hw_params() -> [u8; HW_PARAMS_SIZE] {
    const MASKS: usize = 4; // 3 masks of 32 bytes
    const INTERVALS: usize = 260; // 12 intervals of min, max, flags
    const RMASK: usize = 512;
    const INFO: usize = 520;
    let mut p = [0u8; HW_PARAMS_SIZE];
    for m in 0..3 {
        p[MASKS + 32 * m..MASKS + 32 * m + 8].fill(0xff);
    }
    for i in 0..12 {
        put_u32(&mut p, INTERVALS + 12 * i + 4, u32::MAX);
    }
    put_u32(&mut p, RMASK, u32::MAX);
    put_u32(&mut p, INFO, u32::MAX);
    let mut mask = |param: usize, bit: usize| {
        let at = MASKS + 32 * param;
        p[at..at + 32].fill(0);
        p[at + bit / 8] |= 1 << (bit % 8);
    };
    mask(0, 3); // ACCESS: RW_INTERLEAVED
    mask(1, 2); // FORMAT: S16_LE
    mask(2, 0); // SUBFORMAT: STD
    let mut int = |param: usize, v: u32| {
        let at = INTERVALS + 12 * (param - 8);
        put_u32(&mut p, at, v);
        put_u32(&mut p, at + 4, v);
        put_u32(&mut p, at + 8, 1 << 2); // integer
    };
    int(8, 16); // SAMPLE_BITS
    int(9, 32); // FRAME_BITS
    int(10, 2); // CHANNELS
    int(11, RATE); // RATE
    int(13, 1024); // PERIOD_SIZE
    int(15, 8); // PERIODS: atmel-pcm-dma takes no fewer than 8
    p
}

pub(super) fn play(pcm: &[i16]) -> io::Result<()> {
    let at = |step: &'static str| move |e: io::Error| io::Error::new(e.kind(), format!("{step}: {e}"));
    let dev = OpenOptions::new().write(true).open("/dev/snd/pcmC0D0p").map_err(at("open"))?;
    let mut params = hw_params();
    ioctl(&dev, SNDRV_PCM_IOCTL_HW_PARAMS, params.as_mut_ptr()).map_err(at("hw_params"))?;
    ioctl(&dev, SNDRV_PCM_IOCTL_PREPARE, std::ptr::null_mut::<u8>()).map_err(at("prepare"))?;
    // snd_xferi: result, buffer pointer, frame count.
    #[repr(C)]
    struct Xferi {
        result: libc::c_long,
        buf: *const i16,
        frames: libc::c_ulong,
    }
    let mut x = Xferi { result: 0, buf: pcm.as_ptr(), frames: (pcm.len() / 2) as libc::c_ulong };
    ioctl(&dev, SNDRV_PCM_IOCTL_WRITEI_FRAMES, &mut x).map_err(at("write"))?;
    ioctl(&dev, SNDRV_PCM_IOCTL_DRAIN, std::ptr::null_mut::<u8>()).map_err(at("drain"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_numbers_match_the_kernel_headers() {
        assert_eq!([SNDRV_CTL_IOCTL_ELEM_INFO, SNDRV_CTL_IOCTL_ELEM_WRITE], [0xc110_5511, 0xc2c8_5513]);
        assert_eq!(SNDRV_PCM_IOCTL_HW_PARAMS, 0xc25c_4111);
        assert_eq!([SNDRV_PCM_IOCTL_PREPARE, SNDRV_PCM_IOCTL_DRAIN], [0x4140, 0x4144]);
        assert_eq!(SNDRV_PCM_IOCTL_WRITEI_FRAMES, 0x400c_4150);
    }

    #[test]
    fn hw_params_pins_the_format() {
        let p = hw_params();
        assert_eq!(p[4], 1 << 3); // access
        assert_eq!(p[36], 1 << 2); // format
        // Channels, rate and periods: the lowest and highest allowed.
        for (interval, v) in [(2, 2), (3, RATE), (7, 8)] {
            let at = 260 + 12 * interval;
            assert_eq!((u32_at(&p, at), u32_at(&p, at + 4)), (v, v));
        }
    }
}
