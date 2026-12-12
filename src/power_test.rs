// SPDX-License-Identifier: MIT
//! The unattended power test: after a warm-up, switches one load at a time on and off every
//! minute and logs the cell voltage each second. The reader can't measure current, but a load
//! that comes on pulls the voltage down at once, while the battery's own decline is slow;
//! scripts/drain.py averages the steps. Also what keeps waking the CPU, for any log.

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
    Keypad,
}

/// The CPU first: it should give the clearest step, so an early look at the log shows
/// whether the method works.
const LOADS: [(Load, &str); 4] = [(Load::Cpu, "cpu"), (Load::Cells, "cells"), (Load::Bluetooth, "bluetooth"), (Load::Keypad, "keypad")];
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
    pub keypad: bool,
}

pub struct PowerTest {
    half: f64,
    /// 0 is the warm-up.
    step: usize,
    since: f64,
    volts: String,
}

impl PowerTest {
    pub fn new(now: f64, half: f64) -> PowerTest {
        PowerTest { half, step: 0, since: now, volts: String::new() }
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
        Wanted { cpu: on(Load::Cpu, false), cells: on(Load::Cells, true), bluetooth: on(Load::Bluetooth, false), keypad: on(Load::Keypad, true) }
    }

    pub fn over(&self, now: f64) -> bool {
        now - self.since >= if self.step == 0 { WARM_UP * self.half / HALF } else { self.half }
    }

    /// Whether a load, or the warm-up, ends with this step: time to save the log.
    pub fn load_done(&self) -> bool {
        self.step % HALVES == 0
    }

    /// Returns false at the end of the test.
    pub fn next(&mut self, now: f64) -> bool {
        self.step += 1;
        self.since = now;
        self.volts.clear();
        self.step <= LOADS.len() * HALVES
    }

    /// The gauge's raw voltage word, once a second.
    pub fn sample(&mut self, word: Option<u16>) {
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

/// (name, count) per interrupt from /proc/interrupts, and the context switches from /proc/stat.
fn counts(interrupts: &str, stat: &str) -> Vec<(String, u64)> {
    let mut lines = interrupts.lines();
    let cpus = lines.next().unwrap_or("").split_whitespace().count();
    let mut all: Vec<(String, u64)> = lines
        .filter_map(|line| {
            let (id, rest) = line.trim().split_once(':')?;
            let words: Vec<&str> = rest.split_whitespace().collect();
            let n = words.iter().take(cpus).map_while(|w| w.parse::<u64>().ok()).sum();
            let name = words.get(cpus..).and_then(|w| w.last()).unwrap_or(&id);
            Some((format!("{id}:{name}"), n))
        })
        .collect();
    let switches = stat.lines().find_map(|l| l.strip_prefix("ctxt ")).and_then(|n| n.trim().parse().ok());
    all.extend(switches.map(|n| ("switches".to_string(), n)));
    all
}

/// What woke the CPU, per second since the last call.
#[derive(Default)]
pub struct Wakeups {
    at: f64,
    last: Vec<(String, u64)>,
}

impl Wakeups {
    pub fn report(&mut self, now: f64) -> String {
        let read = |p| std::fs::read_to_string(p).unwrap_or_default();
        self.since_last(now, counts(&read("/proc/interrupts"), &read("/proc/stat")))
    }

    fn since_last(&mut self, now: f64, counts: Vec<(String, u64)>) -> String {
        let seconds = (now - self.at).max(0.001);
        let mut rates: Vec<(f64, &str)> = counts
            .iter()
            .map(|(name, n)| {
                let before = self.last.iter().find(|l| l.0 == *name).map_or(0, |l| l.1);
                (n.saturating_sub(before) as f64 / seconds, name.as_str())
            })
            .filter(|r| r.0 >= 0.05)
            .collect();
        rates.sort_by(|a, b| b.0.total_cmp(&a.0));
        let text: Vec<String> = rates.iter().map(|(rate, name)| format!("{name}={rate:.1}")).collect();
        let line = format!("wakeups/s over {seconds:.0} s: {}", text.join(" "));
        (self.at, self.last) = (now, counts);
        line
    }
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
        let idle = Wanted { cpu: false, cells: true, bluetooth: false, keypad: true };
        assert_eq!((test.label(), test.wanted()), ("warmup", idle));
        assert!(!test.over(WARM_UP - 1.0) && test.over(WARM_UP) && test.load_done());
        let (mut now, mut seen, mut saves) = (WARM_UP, Vec::new(), 0);
        while test.next(now) {
            assert!(!test.over(now + 59.0) && test.over(now + 60.0));
            now += 60.0;
            let (load, _, on) = test.load().unwrap();
            let w = test.wanted();
            assert_eq!([w.cpu, w.cells, w.bluetooth, w.keypad][load as usize], on);
            let others = [w.cpu, !w.cells, w.bluetooth, !w.keypad].iter().enumerate().filter(|(i, x)| *i != load as usize && **x).count();
            assert_eq!(others, 0);
            seen.push((load, on));
            saves += test.load_done() as usize;
        }
        assert_eq!((seen.len(), saves, now), (84, 4, 99.0 * 60.0));
        for block in seen.chunks(21) {
            assert!(!block[0].1 && !block[20].1 && block.iter().all(|h| h.0 == block[0].0));
            assert_eq!(block.iter().filter(|h| h.1).count(), 10);
        }
    }

    #[test]
    fn samples() {
        let mut test = PowerTest::new(0.0, HALF);
        test.sample(Some(0xc250));
        test.sample(None);
        assert_eq!(test.volts(), "c250,----");
        test.next(1.0);
        assert_eq!(test.volts(), "");
    }

    #[test]
    fn wakeups_per_second() {
        let at = |timer: u64, i2c: u64, switches: u64| {
            let text = format!(
                "           CPU0       \n 17:     {timer}  atmel-aic5   3 Level     at91_tick\n 23:       {i2c}  atmel-aic5  18 Level     f0014000.i2c\n 40:          7  PIO  5 Edge      power\nErr:          0\n"
            );
            counts(&text, &format!("cpu  1 2 3\nctxt {switches}\nbtime 5\n"))
        };
        let mut w = Wakeups::default();
        w.since_last(100.0, at(1000, 50, 9000));
        assert_eq!(w.since_last(160.0, at(7000, 350, 9600)), "wakeups/s over 60 s: 17:at91_tick=100.0 switches=10.0 23:f0014000.i2c=5.0");
        // Two CPUs, and a line without a name.
        assert_eq!(counts("  CPU0 CPU1\n 5: 3 4 GIC timer\nErr: 2\n", ""), [("5:timer".to_string(), 7), ("Err:Err".to_string(), 2)]);
    }
}
