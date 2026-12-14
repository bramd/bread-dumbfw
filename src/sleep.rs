// SPDX-License-Identifier: MIT
//! When the cells go to sleep. Sleeping is only the cells and their voltage off: the keys,
//! the connection and everything else go on.

pub struct Sleep {
    /// Seconds; `None` is never.
    timeout: Option<f64>,
    active: f64,
    asleep: bool,
    /// By the user, with power: only power wakes the cells again.
    by_user: bool,
}

impl Sleep {
    pub fn new(timeout: Option<f64>, now: f64) -> Sleep {
        Sleep { timeout, active: now, asleep: false, by_user: false }
    }

    pub fn asleep(&self) -> bool {
        self.asleep
    }

    /// Something that keeps the cells awake; returns whether it woke them.
    pub fn activity(&mut self, now: f64) -> bool {
        self.active = now;
        !self.by_user && std::mem::take(&mut self.asleep)
    }

    /// Wakes them even if the user turned them off; returns whether they were asleep.
    pub fn wake(&mut self, now: f64) -> bool {
        self.by_user = false;
        self.activity(now)
    }

    /// When the cells go off unless something keeps them awake.
    pub fn due_at(&self) -> f64 {
        match self.timeout {
            Some(t) if !self.asleep => self.active + t,
            _ => f64::INFINITY,
        }
    }

    /// Returns whether this is the moment to turn the cells off.
    pub fn due(&mut self, now: f64) -> bool {
        self.timeout.is_some_and(|t| now - self.active >= t) && !std::mem::replace(&mut self.asleep, true)
    }

    /// The user turns the cells off; returns whether they were still awake.
    pub fn turn_off(&mut self) -> bool {
        self.by_user = true;
        !std::mem::replace(&mut self.asleep, true)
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
    fn due_at_the_timeout_and_never_while_asleep() {
        let mut s = Sleep::new(Some(300.0), 0.0);
        assert_eq!(s.due_at(), 300.0);
        s.activity(100.0);
        assert_eq!(s.due_at(), 400.0);
        assert!(s.due(400.0));
        assert_eq!(s.due_at(), f64::INFINITY);
        assert_eq!(Sleep::new(None, 0.0).due_at(), f64::INFINITY);
    }

    #[test]
    fn sleeps_once_and_wakes() {
        let mut s = Sleep::new(Some(300.0), 10.0);
        assert!(!s.due(309.0));
        assert!(!s.activity(309.0)); // it was awake
        assert!(!s.due(608.0));
        assert!(s.due(609.0) && s.asleep());
        assert!(!s.due(700.0)); // already asleep
        assert!(s.activity(800.0) && !s.asleep());
        assert!(!s.due(1099.0) && s.due(1100.0));
        let mut never = Sleep::new(None, 0.0);
        assert!(!never.due(1e9) && !never.asleep());
        assert!(never.turn_off() && !never.turn_off());
        assert!(!never.activity(1e9) && never.asleep());
        assert!(never.wake(1e9) && !never.asleep() && !never.wake(1e9));
        assert!(!s.turn_off() && !s.activity(1200.0) && s.asleep()); // also when it slept already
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
}
