// SPDX-License-Identifier: MIT
//! The BI 40X's USB-C port: by its PORT pin the TUSB320 may take either role, so a PC with a
//! USB-C port of its own makes the reader host about half the time, and nothing works. So
//! dumbfw makes the port device only (`DeviceOnly`): sticks go into the USB-A port, which
//! U-Boot boots from too. The other models have no such chip.

pub const REG_CONTROL: u8 = 0x0a;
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

/// Makes the port device only. The mode can change only while nothing is attached:
/// - unattached: at once;
/// - as device: at the next unplug, as the role is right already;
/// - as host: it lets go of the cable for a moment (Rd and Rp off), sets the mode and takes
///   it back. If it doesn't let go within `LET_GO`, it waits until the cable goes.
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
}
