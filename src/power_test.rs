// SPDX-License-Identifier: MIT
//! The unattended power test: after a warm-up, switches one load at a time on and off every
//! minute and logs the cell voltage each second. The reader can't measure current, but a load
//! pulls the voltage down at once; scripts/drain.py averages the steps.

use crate::say;
use std::fmt::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Load {
    Cpu,
    Cells,
    Bluetooth,
}

/// The CPU first: it should give the clearest step, so an early look at the log shows
/// whether the method works.
const LOADS: [(Load, &str); 3] = [(Load::Cpu, "cpu"), (Load::Cells, "cells"), (Load::Bluetooth, "bluetooth")];
/// The voltage settles for a while after unplugging.
const WARM_UP: f64 = 15.0 * 60.0;
pub const HALF: f64 = 60.0;
/// Off, on, off, ... off: each time on lies between two times off, which cancels the decline.
const HALVES: usize = 21;

/// What should be on now.
#[derive(Debug, PartialEq)]
pub struct Wanted {
    pub cpu: bool,
    pub cells: bool,
    pub bluetooth: bool,
}

pub struct PowerTest {
    half: f64,
    /// 0 is the warm-up.
    step: usize,
    /// When this step ends.
    end: f64,
    next_sample: f64,
    volts: String,
}

impl PowerTest {
    pub fn new(now: f64, half: f64) -> PowerTest {
        PowerTest { half, step: 0, end: now + WARM_UP * half / HALF, next_sample: now, volts: String::new() }
    }

    pub fn load(&self) -> Option<(Load, &'static str, bool)> {
        let i = self.step.checked_sub(1)?;
        let (load, name) = LOADS[i / HALVES];
        Some((load, name, i % HALVES % 2 == 1))
    }

    pub fn label(&self) -> &'static str {
        self.load().map_or("warmup", |l| l.1)
    }

    pub fn wanted(&self) -> Wanted {
        let on = |which, otherwise| self.load().filter(|l| l.0 == which).map_or(otherwise, |l| l.2);
        Wanted { cpu: on(Load::Cpu, false), cells: on(Load::Cells, true), bluetooth: on(Load::Bluetooth, false) }
    }

    pub fn over(&self, now: f64) -> bool {
        now >= self.end
    }

    /// The warm-up isn't sampled.
    pub fn sample_due(&self, now: f64) -> bool {
        self.step > 0 && now >= self.next_sample
    }

    /// When the main loop must wake for the test.
    pub fn due(&self) -> f64 {
        if self.step > 0 { self.end.min(self.next_sample) } else { self.end }
    }

    /// Whether a load, or the warm-up, ends with this step: time to save the log.
    pub fn load_done(&self) -> bool {
        self.step % HALVES == 0
    }

    /// Returns false at the end of the test.
    pub fn next(&mut self, now: f64) -> bool {
        self.step += 1;
        (self.end, self.next_sample) = (now + self.half, now);
        self.volts.clear();
        self.step <= LOADS.len() * HALVES
    }

    /// The gauge's raw voltage word, once a second.
    pub fn sample(&mut self, now: f64, word: Option<u16>) {
        self.next_sample = now + 1.0;
        let comma = if self.volts.is_empty() { "" } else { "," };
        let _ = match word {
            Some(w) => write!(self.volts, "{comma}{w:04x}"),
            None => write!(self.volts, "{comma}----"),
        };
    }

    pub fn volts(&self) -> &str {
        &self.volts
    }
}

/// Keeps the CPU busy with what nothing else needs, until stopped. Then logs how much that
/// was: the kernel's own idle time counts in timer ticks, so it misses most short wake-ups.
pub fn keep_cpu_busy() -> Arc<AtomicBool> {
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    std::thread::spawn(move || {
        let priority: libc::c_int = 0;
        // SAFETY: sched_param is this one int; 0 is the calling thread.
        if unsafe { libc::syscall(libc::SYS_sched_setscheduler, 0, libc::SCHED_IDLE, &priority) } != 0 {
            say!("cpu load: not at idle priority: {}", std::io::Error::last_os_error());
        }
        let begin = Instant::now();
        let (mut rounds, mut fastest, mut last) = (0u32, Duration::MAX, begin);
        while !stopped.load(Ordering::Relaxed) {
            for i in 0..50_000u32 {
                std::hint::black_box(i);
            }
            let t = Instant::now();
            fastest = fastest.min(t - last);
            (rounds, last) = (rounds + 1, t);
        }
        if rounds > 0 {
            let free = (fastest * rounds).as_secs_f64() / (last - begin).as_secs_f64();
            say!("cpu load: {:.1}% of the CPU was free", free * 100.0);
        }
    });
    stop
}

/// The kernel's lists of clocks, power supplies and codec power, to find hardware left on.
pub fn hardware_state() -> String {
    let mut out = String::new();
    for path in ["clk/clk_summary", "regulator/regulator_summary", "asoc/components"] {
        let text = std::fs::read_to_string(format!("/sys/kernel/debug/{path}")).unwrap_or_else(|e| format!("{e}\n"));
        let _ = write!(out, "---- {path}\n{text}");
    }
    let mut dirs = vec![std::path::PathBuf::from("/sys/kernel/debug/asoc")];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                dirs.push(path);
            } else if dir.ends_with("dapm") {
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                let _ = writeln!(out, "{}: {}", path.display(), text.lines().next().unwrap_or(""));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_load_at_a_time_between_two_times_off() {
        let mut test = PowerTest::new(0.0, HALF);
        let idle = Wanted { cpu: false, cells: true, bluetooth: false };
        assert_eq!((test.label(), test.wanted()), ("warmup", idle));
        assert!(!test.over(WARM_UP - 1.0) && test.over(WARM_UP) && test.load_done());
        let (mut now, mut seen, mut saves) = (WARM_UP, Vec::new(), 0);
        while test.next(now) {
            assert!(!test.over(now + 59.0) && test.over(now + 60.0));
            now += 60.0;
            let (load, _, on) = test.load().unwrap();
            let w = test.wanted();
            assert_eq!([w.cpu, w.cells, w.bluetooth][load as usize], on);
            let others = [w.cpu, !w.cells, w.bluetooth].iter().enumerate().filter(|(i, x)| *i != load as usize && **x).count();
            assert_eq!(others, 0);
            seen.push((load, on));
            saves += test.load_done() as usize;
        }
        assert_eq!((seen.len(), saves, now), (63, 3, 78.0 * 60.0));
        for block in seen.chunks(21) {
            assert!(!block[0].1 && !block[20].1 && block.iter().all(|h| h.0 == block[0].0));
            assert_eq!(block.iter().filter(|h| h.1).count(), 10);
        }
    }

    #[test]
    fn samples() {
        let mut test = PowerTest::new(0.0, HALF);
        assert!(!test.sample_due(5.0) && test.due() == WARM_UP, "not in the warm-up");
        test.next(WARM_UP);
        assert!(test.sample_due(WARM_UP));
        test.sample(WARM_UP, Some(0xc250));
        assert!(!test.sample_due(WARM_UP + 0.9) && test.due() == WARM_UP + 1.0);
        test.sample(WARM_UP + 59.5, None);
        assert_eq!((test.volts(), test.due()), ("c250,----", WARM_UP + 60.0));
        test.next(WARM_UP + 60.0);
        assert_eq!(test.volts(), "");
    }
}
