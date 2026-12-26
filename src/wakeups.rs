// SPDX-License-Identifier: MIT
//! What wakes the CPU, and how often, for the log.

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

#[derive(Default)]
pub struct Wakeups {
    at: f64,
    last: Vec<(String, u64)>,
}

impl Wakeups {
    /// Per second since the last call; the first time since boot.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wakeups_per_second() {
        let at = |timer: u64, i2c: u64, switches: u64| {
            let text = format!(
                "           CPU0       \n 17:     {timer}  atmel-aic5   3 Level     at91_tick\n 23:       {i2c}  atmel-aic5  18 Level     f0014000.i2c\n 40:          7  PIO  5 Edge      power\nErr:          0\n"
            );
            counts(&text, &format!("cpu  1 2 3\nctxt {switches}\nbtime 5\n"))
        };
        let mut w = Wakeups::default();
        assert_eq!(
            w.since_last(100.0, at(1000, 50, 9000)),
            "wakeups/s over 100 s: switches=90.0 17:at91_tick=10.0 23:f0014000.i2c=0.5 40:power=0.1"
        );
        assert_eq!(w.since_last(160.0, at(7000, 350, 9600)), "wakeups/s over 60 s: 17:at91_tick=100.0 switches=10.0 23:f0014000.i2c=5.0");
        // Two CPUs, and a line without a name.
        assert_eq!(counts("  CPU0 CPU1\n 5: 3 4 GIC timer\nErr: 2\n", ""), [("5:timer".to_string(), 7), ("Err:Err".to_string(), 2)]);
    }
}
