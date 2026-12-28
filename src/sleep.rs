// SPDX-License-Identifier: MIT
//! When the cells go to sleep. That saves little: everything else goes on. So without a cable
//! the reader then goes into deep sleep (bin/dumbfw/shutdown.rs), and after longer it switches
//! off, also with a host connected, but not while charging.

/// Seconds from cells off to deep sleep: stock's.
const DEEP_AFTER: f64 = 180.0;

/// In seconds; 0 minutes is never.
pub fn after(minutes: u32) -> Option<f64> {
    (minutes > 0).then_some(f64::from(minutes) * 60.0)
}

pub struct Sleep {
    /// Seconds; `None` is never.
    pub timeout: Option<f64>,
    active: f64,
    asleep: bool,
    /// When the cells went off.
    since: f64,
    /// Not into deep sleep before this.
    deep_from: f64,
    /// The end of the last deep sleep.
    back_at: f64,
    /// By the user, with power: only power wakes the cells again.
    by_user: bool,
    /// Seconds asleep without activity before the reader switches off; `None` is never.
    pub off_after: Option<f64>,
    /// The last activity, falling asleep or charging.
    off_from: f64,
}

impl Sleep {
    pub fn new(timeout: Option<f64>, off_after: Option<f64>, now: f64) -> Sleep {
        Sleep { timeout, active: now, asleep: false, since: now, deep_from: now, back_at: now, by_user: false, off_after, off_from: now }
    }

    pub fn asleep(&self) -> bool {
        self.asleep
    }

    /// Something that keeps the cells awake; returns whether it woke them.
    pub fn activity(&mut self, now: f64) -> bool {
        (self.active, self.off_from) = (now, now);
        !self.by_user && std::mem::take(&mut self.asleep)
    }

    /// Wakes them even if the user turned them off; returns whether they were asleep.
    pub fn wake(&mut self, now: f64) -> bool {
        self.by_user = false;
        self.activity(now)
    }

    /// When something is next due: awake, the cells going off; asleep, deep sleep and
    /// switching off, each only while still ahead, as a cable or Bluetooth can hold them off.
    pub fn due_at(&self, now: f64) -> f64 {
        if !self.asleep {
            return self.timeout.map_or(f64::INFINITY, |t| self.active + t);
        }
        [self.off_at(), self.deep_at()].into_iter().filter(|&t| t > now).fold(f64::INFINITY, f64::min)
    }

    fn off_at(&self) -> f64 {
        self.off_after.map_or(f64::INFINITY, |t| self.off_from + t)
    }

    fn deep_at(&self) -> f64 {
        (self.since + DEEP_AFTER).max(self.deep_from)
    }

    /// Returns whether this is the moment to turn the cells off.
    pub fn due(&mut self, now: f64) -> bool {
        let due = !self.asleep && now >= self.due_at(now);
        if due {
            (self.asleep, self.since, self.off_from) = (true, now, now);
        }
        due
    }

    /// The battery is charging, which switching off might stop.
    pub fn charging(&mut self, now: f64) {
        self.off_from = now;
    }

    /// Whether to switch the reader off.
    pub fn off_due(&self, now: f64) -> bool {
        self.asleep && now >= self.off_at()
    }

    /// Seconds until then, if the cells stay off.
    pub fn off_in(&self, now: f64) -> Option<f64> {
        self.off_after.map(|t| (self.off_from + t - now).max(0.0))
    }

    /// Whether to go into deep sleep. Braille from a host doesn't put it off when the user
    /// turned the cells off.
    pub fn deep_due(&self, now: f64) -> bool {
        self.asleep && now >= self.deep_at()
    }

    /// Waits before the next deep sleep.
    pub fn deep_again(&mut self, after: f64, now: f64) {
        self.deep_from = self.deep_from.max(now + after);
    }

    /// Back from deep sleep: awake long enough to notice an empty battery.
    pub fn back(&mut self, now: f64) {
        self.back_at = now;
        self.deep_again(15.0, now);
    }

    /// Whether a press of power came while the reader woke from deep sleep. It only wakes: the
    /// kernel can report one press as two then.
    pub fn while_waking(&self, pressed: f64) -> bool {
        pressed < self.back_at
    }

    /// From when a press of power counts as held. The kernel adds the time of a deep sleep to
    /// its clock only while waking, so the press that woke the reader seems older than that sleep.
    pub fn held_from(&self, pressed: f64) -> f64 {
        pressed.max(self.back_at)
    }

    /// The user turns the cells off; returns whether they were still awake.
    pub fn turn_off(&mut self, now: f64) -> bool {
        self.by_user = true;
        let was_awake = !std::mem::replace(&mut self.asleep, true);
        if was_awake {
            self.since = now;
        }
        was_awake
    }
}

/// Tells new braille from the host from repeats and from a blinking cursor.
pub struct HostOutput {
    last: [u8; 40],
    before: [u8; 40],
}

impl HostOutput {
    pub fn new(cells: [u8; 40]) -> HostOutput {
        HostOutput { last: cells, before: cells }
    }

    /// A blink is one cell going back to what it was.
    pub fn is_new(&mut self, cells: &[u8; 40]) -> bool {
        if *cells == self.last {
            return false;
        }
        let changed = cells.iter().zip(&self.last).filter(|(a, b)| a != b).count();
        let blink = changed == 1 && *cells == self.before;
        self.before = std::mem::replace(&mut self.last, *cells);
        !blink
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn due_at_the_timeout_then_deep_sleep_and_off() {
        let mut s = Sleep::new(Some(300.0), Some(1800.0), 0.0);
        assert_eq!(s.due_at(0.0), 300.0);
        s.activity(100.0);
        assert_eq!(s.due_at(100.0), 400.0);
        assert!(s.due(400.0));
        // Asleep: deep sleep after DEEP_AFTER, then no more once it has passed; off later.
        assert_eq!(s.due_at(400.0), 400.0 + DEEP_AFTER);
        assert_eq!(s.due_at(400.0 + DEEP_AFTER), 2200.0);
        assert_eq!(s.due_at(2200.0), f64::INFINITY);
        s.deep_again(15.0, 1000.0);
        assert_eq!(s.due_at(1000.0), 1015.0);
        assert_eq!(Sleep::new(None, None, 0.0).due_at(0.0), f64::INFINITY);
    }

    #[test]
    fn sleeps_once_and_wakes() {
        let mut s = Sleep::new(Some(300.0), None, 10.0);
        assert!(!s.due(309.0));
        assert!(!s.activity(309.0)); // it was awake
        assert!(!s.due(608.0));
        assert!(s.due(609.0) && s.asleep());
        assert!(!s.due(700.0)); // already asleep
        assert!(!s.off_due(1e9)); // never
        assert!(s.activity(800.0) && !s.asleep());
        assert!(!s.due(1099.0) && s.due(1100.0));
        let mut never = Sleep::new(None, None, 0.0);
        assert!(!never.due(1e9) && !never.asleep());
        assert!(never.turn_off(1e9) && !never.turn_off(1e9));
        assert!(!never.activity(1e9) && never.asleep());
        assert!(never.wake(1e9) && !never.asleep() && !never.wake(1e9));
        assert!(!s.turn_off(1200.0) && !s.activity(1200.0) && s.asleep()); // also when it slept already
        assert!(s.deep_due(1100.0 + DEEP_AFTER)); // counted from when the cells went off
    }

    #[test]
    fn switches_off_after_sleeping() {
        let mut s = Sleep::new(Some(300.0), Some(1800.0), 0.0);
        assert!(!s.off_due(1e9)); // awake
        assert!(s.due(300.0) && !s.off_due(2099.0) && s.off_due(2100.0));
        s.charging(2000.0);
        assert!(!s.off_due(3799.0) && s.off_due(3800.0));
        assert!(s.activity(3800.0) && !s.off_due(1e9));
        // Turned off by the user: activity doesn't wake the cells, but still counts.
        let mut never = Sleep::new(None, Some(1800.0), 0.0);
        never.wake(100.0);
        assert!(never.turn_off(100.0) && !never.off_due(1899.0) && never.off_due(1900.0));
        assert!(!never.activity(1000.0) && !never.off_due(2799.0) && never.off_due(2800.0));
    }

    #[test]
    fn deep_sleep() {
        let mut s = Sleep::new(Some(300.0), Some(1800.0), 0.0);
        assert!(!s.deep_due(1e9)); // awake
        assert!(s.due(300.0) && !s.deep_due(479.0) && s.deep_due(480.0));
        // Woken by the clock and back to sleep: the time to switch off goes on.
        s.deep_again(15.0, 1000.0);
        s.deep_again(10.0, 1000.0); // a sound doesn't make it shorter
        assert!(!s.deep_due(1014.0) && s.deep_due(1015.0));
        assert_eq!((s.off_in(1000.0), s.off_in(5000.0)), (Some(1100.0), Some(0.0)));
        assert!(s.activity(1020.0) && !s.deep_due(1e9));
        // Turned off by the user: braille that keeps coming doesn't matter.
        assert!(s.turn_off(1100.0) && !s.activity(1270.0));
        assert!(!s.deep_due(1279.0) && s.deep_due(1280.0));
        assert_eq!(Sleep::new(None, None, 0.0).off_in(0.0), None);
    }

    #[test]
    fn repeats_and_blinking_are_not_new() {
        let frame = |cells: &[(usize, u8)]| {
            let mut f = [1u8; 40];
            cells.iter().for_each(|&(i, c)| f[i] = c);
            f
        };
        let mut h = HostOutput::new([0; 40]);
        let (off, on) = (frame(&[]), frame(&[(3, 0xc1)]));
        assert!(h.is_new(&off));
        assert!(!h.is_new(&off));
        assert!(h.is_new(&on)); // the first blink could be anything
        for _ in 0..5 {
            assert!(!h.is_new(&off));
            assert!(!h.is_new(&on));
        }
        assert!(h.is_new(&frame(&[(4, 0xc1)]))); // the cursor moved
        assert!(h.is_new(&on)); // and back: two cells
        assert!(h.is_new(&frame(&[(3, 0xc3)]))); // same cell, another pattern
    }

    #[test]
    fn a_press_while_the_reader_wakes() {
        let mut s = Sleep::new(None, None, 0.0);
        assert!(!s.while_waking(1.0));
        assert!(s.turn_off(1.0) && s.deep_due(181.0));
        s.back(1000.0);
        assert!(s.while_waking(999.9) && !s.while_waking(1000.0));
        assert_eq!((s.held_from(700.0), s.held_from(1000.1)), (1000.0, 1000.1));
        assert!(!s.deep_due(1014.0) && s.deep_due(1015.0));
    }
}
