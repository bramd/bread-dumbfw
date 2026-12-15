// SPDX-License-Identifier: MIT
//! The USB-C port: by its PORT pin the TUSB320 may take either role, so a PC with a USB-C
//! port of its own makes the reader host about half the time, and nothing works. Stock 2.6
//! has its kernel driver refuse the host role once, by a soft reset that makes the chip
//! choose again.
//!
//! On the BI 40X dumbfw makes the port device only (`DeviceOnly`): sticks go into its
//! USB-A port, which is where U-Boot boots from, and where the log is saved and upgrades
//! are read. On the other models the chip is made to choose again (`RoleCheck`) until a
//! USB device does appear on the port, as it does with a stick, which only ever lets the
//! reader be host.

/// The USB-C port on the SoC's host side, as in stock's PowerManager.xml (the USB-A port
/// is 1-2).
pub const HOST_PORT: &str = "/sys/bus/usb/devices/1-3";
/// TUSB320 register 0x0A, bit 3: a reset of its logic, which then looks at the cable anew.
pub const REG_CONTROL: u8 = 0x0a;
pub const SOFT_RESET: u8 = 0x08;
/// Register 0x0A, bits 5:4: the mode. 0 follows the PORT pin (as at power-on); 1 is UFP,
/// the device side only. It can only change while nothing is attached.
const MODE_MASK: u8 = 0x30;
const MODE_UFP: u8 = 0x10;
/// Register 0x45, bit 2: Rd and Rp off, so that the other side sees the cable go and the
/// chip becomes unattached. Bits 1:0 are TI's and keep their value.
pub const REG_TERMINATION: u8 = 0x45;
pub const DISABLE_RD_RP: u8 = 0x04;
/// Register 9: set when the state changed, which holds the interrupt line low; writing it clears.
pub const INTERRUPT_STATUS: u8 = 0x10;

/// Seconds as host without a device before the chip chooses again.
const WAIT: f64 = 1.0;
/// Then it stays as it is: maybe a device that is slow to show itself.
const TRIES: u32 = 5;
/// Unattached this long: a new cable, and new tries. A reset leaves it unattached shortly.
const GONE: f64 = 3.0;

/// Register 0x0A with the mode set to UFP; the debounce time kept, the soft reset bit not set.
pub fn ufp_mode(control: u8) -> u8 {
    (control & 0xc0) | MODE_UFP
}

/// Register 0x0A with the mode back to the PORT pin, as stock finds it after power-on.
pub fn port_mode(control: u8) -> u8 {
    control & 0xc0
}

pub fn is_device_only(control: u8) -> bool {
    control & MODE_MASK == MODE_UFP
}

/// How long the chip may take to let go after Rd and Rp are off (its debounce is 133 ms).
const LET_GO: f64 = 1.0;
/// While switching: read again this soon.
const SOON: f64 = 0.1;
/// Writes of the mode in a row that didn't stick: then it is only tried again at the
/// chip's next read (its interrupt, or the minute), not every SOON.
const SET_TRIES: u32 = 5;

#[derive(Debug, PartialEq)]
pub enum Step {
    Nothing,
    /// Write this to `REG_CONTROL`.
    SetMode(u8),
    /// Rd and Rp off or on again (`REG_TERMINATION`, `DISABLE_RD_RP`).
    LetGo,
    Reconnect,
}

/// Makes the port device only. The mode can change only while nothing is attached: so at
/// once when unattached; as device it already is right, and the mode follows at the next
/// unplug; as host it lets go of the cable for a moment (Rd and Rp off), sets the mode and
/// takes it back. A chip that doesn't let go within `LET_GO` is left as it is until the
/// cable goes.
pub struct DeviceOnly {
    letting_go: Option<f64>,
    gave_up: bool,
    again: f64,
    /// Writes of the mode that didn't stick, in a row.
    set_tries: u32,
}

impl Default for DeviceOnly {
    fn default() -> Self {
        DeviceOnly { letting_go: None, gave_up: false, again: f64::INFINITY, set_tries: 0 }
    }
}

impl DeviceOnly {
    /// `state`: the attached state (0 none, 1 we are host, 2 we are device); `control`:
    /// register 0x0A, if it could be read.
    pub fn step(&mut self, now: f64, state: i32, control: Option<u8>) -> Step {
        self.again = f64::INFINITY;
        let Some(control) = control else { return Step::Nothing };
        if state == 0 {
            self.gave_up = false;
        }
        let set = is_device_only(control);
        if set {
            self.set_tries = 0;
        }
        if let Some(since) = self.letting_go {
            if set || now - since >= LET_GO {
                self.letting_go = None;
                self.gave_up = !set;
                return Step::Reconnect;
            }
            self.again = now + SOON;
            return if state == 0 { Step::SetMode(ufp_mode(control)) } else { Step::Nothing };
        }
        match (set, state) {
            (true, _) => Step::Nothing,
            (false, 0) => {
                self.set_tries += 1;
                if self.set_tries < SET_TRIES {
                    self.again = now + SOON;
                }
                Step::SetMode(ufp_mode(control))
            }
            (false, 1) if !self.gave_up => {
                self.letting_go = Some(now);
                self.again = now + SOON;
                Step::LetGo
            }
            _ => Step::Nothing,
        }
    }

    /// When to read the chip again while switching.
    pub fn due(&self) -> f64 {
        self.again
    }
}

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
    fn a_mode_that_doesnt_stick_is_not_written_every_tenth_of_a_second() {
        let mut d = DeviceOnly::default();
        for i in 0..SET_TRIES {
            assert_eq!(d.step(i as f64, 0, Some(0x48)), Step::SetMode(0x50));
        }
        assert_eq!(d.due(), f64::INFINITY);
        // Still at the next read, and again soon once it took.
        assert_eq!(d.step(60.0, 0, Some(0x48)), Step::SetMode(0x50));
        assert_eq!(d.step(61.0, 0, Some(0x50)), Step::Nothing);
        assert_eq!(d.step(62.0, 0, Some(0x48)), Step::SetMode(0x50));
        assert_eq!(d.due(), 62.0 + SOON);
    }

    #[test]
    fn device_only_at_once_when_unattached() {
        let mut d = DeviceOnly::default();
        // Debounce bits kept, the soft reset bit never set.
        assert_eq!(d.step(1.0, 0, Some(0x48)), Step::SetMode(0x50));
        assert_eq!(d.due(), 1.0 + SOON);
        assert_eq!(d.step(1.1, 0, Some(0x50)), Step::Nothing);
        assert_eq!(d.due(), f64::INFINITY);
        assert_eq!(d.step(5.0, 1, Some(0x50)), Step::Nothing);
    }

    #[test]
    fn as_device_the_mode_waits_for_the_next_unplug() {
        let mut d = DeviceOnly::default();
        assert_eq!(d.step(1.0, 2, Some(0x00)), Step::Nothing);
        assert_eq!(d.due(), f64::INFINITY);
        assert_eq!(d.step(9.0, 0, Some(0x00)), Step::SetMode(0x10));
    }

    #[test]
    fn as_host_it_lets_go_sets_the_mode_and_reconnects() {
        let mut d = DeviceOnly::default();
        assert_eq!(d.step(1.0, 1, Some(0x00)), Step::LetGo);
        assert_eq!(d.step(1.1, 1, Some(0x00)), Step::Nothing);
        assert_eq!(d.due(), 1.1 + SOON);
        assert_eq!(d.step(1.2, 0, Some(0x00)), Step::SetMode(0x10));
        assert_eq!(d.step(1.3, 0, Some(0x10)), Step::Reconnect);
        assert_eq!(d.due(), f64::INFINITY);
        assert_eq!(d.step(1.4, 2, Some(0x10)), Step::Nothing);
    }

    #[test]
    fn a_chip_that_doesnt_let_go_is_left_alone_until_the_cable_goes() {
        let mut d = DeviceOnly::default();
        assert_eq!(d.step(1.0, 1, Some(0x00)), Step::LetGo);
        assert_eq!(d.step(1.5, 1, Some(0x00)), Step::Nothing);
        assert_eq!(d.step(2.0, 1, Some(0x00)), Step::Reconnect);
        assert_eq!(d.due(), f64::INFINITY);
        assert!((3..60).all(|i| d.step(i as f64, 1, Some(0x00)) == Step::Nothing));
        assert_eq!(d.step(61.0, 0, Some(0x00)), Step::SetMode(0x10));
    }

    #[test]
    fn an_unread_chip_is_left_alone() {
        let mut d = DeviceOnly::default();
        assert_eq!(d.step(1.0, -1, None), Step::Nothing);
        assert_eq!(d.due(), f64::INFINITY);
    }

    #[test]
    fn back_to_the_port_pin() {
        assert_eq!(port_mode(0x50), 0x40);
        assert!(is_device_only(0x50) && !is_device_only(0x40) && !is_device_only(0x30));
    }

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
