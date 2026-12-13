// SPDX-License-Identifier: MIT
//! The BI 40X's USB-C port: its TUSB320 picks the role by chance, so a PC with a USB-C
//! port of its own makes the reader host about half the time, and nothing works. Stock 2.6
//! has its kernel driver refuse the host role once, by a soft reset that makes the chip
//! choose again. Here it is done until a USB device does appear on the port, as it does
//! with a stick, which only ever lets the reader be host.

/// The USB-C port on the SoC's host side, as in stock's PowerManager.xml (the USB-A port
/// is 1-2).
pub const HOST_PORT: &str = "/sys/bus/usb/devices/1-3";
/// TUSB320 register 0x0A, bit 3: a reset of its logic, which then looks at the cable anew.
pub const REG_CONTROL: u8 = 0x0a;
pub const SOFT_RESET: u8 = 0x08;
/// Register 9: set when the state changed, which holds the interrupt line low; writing it clears.
pub const INTERRUPT_STATUS: u8 = 0x10;

/// Seconds as host without a device before the chip chooses again.
const WAIT: f64 = 1.0;
/// Then it stays as it is: maybe a device that is slow to show itself.
const TRIES: u32 = 5;
/// Unattached this long: a new cable, and new tries. A reset leaves it unattached shortly.
const GONE: f64 = 3.0;

#[derive(Default)]
pub struct RoleCheck {
    host_since: Option<f64>,
    unattached_since: Option<f64>,
    tries: u32,
}

impl RoleCheck {
    /// `state`: the TUSB320's attached state (0 none, 1 we are host, 2 we are device).
    /// `device`: a USB device is on the port. True when the chip should choose again.
    pub fn step(&mut self, now: f64, state: i32, device: bool) -> bool {
        if state == 0 {
            let since = *self.unattached_since.get_or_insert(now);
            if now - since >= GONE {
                self.tries = 0;
            }
        } else {
            self.unattached_since = None;
        }
        match state {
            1 if !device => {
                let since = *self.host_since.get_or_insert(now);
                if now - since >= WAIT && self.tries < TRIES {
                    self.tries += 1;
                    self.host_since = None;
                    return true;
                }
            }
            2 => (self.tries, self.host_since) = (0, None),
            _ => self.host_since = None,
        }
        false
    }

    /// When the chip must choose again if nothing changes before then: the main loop
    /// wakes for it, as no interrupt comes at that moment.
    pub fn due(&self) -> f64 {
        match self.host_since {
            Some(since) if self.tries < TRIES => since + WAIT,
            _ => f64::INFINITY,
        }
    }

    pub fn tries(&self) -> u32 {
        self.tries
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pc_gets_new_tries_until_we_are_device() {
        let mut r = RoleCheck::default();
        assert!(!r.step(10.0, 1, false));
        assert!(!r.step(10.9, 1, false));
        assert!(r.step(11.0, 1, false));
        // The reset: shortly unattached, then host again.
        assert!(!r.step(11.1, 0, false));
        assert!(!r.step(11.2, 1, false));
        assert!(r.step(12.2, 1, false));
        assert_eq!(r.tries(), 2);
        assert!(!r.step(12.4, 2, false));
        assert_eq!(r.tries(), 0);
    }

    #[test]
    fn due_when_the_wait_as_host_ends() {
        let mut r = RoleCheck::default();
        assert_eq!(r.due(), f64::INFINITY);
        r.step(10.0, 1, false);
        assert_eq!(r.due(), 10.0 + WAIT);
        r.step(10.4, 2, false);
        assert_eq!(r.due(), f64::INFINITY);
        for i in 0..TRIES {
            r.step(20.0 + i as f64 * 2.0, 1, false);
            r.step(21.0 + i as f64 * 2.0, 1, false);
        }
        r.step(40.0, 1, false);
        assert_eq!(r.due(), f64::INFINITY);
    }

    #[test]
    fn a_stick_is_left_alone() {
        let mut r = RoleCheck::default();
        assert!(!r.step(10.0, 1, false));
        assert!(!r.step(10.5, 1, true));
        assert!((0..100).all(|i| !r.step(11.0 + i as f64, 1, true)));
    }

    #[test]
    fn at_most_five_tries_per_cable() {
        let mut r = RoleCheck::default();
        let resets = (0..100).filter(|&i| r.step(i as f64 * 0.5, 1, false)).count();
        assert_eq!(resets, 5);
        // Out for a while, and in again.
        assert!(!r.step(100.0, 0, false));
        assert!(!r.step(103.0, 0, false));
        assert!(!r.step(103.1, 1, false));
        assert!(r.step(104.1, 1, false));
    }
}
