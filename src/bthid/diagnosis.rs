//! What the log says of each connection now and then: when the chip is asked, and which of
//! its answers are worth a line.

use std::time::{Duration, Instant};

/// Asking the chip is all the traffic on its serial line while links are quiet: soon after
/// a new link, then hourly.
const EVERY: Duration = Duration::from_secs(3600);
const NEW: Duration = Duration::from_secs(2);
/// By then the chip has answered.
const ANSWERED: Duration = Duration::from_millis(500);
const CHIP: &str = "chip";

#[derive(Default)]
pub struct Diagnosis {
    next: Option<Instant>,
    asked: Option<Instant>,
    /// Per device (or the chip), its answers.
    answers: Vec<(String, Vec<String>)>,
    /// Links asked what their device can do.
    known: Vec<u16>,
    /// Packets sent per link since the last time.
    sent: Vec<(u16, u32)>,
    /// How often the service's thread woke since then.
    pub woke: u32,
    ticks: u64,
    since: Option<Instant>,
    /// Per device (or the chip), what its last logged line said, measurements left out.
    logged: Vec<(String, String)>,
    /// Per link, the power modes already logged.
    modes: Vec<(u16, String)>,
}

impl Diagnosis {
    /// When `lines` and `due` have something to do.
    pub fn deadlines(&self) -> [Option<Instant>; 2] {
        [self.asked.map(|t| t + ANSWERED), self.next]
    }

    /// A new link came up.
    pub fn soon(&mut self, now: Instant) {
        self.next = Some(now + NEW);
    }

    /// Whether to ask the chip now, about these links: number and device.
    pub fn due(&mut self, now: Instant, up: &[(u16, String)]) -> bool {
        // A link that ended is forgotten: a new one may get its number.
        let is_up = |handle| up.iter().any(|u| u.0 == handle);
        self.known.retain(|h| is_up(*h));
        self.modes.retain(|m| is_up(m.0));
        // A device that comes back gets its line again.
        self.logged.retain(|l| l.0 == CHIP || up.iter().any(|u| u.1 == l.0));
        if up.is_empty() {
            self.next = None;
            return false;
        }
        if now < *self.next.get_or_insert(now + NEW) {
            return false;
        }
        self.next = Some(now + EVERY);
        self.asked = Some(now);
        true
    }

    /// Whether this link wasn't asked before.
    pub fn first(&mut self, handle: u16) -> bool {
        let first = !self.known.contains(&handle);
        if first {
            self.known.push(handle);
        }
        first
    }

    pub fn add(&mut self, who: String, text: String) {
        match self.answers.iter_mut().find(|a| a.0 == who) {
            // The kernel asks and sets some of the same.
            Some(a) if a.1.contains(&text) => {}
            Some(a) => a.1.push(text),
            None => self.answers.push((who, vec![text])),
        }
    }

    pub fn add_chip(&mut self, text: String) {
        self.add(CHIP.into(), text);
    }

    /// An answer about a link: the kernel and the cells (`bluez::signal`) ask too, not for the log.
    pub fn add_link(&mut self, who: String, text: String) {
        if self.asked.is_some() {
            self.add(who, text);
        }
    }

    /// A line per device, only when more than its measurements changed: they would fill the log.
    pub fn lines(&mut self, now: Instant) -> Vec<String> {
        if self.asked.is_none_or(|t| now < t + ANSWERED) {
            return Vec::new();
        }
        self.asked = None;
        let mut lines = Vec::new();
        for (who, mut parts) in std::mem::take(&mut self.answers) {
            // Answers come in any order: logged in one, the link's own part first.
            parts.sort_unstable_by(|a, b| (!a.starts_with("link "), a).cmp(&(!b.starts_with("link "), b)));
            let line = format!("{who}: {}", parts.join(", "));
            let said = steady(&parts);
            match self.logged.iter_mut().find(|l| l.0 == who) {
                Some(l) if l.1 == said => continue,
                Some(l) => l.1 = said,
                None => self.logged.push((who, said)),
            }
            lines.push(line);
        }
        lines
    }

    /// Whether to log this note, as a link that sleeps and wakes gets each mode once.
    pub fn is_news(&mut self, handle: u16, text: &str) -> bool {
        if !is_mode(text) {
            return true;
        }
        let new = !self.modes.iter().any(|m| m.0 == handle && m.1 == text);
        if new {
            self.modes.push((handle, text.into()));
        }
        new
    }

    pub fn count_sent(&mut self, handle: u16, packets: u32) {
        match self.sent.iter_mut().find(|s| s.0 == handle) {
            Some(s) => s.1 += packets,
            None => self.sent.push((handle, packets)),
        }
    }

    /// Not by `due`: packets are sent before a link counts as up.
    pub fn link_ended(&mut self, handle: u16) {
        self.sent.retain(|s| s.0 != handle);
    }

    pub fn sent(&self, handle: u16) -> u32 {
        self.sent.iter().find(|s| s.0 == handle).map_or(0, |s| s.1)
    }

    /// Adds how busy we were since the last time, and counts anew.
    pub fn add_load(&mut self, now: Instant) {
        let ticks = cpu_ticks();
        // Ticks of 10 ms: per second they are percents.
        let cpu = self.since.map_or("?".into(), |s| format!("{:.0}%", ticks.saturating_sub(self.ticks) as f64 / now.duration_since(s).as_secs_f64()));
        let load = std::fs::read_to_string("/proc/loadavg").ok().and_then(|l| l.split(' ').next().map(String::from)).unwrap_or_default();
        self.add_chip(format!("this thread woke {} times, firmware cpu {cpu}, load {load}", self.woke));
        self.sent.clear();
        (self.woke, self.ticks, self.since) = (0, ticks, Some(now));
    }
}

/// A line's parts, in order, without what changes all the time: that isn't worth a line.
fn steady(parts: &[String]) -> String {
    const MEASURED: [&str; 6] = ["rssi ", "quality ", "failed contacts ", "hops on ", "sends at ", "this thread woke "];
    let keep = parts.iter().filter(|p| !MEASURED.iter().any(|m| p.starts_with(m)));
    let keep: Vec<&str> = keep.map(|p| if p.starts_with("link ") { p.split(',').next().unwrap_or(p) } else { p }).collect();
    keep.join(", ")
}

/// A note about a link's power mode: these come and go all the time.
fn is_mode(text: &str) -> bool {
    ["awake", "asleep", "on hold"].iter().any(|m| text.starts_with(m))
}

/// CPU time of the whole firmware, in ticks of 10 ms.
fn cpu_ticks() -> u64 {
    ticks_of(&std::fs::read_to_string("/proc/self/stat").unwrap_or_default())
}

fn ticks_of(stat: &str) -> u64 {
    let after = stat.rsplit_once(") ").map_or("", |s| s.1);
    let fields: Vec<&str> = after.split(' ').collect();
    // utime and stime are fields 14 and 15, here 11 and 12.
    fields.get(11).zip(fields.get(12)).map_or(0, |(u, s)| u.parse::<u64>().unwrap_or(0) + s.parse::<u64>().unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    fn up(links: &[(u16, &str)]) -> Vec<(u16, String)> {
        links.iter().map(|l| (l.0, l.1.into())).collect()
    }

    /// Asks at `now`, gets these answers about `who`, and gives the lines for the log.
    fn round(d: &mut Diagnosis, now: Instant, who: &str, answers: &[&str]) -> Vec<String> {
        d.soon(now - NEW);
        assert!(d.due(now, &up(&[(1, who)])));
        answers.iter().for_each(|a| d.add_link(who.into(), (*a).into()));
        d.lines(now + ANSWERED)
    }

    #[test]
    fn asks_soon_after_a_link_then_hourly() {
        let (mut d, start) = (Diagnosis::default(), Instant::now());
        assert!(!d.due(start, &[]));
        assert_eq!(d.deadlines(), [None, None]);
        let one = up(&[(1, "bt1")]);
        assert!(!d.due(start, &one));
        assert_eq!(d.deadlines(), [None, Some(start + NEW)]);
        assert!(!d.due(start + NEW - MS, &one));
        let asked = start + NEW;
        assert!(d.due(asked, &one));
        assert_eq!(d.deadlines(), [Some(asked + ANSWERED), Some(asked + EVERY)]);
        assert!(!d.due(asked + EVERY - MS, &one));
        assert!(d.due(asked + EVERY, &one));
        // A second link doesn't wait for the hour.
        d.soon(asked + EVERY);
        assert!(d.due(asked + EVERY + NEW, &up(&[(1, "bt1"), (2, "bt2")])));
        assert!(!d.due(asked + EVERY + NEW, &[]));
        assert_eq!(d.deadlines()[1], None);
    }

    #[test]
    fn answers_get_time_to_come_and_one_line_per_device() {
        let (mut d, now) = (Diagnosis::default(), Instant::now());
        d.soon(now - NEW);
        assert!(d.due(now, &up(&[(1, "bt1"), (2, "bt2")])));
        for (who, text) in [("bt1", "we lead"), ("bt2", "link 2"), ("bt1", "link 1"), ("bt1", "we lead")] {
            d.add_link(who.into(), text.into());
        }
        d.add_chip("scans page".into());
        assert!(d.lines(now + ANSWERED - MS).is_empty());
        assert_eq!(d.lines(now + ANSWERED), ["bt1: link 1, we lead", "bt2: link 2", "chip: scans page"]);
        assert!(d.lines(now + ANSWERED).is_empty());
    }

    #[test]
    fn a_line_again_only_for_a_change_or_a_device_that_comes_back() {
        let (mut d, now) = (Diagnosis::default(), Instant::now());
        assert_eq!(round(&mut d, now, "bt1", &["we lead", "rssi -40"]), ["bt1: rssi -40, we lead"]);
        assert!(round(&mut d, now, "bt1", &["we lead", "rssi -62"]).is_empty());
        assert_eq!(round(&mut d, now, "bt1", &["it leads", "rssi -62"]), ["bt1: it leads, rssi -62"]);
        // The same in another order is no change.
        assert_eq!(round(&mut d, now, "bt1", &["key 16 bytes", "it leads"]), ["bt1: it leads, key 16 bytes"]);
        assert!(round(&mut d, now, "bt1", &["it leads", "key 16 bytes"]).is_empty());
        d.add_chip("scans page".into());
        assert_eq!(round(&mut d, now, "bt1", &["it leads", "key 16 bytes"]), ["chip: scans page"]);
        assert!(!d.due(now, &[]));
        // The chip stays.
        d.add_chip("scans page".into());
        assert_eq!(round(&mut d, now, "bt1", &["it leads", "rssi -62"]), ["bt1: it leads, rssi -62"]);
    }

    #[test]
    fn only_answers_to_our_questions_count() {
        let (mut d, now) = (Diagnosis::default(), Instant::now());
        d.add_link("bt1".into(), "rssi -90".into());
        d.add_link("bt2".into(), "key 16 bytes".into());
        assert_eq!(round(&mut d, now, "bt1", &["rssi -40"]), ["bt1: rssi -40"]);
        // Too late.
        d.add_link("bt1".into(), "it leads".into());
        assert!(round(&mut d, now, "bt1", &["rssi -40"]).is_empty());
    }

    #[test]
    fn a_new_link_with_an_old_number_starts_anew() {
        let (mut d, now) = (Diagnosis::default(), Instant::now());
        assert!(d.first(1) && !d.first(1));
        assert!(d.is_news(1, "asleep") && !d.is_news(1, "asleep") && d.is_news(1, "awake") && d.is_news(2, "asleep"));
        assert!(d.is_news(1, "encryption 2") && d.is_news(1, "encryption 2"));
        d.due(now, &up(&[(2, "bt2")]));
        assert!(d.first(1));
        assert!(d.is_news(1, "asleep") && !d.is_news(2, "asleep"));
        d.count_sent(2, 3);
        d.due(now, &up(&[(1, "bt1")]));
        assert_eq!(d.sent(2), 3, "not up yet");
        d.link_ended(2);
        assert_eq!(d.sent(2), 0);
    }

    #[test]
    fn counts_start_anew_after_each_round() {
        let (mut d, now) = (Diagnosis::default(), Instant::now());
        d.count_sent(1, 3);
        d.count_sent(2, 1);
        d.count_sent(1, 4);
        assert_eq!((d.sent(1), d.sent(2), d.sent(3)), (7, 1, 0));
        d.woke = 5;
        d.add_load(now);
        assert_eq!((d.sent(1), d.woke), (0, 0));
        assert!(d.answers[0].1[0].starts_with("this thread woke 5 times, firmware cpu ?, "));
    }

    #[test]
    fn measurements_make_no_change() {
        let parts = |rssi: &str, sent: &str, role: &str| -> Vec<String> { [format!("link 12, {sent} packets sent, hid interrupt in 3/40 B"), role.into(), format!("rssi {rssi}"), "quality 255".into()].into() };
        assert_eq!(steady(&parts("-40", "100", "we lead")), steady(&parts("-62", "7", "we lead")));
        assert_ne!(steady(&parts("-40", "100", "we lead")), steady(&parts("-40", "100", "it leads")));
        assert_eq!(steady(&parts("-40", "1", "we lead")), "link 12, we lead");
        let measured = ["rssi -40", "quality 255", "failed contacts 3", "hops on 79 of 79 channels (afh 1)", "sends at 6 dBm", "this thread woke 66 times, firmware cpu 0%, load 0.10"];
        assert_eq!(steady(&measured.map(String::from)), "");
        assert!(is_mode("asleep, wakes every 30 ms (status 00)") && is_mode("awake (status 00)"));
        assert!(!is_mode("link made, encrypted 0"));
    }

    #[test]
    fn cpu_time_from_stat() {
        let stat = "123 (dumbfw (init)) S 0 1 1 0 -1 4194560 100 0 0 0 250 50 0 0 20 0 3 0 5 1000 50";
        assert_eq!(ticks_of(stat), 300);
        assert_eq!(ticks_of(""), 0);
    }
}
