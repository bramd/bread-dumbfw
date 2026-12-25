// SPDX-License-Identifier: MIT
//! How much of the time the CPU is idle, for the log.

use crate::{read_file, say, seconds};

/// Seconds to the first line and between the next ones. No more than a day of them: the log
/// has a fixed size.
const FIRST: f64 = 600.0;
const EVERY: f64 = 3600.0;
const LINES: u32 = 24;

/// Seconds since boot, of those not in deep sleep, and of those idle.
#[derive(Clone, Copy)]
struct Sample {
    boot: f64,
    running: f64,
    idle: f64,
}

pub struct Idle {
    last: Sample,
    next: f64,
    lines: u32,
}

impl Idle {
    pub fn new(now: f64) -> Idle {
        Idle { last: read(now), next: now + FIRST, lines: 0 }
    }

    pub fn step(&mut self, now: f64) {
        if now < self.next || self.lines >= LINES {
            return;
        }
        let sample = read(now);
        say!("idle: {}", report(self.last, sample));
        *self = Idle { last: sample, next: now + EVERY, lines: self.lines + 1 };
    }
}

fn read(now: f64) -> Sample {
    let idle = idle_seconds(&read_file("/proc/stat").unwrap_or_default());
    Sample { boot: now, running: seconds(libc::CLOCK_MONOTONIC), idle }
}

/// The first line of /proc/stat: cpu, user, nice, system, idle, iowait, in hundredths of a
/// second. The kernel measures the idle times, but only samples the others at its ticks.
fn idle_seconds(stat: &str) -> f64 {
    let line = stat.lines().next().unwrap_or("");
    line.split_whitespace().skip(4).take(2).filter_map(|v| v.parse::<f64>().ok()).sum::<f64>() / 100.0
}

fn report(last: Sample, now: Sample) -> String {
    let running = now.running - last.running;
    let slept = now.boot - last.boot - running;
    let besides = if slept >= 1.0 { format!("; besides {slept:.0} s in deep sleep") } else { String::new() };
    format!("{:.1}% over {running:.0} s{besides}", (now.idle - last.idle) / running * 100.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_time_from_proc_stat() {
        assert_eq!(idle_seconds("cpu  100 0 200 59000 760 1 2 0 0 0\ncpu0 1 1 1 1 1"), 597.6);
        assert_eq!(idle_seconds(""), 0.0);
    }

    #[test]
    fn the_share_leaves_deep_sleep_out() {
        let last = Sample { boot: 10.0, running: 10.0, idle: 2.0 };
        assert_eq!(report(last, Sample { boot: 610.0, running: 610.0, idle: 599.6 }), "99.6% over 600 s");
        assert_eq!(report(last, Sample { boot: 3968.0, running: 610.0, idle: 599.6 }), "99.6% over 600 s; besides 3358 s in deep sleep");
    }

    #[test]
    fn a_line_after_ten_minutes_then_hourly_for_a_day() {
        let mut idle = Idle::new(0.0);
        idle.step(599.0);
        assert_eq!(idle.lines, 0);
        idle.step(600.0);
        assert_eq!((idle.lines, idle.next), (1, 4200.0));
        (1..30).for_each(|hour| idle.step(600.0 + hour as f64 * EVERY));
        assert_eq!(idle.lines, LINES);
    }
}
