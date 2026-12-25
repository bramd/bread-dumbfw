// SPDX-License-Identifier: MIT
//! Status beeps: which there are, how they sound, and what a model plays them with. The
//! routes are those of leaven's unlock-sound.sh: a piezo on the Mantis Q40 and NLS eReader,
//! a speaker behind an RT5640 (BI 40X) or DA7213 (20-cell models) on the rest.

mod card;
mod piezo;
mod speaker;

use card::RATE;
pub use speaker::load_drivers;
use std::sync::mpsc::{channel, Sender};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cue {
    UsbConnected,
    UsbDisconnected,
    BluetoothConnected,
    BluetoothDisconnected,
    BluetoothOn,
    BluetoothOff,
    /// A charger, not a computer: that has its USB cues.
    ChargerIn,
    ChargerOut,
    PowerOff,
    PairingStarted,
    /// Every `PAIRING_ECHO` seconds while pairing.
    PairingEcho,
    /// Without a device: by time, a key or Bluetooth going off.
    PairingEnded,
    /// Sounds are switched on again.
    SoundOn,
}

/// Seconds between the echoes while pairing.
pub const PAIRING_ECHO: f64 = 10.0;

/// Struck notes, as of a marimba: each fades out while the next ones sound.
struct Tune {
    /// (Hz, start in ms)
    notes: &'static [(u32, u32)],
    /// Until a note is down to 1/e.
    decay_ms: u32,
    /// (multiple of the note's frequency, level)
    partials: &'static [(u32, f64)],
    /// Relative to the loudest cues, which are 1.0. The piezo has one level only.
    level: f64,
}

impl Cue {
    /// Each kind has its own pattern: connections are melodies, two notes for USB and three
    /// for Bluetooth; switching Bluetooth repeats a note; power is a chord. Pairing is a long
    /// low note, echoed softly while it lasts, and ends without a device in minor, its rhythm
    /// unlike a disconnect. One short note says that sounds are on.
    fn tune(self) -> Tune {
        const WOOD: &[(u32, f64)] = &[(1, 1.0), (4, 0.25)];
        const WARM: &[(u32, f64)] = &[(1, 1.0), (2, 0.3), (3, 0.1)];
        let (notes, decay_ms, partials, level): (&[(u32, u32)], _, _, _) = match self {
            Cue::UsbConnected => (&[(784, 0), (1047, 80)], 70, WOOD, 1.0),
            Cue::UsbDisconnected => (&[(1047, 0), (784, 80)], 70, WOOD, 1.0),
            Cue::BluetoothConnected => (&[(523, 0), (784, 80), (1047, 160)], 70, WOOD, 1.0),
            Cue::BluetoothDisconnected => (&[(1047, 0), (784, 80), (523, 160)], 70, WOOD, 1.0),
            Cue::BluetoothOn => (&[(784, 0), (784, 90)], 50, WOOD, 1.0),
            Cue::BluetoothOff => (&[(523, 0), (523, 90)], 50, WOOD, 1.0),
            Cue::ChargerIn => (&[(523, 0), (784, 0)], 130, WARM, 1.0),
            Cue::ChargerOut => (&[(392, 0), (523, 0)], 130, WARM, 1.0),
            Cue::PowerOff => (&[(523, 0), (392, 60)], 60, WOOD, 1.0),
            Cue::PairingStarted => (&[(523, 0)], 300, WARM, 1.0),
            Cue::PairingEcho => (&[(523, 0)], 150, WARM, 0.4),
            Cue::SoundOn => (&[(784, 0)], 70, WOOD, 1.0),
            Cue::PairingEnded => (&[(415, 0), (349, 90), (277, 330)], 150, WARM, 1.0),
        };
        Tune { notes, decay_ms, partials, level }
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
        if route != Route::Piezo {
            speaker::warm_up(route);
        }
        rx.into_iter().for_each(|cue| play_now(route, cue))
    });
    tx
}

/// Plays a cue on this thread and logs the outcome.
pub fn play_now(route: Route, cue: Cue) {
    let result = match route {
        Route::Piezo => piezo::play(cue.tune().notes),
        Route::Rt5640 | Route::Da7213 => speaker::play(route, cue),
    };
    match result {
        Ok(()) => crate::say!("sound: {cue:?} played"),
        Err(e) => crate::say!("sound: {cue:?} failed: {e}"),
    }
}

/// 48 kHz, 16-bit stereo.
fn tone_pcm(cue: Cue, lead_ms: usize) -> Vec<i16> {
    let silence = |ms: usize| std::iter::repeat_n(0i16, 2 * RATE as usize * ms / 1000);
    let mut pcm: Vec<i16> = silence(lead_ms).collect();
    pcm.extend(struck(&cue.tune()).into_iter().flat_map(|s| [(s * 32767.0) as i16; 2]));
    // The tail keeps the end of the last tone from being cut when the amp powers down.
    pcm.extend(silence(200));
    pcm
}

fn struck(tune: &Tune) -> Vec<f64> {
    const PEAK: f64 = 0.25;
    let samples = |ms: u32| (RATE * ms / 1000) as usize;
    let last_start = tune.notes.iter().map(|n| n.1).max().unwrap_or(0);
    let mut out = vec![0.0; samples(last_start + 5 * tune.decay_ms)];
    let attack = samples(4) as f64;
    for &(hz, at) in tune.notes {
        let note = &mut out[samples(at)..];
        for &(multiple, level) in tune.partials {
            // A fading sine from its two samples before: a sin() and exp() per sample would
            // delay the cue on the reader. Higher partials fade sooner, as in a struck bar.
            let step = 2.0 * std::f64::consts::PI * (hz * multiple) as f64 / RATE as f64;
            let fade = (-f64::from(multiple).sqrt() / samples(tune.decay_ms) as f64).exp();
            let (mut before, mut s) = (0.0, level * fade * step.sin());
            for (i, o) in note.iter_mut().enumerate().skip(1) {
                *o += s * (i as f64 / attack).min(1.0);
                (before, s) = (s, 2.0 * fade * step.cos() * s - fade * fade * before);
            }
        }
    }
    let peak = out.iter().fold(0.0, |m: f64, s| m.max(s.abs()));
    let (last, end_fade) = (out.len() - 1, samples(20) as f64);
    for (i, s) in out.iter_mut().enumerate() {
        *s *= PEAK * tune.level / peak * ((last - i) as f64 / end_fade).min(1.0);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tones_fade_in_and_out() {
        use Cue::*;
        let all = [UsbConnected, UsbDisconnected, BluetoothConnected, BluetoothDisconnected, BluetoothOn, BluetoothOff, ChargerIn, ChargerOut, PowerOff, PairingStarted, PairingEcho, PairingEnded, SoundOn];
        for cue in all {
            let pcm = tone_pcm(cue, 0);
            let sound = &pcm[..pcm.len() - 2 * RATE as usize / 5];
            assert_eq!((sound[0], sound[sound.len() - 1]), (0, 0));
            let peak = f64::from(pcm.iter().map(|s| s.unsigned_abs()).max().unwrap());
            let wanted = 8192.0 * cue.tune().level;
            assert!(peak <= wanted && peak > 0.97 * wanted, "{cue:?} {peak}");
        }
    }

    #[test]
    fn a_fading_sine_is_what_the_formula_says() {
        let out = struck(&Tune { notes: &[(1000, 0)], decay_ms: 70, partials: &[(1, 1.0)], level: 1.0 });
        let at = |i: usize| (-(i as f64) / 3360.0).exp() * (2.0 * std::f64::consts::PI * i as f64 / 48.0).sin();
        // After the attack and before the end fade; 12 is a quarter of a period.
        assert!((out[4812] / out[972] - at(4812) / at(972)).abs() < 1e-6);
    }

    #[test]
    fn routes() {
        assert_eq!(route("_HWBI40"), Some(Route::Rt5640));
    }

    #[test]
    fn every_model_has_a_route() {
        for (model, _) in crate::model::MODELS {
            assert!(route(model).is_some(), "{model} has no sound route");
        }
    }
}
