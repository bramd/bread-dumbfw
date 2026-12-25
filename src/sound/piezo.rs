// SPDX-License-Identifier: MIT
//! The piezo, on PWM channel 3: plain beeps, one at a time.

use crate::{msleep, read_file, write_file};
use std::io;

const PWM: &str = "/sys/class/pwm/pwmchip0/pwm3";
/// Silence after each note, in ms.
const GAP: u32 = 30;

/// Each note's frequency and length in ms; of a chord only the last one, its top.
fn beeps(notes: &[(u32, u32)]) -> Vec<(u32, u32)> {
    let notes = if notes.iter().all(|n| n.1 == 0) { &notes[notes.len() - 1..] } else { notes };
    let ends = notes[1..].iter().map(|next| next.1);
    let mut beeps: Vec<_> = notes.iter().zip(ends).map(|(&(hz, at), end)| (hz, end.saturating_sub(at + GAP))).collect();
    beeps.push((notes[notes.len() - 1].0, 120));
    beeps
}

pub(super) fn play(notes: &[(u32, u32)]) -> io::Result<()> {
    let put = |name: &str, value: u64| write_file(&format!("{PWM}/{name}"), &value.to_string());
    if !std::path::Path::new(PWM).exists() {
        write_file("/sys/class/pwm/pwmchip0/export", "3")?;
        msleep(50);
    }
    let result = (|| {
        for (hz, ms) in beeps(notes) {
            // An unconfigured PWM has period 0. Otherwise stop and clear the duty
            // cycle first: the period must never drop below it.
            if read_file(&format!("{PWM}/period")).is_some_and(|p| p != "0") {
                put("enable", 0)?;
                put("duty_cycle", 0)?;
            }
            let period = 1_000_000_000 / hz as u64;
            put("period", period)?;
            put("duty_cycle", period / 2)?;
            put("enable", 1)?;
            msleep(ms as u64);
            put("enable", 0)?;
            msleep(GAP as u64);
        }
        Ok(())
    })();
    // The buzzer must never stay on, whatever failed above.
    let _ = put("enable", 0);
    let _ = put("duty_cycle", 0);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_follow_each_other_and_a_chord_is_its_top_note() {
        assert_eq!(beeps(&[(523, 0), (784, 80), (1047, 160)]), [(523, 50), (784, 50), (1047, 120)]);
        assert_eq!(beeps(&[(415, 0), (349, 90), (277, 330)]), [(415, 60), (349, 210), (277, 120)]);
        assert_eq!(beeps(&[(523, 0), (784, 0)]), [(784, 120)]);
        assert_eq!(beeps(&[(784, 0)]), [(784, 120)]);
    }

    #[test]
    fn every_cue_can_be_heard_and_chords_go_up() {
        for cue in super::super::ALL {
            let notes = cue.tune().notes;
            assert!(beeps(notes).iter().all(|b| b.1 >= 30), "{cue:?}");
            assert!(notes.windows(2).all(|n| n[0].1 < n[1].1 || n[0].0 < n[1].0), "{cue:?}");
        }
    }
}
