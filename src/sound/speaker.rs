// SPDX-License-Identifier: MIT
//! The speaker: its drivers, its mixer, and playing a cue on it.

use super::card::{self, set_control, Value, RATE};
use super::{tone_pcm, Cue, Route};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};

/// Kernel modules in the RAM disk, in load order: the RT5640 codec and the helper it uses.
const MODULES: [&str; 2] = ["/lib/modules/snd-soc-rl6231.ko", "/lib/modules/snd-soc-rt5640.ko"];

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
        if std::path::Path::new(card::CONTROL).exists() {
            return;
        }
        crate::msleep(50);
    }
}

/// Controls set before playing, from leaven's unlock-sound.sh, but for the volumes.
fn controls(route: Route) -> &'static [(&'static str, Value)] {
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
            ("Speaker Playback Volume", Int(24)), // -10.5 dB
            ("Class D SPK Ratio Control", Item("2.33x")),
        ],
        _ => &[
            ("Headphone Switch", Off),
            ("DAC Right Source MUX", Item("DAI Input Right")),
            ("Mixout Right DAC Right Switch", On),
            ("Lineout Volume", Int(42)), // -6 dB
            ("Lineout Switch", On),
        ],
    }
}

/// The mixer, set once and left on: switching the speaker off and on around each beep cut
/// or lost beeps on a BI 40X, and the kernel powers the amp down between streams anyway.
fn ready(route: Route) -> io::Result<()> {
    static MIXER_SET: AtomicBool = AtomicBool::new(false);
    if !MIXER_SET.load(Ordering::Relaxed) {
        wait_for_card();
        let ctl = OpenOptions::new().read(true).write(true).open(card::CONTROL)?;
        let controls = controls(route);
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

pub(super) fn play(route: Route, cue: Cue) -> io::Result<()> {
    ready(route)?;
    // Lead silence covers the amp powering up (BI 40X): without it the tone starts
    // mid-wave and clicks.
    card::play(&tone_pcm(cue, 100))
}

/// Plays silence once at start. The first playback starts the codec's clocks, which took so
/// long on a BI 40X that the first tone went missing, even after 500 ms of lead silence.
pub(super) fn warm_up(route: Route) {
    let begin = std::time::Instant::now();
    match ready(route).and_then(|()| card::play(&vec![0; 2 * RATE as usize / 10])) {
        Ok(()) => crate::say!("sound: speaker ready in {} ms", begin.elapsed().as_millis()),
        Err(e) => crate::say!("sound: speaker not warmed up: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_names_fit_the_kernels_44_bytes() {
        for route in [Route::Rt5640, Route::Da7213] {
            assert!(controls(route).iter().all(|(name, _)| name.len() < 44));
        }
    }
}
