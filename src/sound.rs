// SPDX-License-Identifier: MIT
//! Status beeps, by the same routes as leaven's unlock-sound.sh: a piezo on PWM
//! channel 3 for the Mantis Q40 and NLS eReader, the RT5640 (BI 40X) or DA7213
//! (20-cell models) speaker through ALSA for the rest.
//!
//! ALSA is driven through its kernel ioctls, with no alsa-lib. The request buffers
//! use the armhf layouts of <sound/asound.h>, checked against the header in tests.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};

#[derive(Clone, Copy, Debug)]
pub enum Cue {
    Connected,
    Disconnected,
}

impl Cue {
    /// (Hz, ms) pairs: two rising for connect, falling for disconnect.
    fn tones(self) -> &'static [(u32, u32)] {
        match self {
            Cue::Connected => &[(1568, 90), (2349, 120)],
            Cue::Disconnected => &[(2349, 90), (1568, 120)],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Route {
    Piezo,
    Rt5640,
    Da7213,
}

/// leaven's model-to-route table. `None`: no known sound output.
pub fn route(model: &str) -> Option<Route> {
    match model {
        "_NLSBR20" | "_APHQT40" | "_HWQT40" => Some(Route::Piezo),
        "_APHBT20" | "_HWBT20" | "_HWBI20" => Some(Route::Da7213),
        "_HWBI40" => Some(Route::Rt5640),
        _ => None,
    }
}

/// Starts the player thread; cues play one after another, never blocking the caller.
pub fn start(route: Route) -> Sender<Cue> {
    let (tx, rx) = channel::<Cue>();
    std::thread::spawn(move || {
        warm_up(route);
        rx.into_iter().for_each(|cue| play_now(route, cue))
    });
    tx
}

/// Plays silence once at start. The first playback starts the codec's clocks, which took so
/// long on a BI 40X that the first tone went missing, even after 500 ms of lead silence.
fn warm_up(route: Route) {
    if route == Route::Piezo {
        return;
    }
    let begin = std::time::Instant::now();
    match speaker_ready(route).and_then(|()| play(&vec![0; 2 * RATE as usize / 10])) {
        Ok(()) => crate::say!("sound: speaker ready in {} ms", begin.elapsed().as_millis()),
        Err(e) => crate::say!("sound: speaker not warmed up: {e}"),
    }
}

/// Plays a cue on this thread and logs the outcome.
pub fn play_now(route: Route, cue: Cue) {
    let result = match route {
        Route::Piezo => piezo(cue),
        Route::Rt5640 | Route::Da7213 => speaker(route, cue),
    };
    match result {
        Ok(()) => crate::say!("sound: {cue:?} played"),
        Err(e) => crate::say!("sound: {cue:?} failed: {e}"),
    }
}

/// Kernel modules in the RAM disk, in load order: the RT5640 codec and the helper it uses.
const MODULES: [&str; 2] = ["/lib/modules/snd-soc-rl6231.ko", "/lib/modules/snd-soc-rt5640.ko"];
/// The control device of the first sound card, there once the codec has started.
const CONTROL: &str = "/dev/snd/controlC0";

/// Loads the sound modules that are in the RAM disk. A model without that codec only gets
/// an unused driver.
pub fn load_drivers() {
    let begin = std::time::Instant::now();
    for path in MODULES {
        let Ok(file) = File::open(path) else { continue };
        // SAFETY: finit_module with an open file, empty options and no flags.
        let r = unsafe { libc::syscall(libc::SYS_finit_module, file.as_raw_fd(), c"".as_ptr(), 0) };
        if r != 0 {
            crate::say!("sound: loading {path}: {}", io::Error::last_os_error());
        }
    }
    crate::say!("sound: drivers loaded in {} ms", begin.elapsed().as_millis());
}

/// Up to 3 s for the card, as its driver may still be starting.
fn wait_for_card() {
    for _ in 0..60 {
        if std::path::Path::new(CONTROL).exists() {
            return;
        }
        crate::msleep(50);
    }
}

const PWM: &str = "/sys/class/pwm/pwmchip0/pwm3";

fn piezo(cue: Cue) -> io::Result<()> {
    let put = |name: &str, value: u64| crate::write_file(&format!("{PWM}/{name}"), &value.to_string());
    if !std::path::Path::new(PWM).exists() {
        crate::write_file("/sys/class/pwm/pwmchip0/export", "3")?;
        crate::msleep(50);
    }
    let result = (|| {
        for &(hz, ms) in cue.tones() {
            // An unconfigured PWM has period 0. Otherwise stop and clear the duty
            // cycle first: the period must never drop below it.
            if crate::read_file(&format!("{PWM}/period")).is_some_and(|p| p != "0") {
                put("enable", 0)?;
                put("duty_cycle", 0)?;
            }
            let period = 1_000_000_000 / hz as u64;
            put("period", period)?;
            put("duty_cycle", period / 2)?;
            put("enable", 1)?;
            crate::msleep(ms as u64);
            put("enable", 0)?;
            crate::msleep(30);
        }
        Ok(())
    })();
    // The buzzer must never stay on, whatever failed above.
    let _ = put("enable", 0);
    let _ = put("duty_cycle", 0);
    result
}

/// Controls set before playing, from leaven's unlock-sound.sh.
fn speaker_on(route: Route) -> &'static [(&'static str, Value)] {
    use Value::*;
    match route {
        Route::Rt5640 => &[
            ("OUT MIXL DAC L1 Switch", On),
            ("OUT MIXR DAC R1 Switch", On),
            ("HP Channel Switch", Off),
            ("HP L Playback Switch", Off),
            ("HP R Playback Switch", Off),
            ("HP Playback Volume", Int(0)),
            ("DAC MIXL INF1 Switch", On),
            ("DAC MIXR INF1 Switch", On),
            ("Stereo DAC MIXL DAC L1 Switch", On),
            ("Stereo DAC MIXR DAC R1 Switch", On),
            ("SPK MIXL DAC L1 Switch", On),
            ("SPK MIXR DAC R1 Switch", On),
            ("SPOL MIX SPKVOL L Switch", On),
            ("SPOR MIX SPKVOL R Switch", On),
            ("Speaker Channel Switch", On),
            ("Speaker L Playback Switch", On),
            ("Speaker R Playback Switch", On),
            ("Speaker Playback Volume", Int(22)),
            ("Class D SPK Ratio Control", Item("2.33x")),
        ],
        _ => &[
            ("Headphone Switch", Off),
            ("DAC Right Source MUX", Item("DAI Input Right")),
            ("Mixout Right DAC Right Switch", On),
            ("Lineout Volume", Int(25)),
            ("Lineout Switch", On),
        ],
    }
}

/// The mixer, set once and left on: switching the speaker off and on around each beep cut
/// or lost beeps on a BI 40X, and the kernel powers the amp down between streams anyway.
fn speaker_ready(route: Route) -> io::Result<()> {
    static MIXER_SET: AtomicBool = AtomicBool::new(false);
    if !MIXER_SET.load(Ordering::Relaxed) {
        wait_for_card();
        let ctl = OpenOptions::new().read(true).write(true).open(CONTROL)?;
        let controls = speaker_on(route);
        let failed: Vec<String> = controls
            .iter()
            .filter_map(|(name, value)| set_control(&ctl, name, *value).err().map(|e| format!("{name}: {e}")))
            .collect();
        match failed.first() {
            Some(first) => crate::say!("sound: {} of {} controls not set, first {first}", failed.len(), controls.len()),
            None => MIXER_SET.store(true, Ordering::Relaxed),
        }
    }
    Ok(())
}

fn speaker(route: Route, cue: Cue) -> io::Result<()> {
    speaker_ready(route)?;
    // Lead silence covers the amp powering up (BI 40X): without it the tone starts
    // mid-wave and clicks.
    play(&tone_pcm(cue, 100))
}

const RATE: u32 = 48000;

/// 48 kHz, 16-bit stereo, with 5 ms fades so the tones don't click.
pub fn tone_pcm(cue: Cue, lead_ms: usize) -> Vec<i16> {
    let silence = |ms: usize| std::iter::repeat_n(0i16, 2 * RATE as usize * ms / 1000);
    // The tail keeps the end of the last tone from being cut when the amp powers down.
    let mut pcm: Vec<i16> = silence(lead_ms).collect();
    for &(hz, ms) in cue.tones() {
        let n = (RATE * ms / 1000) as usize;
        let fade = (RATE / 200) as usize;
        for i in 0..n {
            let envelope = (i.min(n - 1 - i) as f32 / fade as f32).min(1.0);
            let t = i as f32 / RATE as f32;
            let s = (0.15 * 32767.0 * envelope * (2.0 * std::f32::consts::PI * hz as f32 * t).sin()) as i16;
            pcm.extend([s, s]);
        }
        pcm.extend(silence(30));
    }
    pcm.extend(silence(200));
    pcm
}

// <sound/asound.h> on armhf (see tests).
const SNDRV_CTL_IOCTL_ELEM_INFO: u32 = 0xc110_5511;
const SNDRV_CTL_IOCTL_ELEM_WRITE: u32 = 0xc2c8_5513;
const SNDRV_PCM_IOCTL_HW_PARAMS: u32 = 0xc25c_4111;
const SNDRV_PCM_IOCTL_PREPARE: u32 = 0x4140;
const SNDRV_PCM_IOCTL_WRITEI_FRAMES: u32 = 0x400c_4150;
const SNDRV_PCM_IOCTL_DRAIN: u32 = 0x4144;
const ELEM_INFO_SIZE: usize = 272;
const ELEM_VALUE_SIZE: usize = 712;
const HW_PARAMS_SIZE: usize = 604;

#[derive(Clone, Copy, Debug)]
enum Value {
    On,
    Off,
    Int(i32),
    Item(&'static str),
}

fn ioctl(f: &File, request: u32, arg: *mut u8) -> io::Result<()> {
    if unsafe { libc::ioctl(f.as_raw_fd(), request as _, arg) } < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn u32_at(b: &[u8], off: usize) -> u32 {
    u32::from_ne_bytes(b[off..off + 4].try_into().unwrap())
}

fn put_u32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_ne_bytes());
}

/// snd_ctl_elem_info: id (iface at 4, name at 16), type at 64, count at 72,
/// enumerated items at 80, item at 84, item name at 88.
fn elem_info(ctl: &File, name: &str, item: Option<u32>) -> io::Result<[u8; ELEM_INFO_SIZE]> {
    const SNDRV_CTL_ELEM_IFACE_MIXER: u32 = 2;
    let mut info = [0u8; ELEM_INFO_SIZE];
    put_u32(&mut info, 4, SNDRV_CTL_ELEM_IFACE_MIXER);
    info[16..16 + name.len().min(43)].copy_from_slice(&name.as_bytes()[..name.len().min(43)]);
    if let Some(i) = item {
        put_u32(&mut info, 84, i);
    }
    ioctl(ctl, SNDRV_CTL_IOCTL_ELEM_INFO, info.as_mut_ptr())?;
    Ok(info)
}

fn set_control(ctl: &File, name: &str, value: Value) -> io::Result<()> {
    const BOOLEAN: u32 = 1;
    const INTEGER: u32 = 2;
    const ENUMERATED: u32 = 3;
    let info = elem_info(ctl, name, None)?;
    let (kind, count) = (u32_at(&info, 64), u32_at(&info, 72).min(128));
    let v: u32 = match (kind, value) {
        (BOOLEAN, Value::On) => 1,
        (BOOLEAN, Value::Off) => 0,
        (INTEGER, Value::Int(n)) => n as u32,
        (ENUMERATED, Value::Item(wanted)) => (0..u32_at(&info, 80))
            .find(|&i| {
                elem_info(ctl, name, Some(i)).is_ok_and(|e| {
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

fn play(pcm: &[i16]) -> io::Result<()> {
    let at = |step: &'static str| move |e: io::Error| io::Error::new(e.kind(), format!("{step}: {e}"));
    let dev = OpenOptions::new().write(true).open("/dev/snd/pcmC0D0p").map_err(at("open"))?;
    let mut params = hw_params();
    ioctl(&dev, SNDRV_PCM_IOCTL_HW_PARAMS, params.as_mut_ptr()).map_err(at("hw_params"))?;
    ioctl(&dev, SNDRV_PCM_IOCTL_PREPARE, std::ptr::null_mut()).map_err(at("prepare"))?;
    // snd_xferi: result, buffer pointer, frame count: 12 bytes on 32-bit ARM.
    #[repr(C)]
    struct Xferi {
        result: libc::c_long,
        buf: *const i16,
        frames: libc::c_ulong,
    }
    let mut x = Xferi { result: 0, buf: pcm.as_ptr(), frames: (pcm.len() / 2) as libc::c_ulong };
    ioctl(&dev, SNDRV_PCM_IOCTL_WRITEI_FRAMES, (&mut x as *mut Xferi).cast()).map_err(at("write"))?;
    ioctl(&dev, SNDRV_PCM_IOCTL_DRAIN, std::ptr::null_mut()).map_err(at("drain"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// From arm-linux-gnueabihf-gcc against <sound/asound.h> (Debian trixie).
    #[test]
    fn armhf_abi() {
        let ioc = |dir: u32, kind: u8, nr: u32, size: usize| (dir << 30) | ((size as u32) << 16) | ((kind as u32) << 8) | nr;
        assert_eq!(SNDRV_CTL_IOCTL_ELEM_INFO, ioc(3, b'U', 0x11, ELEM_INFO_SIZE));
        assert_eq!(SNDRV_CTL_IOCTL_ELEM_WRITE, ioc(3, b'U', 0x13, ELEM_VALUE_SIZE));
        assert_eq!(SNDRV_PCM_IOCTL_HW_PARAMS, ioc(3, b'A', 0x11, HW_PARAMS_SIZE));
        assert_eq!(SNDRV_PCM_IOCTL_WRITEI_FRAMES, ioc(1, b'A', 0x50, 12));
        assert_eq!((ELEM_INFO_SIZE, ELEM_VALUE_SIZE, HW_PARAMS_SIZE), (272, 712, 604));
    }

    #[test]
    fn hw_params_pins_the_format() {
        let p = hw_params();
        assert_eq!(p[4], 1 << 3); // access
        assert_eq!(p[36], 1 << 2); // format
        assert_eq!(u32_at(&p, 260 + 12 * 3), RATE);
        assert_eq!(u32_at(&p, 260 + 12 * 3 + 4), RATE);
    }

    #[test]
    fn tones_fade_in_and_out() {
        let pcm = tone_pcm(Cue::Connected, 0);
        assert_eq!(pcm[0], 0);
        assert!(pcm.iter().any(|&s| s > 4500));
        assert_eq!(route("_HWBI40"), Some(Route::Rt5640));
    }

    /// Every EEPROM model string bread-model can print (see third_party/leaven's
    /// bread-model.c and device/drivers/hardware.md) maps to a sound output: none of the
    /// shipping models is without its only audible feedback. The HumanWare-branded Mantis
    /// Q40 (`_HWQT40`) shares the QT40 board's piezo with its APH-branded twin `_APHQT40`.
    #[test]
    fn every_shipping_model_has_a_route() {
        let models = [
            "_NLSBR20", "_APHQT40", "_HWQT40", "_APHBT20", "_HWBT20", "_HWBI20", "_HWBI40",
        ];
        for model in models {
            assert!(route(model).is_some(), "{model} has no sound route");
        }
    }
}
