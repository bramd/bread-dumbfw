// SPDX-License-Identifier: MIT
//! How deeply the CPU idles: the share of time in each cpuidle state, for the log. The
//! wakeups and the battery are logged elsewhere (Bram's power research); this is only the
//! idle states.

use crate::{read_file, say};

const STATES: &str = "/sys/devices/system/cpu/cpu0/cpuidle";
const GOVERNOR: &str = "/sys/devices/system/cpu/cpuidle/current_governor";
/// The first line some minutes after the start, then one an hour. The log has a fixed size,
/// so a run that lasts days stops after a day of them.
const FIRST: f64 = 600.0;
const EVERY: f64 = 3600.0;
const LINES: u32 = 24;

/// When (seconds running, without deep sleep, and since boot), then per state: name, times
/// entered, microseconds in it. The states' counters stand still in deep sleep, so the
/// shares are of the time running; the time in deep sleep is said apart.
type Sample = ((f64, f64), Vec<(String, u64, u64)>);

pub struct Idle {
    last: Option<Sample>,
    next: f64,
    lines: u32,
}

impl Idle {
    pub fn new(now: f64) -> Idle {
        Idle { last: read(now), next: now + FIRST, lines: 0 }
    }

    /// Cheap when nothing is due.
    pub fn step(&mut self, now: f64) {
        if now < self.next || self.lines >= LINES {
            return;
        }
        self.next = now + EVERY;
        let Some(sample) = read(now) else {
            say("idle: no cpuidle states");
            self.lines = LINES;
            return;
        };
        if let Some(last) = &self.last {
            let governor = read_file(GOVERNOR).unwrap_or_else(|| "?".into());
            self.lines += 1;
            let more = if self.lines == LINES { "; no more of these lines this run" } else { "" };
            say!("idle: {}{more}", report(&governor, last, &sample));
        }
        self.last = Some(sample);
    }
}

fn read(now: f64) -> Option<Sample> {
    let states: Vec<_> = (0..)
        .map_while(|i| {
            let dir = format!("{STATES}/state{i}");
            let number = |f: &str| read_file(&format!("{dir}/{f}"))?.trim().parse::<u64>().ok();
            Some((read_file(&format!("{dir}/name"))?, number("usage")?, number("time")?))
        })
        .collect();
    (!states.is_empty()).then_some(((running(), now), states))
}

/// Seconds since boot, without the time in deep sleep (CLOCK_MONOTONIC).
fn running() -> f64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    t.tv_sec as f64 + t.tv_nsec as f64 / 1e9
}

/// E.g. "menu, over 600 s: WFI 12.0% 8.0/s, RAM_SR 85.0% 1.0/s, awake 3.0%", and
/// "; besides 3358 s in deep sleep" after one.
fn report(governor: &str, last: &Sample, now: &Sample) -> String {
    let seconds = now.0 .0 - last.0 .0;
    let slept = (now.0 .1 - last.0 .1) - seconds;
    let besides = if slept >= 1.0 { format!("; besides {slept:.0} s in deep sleep") } else { String::new() };
    if seconds <= 0.0 || last.1.len() != now.1.len() {
        return format!("{governor}, no comparison");
    }
    let mut idle = 0.0;
    let mut parts = Vec::new();
    for ((name, usage, time), (_, usage0, time0)) in now.1.iter().zip(&last.1) {
        let share = time.saturating_sub(*time0) as f64 / 1e6 / seconds * 100.0;
        idle += share;
        parts.push(format!("{name} {share:.1}% {:.1}/s", usage.saturating_sub(*usage0) as f64 / seconds));
    }
    format!("{governor}, over {seconds:.0} s: {}, awake {:.1}%{besides}", parts.join(", "), (100.0 - idle).max(0.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(at: f64, wfi: (u64, u64), sr: (u64, u64)) -> Sample {
        ((at, at), vec![("WFI".into(), wfi.0, wfi.1), ("RAM_SR".into(), sr.0, sr.1)])
    }

    #[test]
    fn shares_and_rates() {
        let (a, b) = (sample(10.0, (100, 1_000_000), (5, 0)), sample(610.0, (4900, 73_000_000), (605, 510_000_000)));
        assert_eq!(report("menu", &a, &b), "menu, over 600 s: WFI 12.0% 8.0/s, RAM_SR 85.0% 1.0/s, awake 3.0%");
    }

    #[test]
    fn deep_sleep_is_left_out() {
        let a = sample(10.0, (100, 1_000_000), (5, 0));
        let mut b = sample(610.0, (4900, 73_000_000), (605, 510_000_000));
        b.0 .1 += 3358.4;
        assert_eq!(report("menu", &a, &b), "menu, over 600 s: WFI 12.0% 8.0/s, RAM_SR 85.0% 1.0/s, awake 3.0%; besides 3358 s in deep sleep");
    }

    #[test]
    fn odd_samples() {
        let a = sample(10.0, (100, 1_000_000), (5, 0));
        assert_eq!(report("teo", &a, &a), "teo, no comparison");
        // Counters that went back, or more idle than time: never below zero awake.
        let b = sample(20.0, (50, 20_000_000), (5, 0));
        assert_eq!(report("teo", &a, &b), "teo, over 10 s: WFI 190.0% 0.0/s, RAM_SR 0.0% 0.0/s, awake 0.0%");
    }
}
