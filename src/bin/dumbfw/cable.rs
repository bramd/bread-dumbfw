// SPDX-License-Identifier: MIT
//! The cable in the USB-C port: whether one is in, and which side we are.

use super::*;
use dumbfw::tusb320::DeviceOnly;

const UNKNOWN: i32 = -2;

pub(super) struct Cable {
    port: Option<Port>,
    /// 0 none, 1 we are host, 2 we are device; negative while it was never readable.
    pub(super) attached: i32,
    /// What it offers, for the charger.
    pub(super) offer: Option<u8>,
    /// Whether we were a device when it was first read.
    pub(super) at_start: Option<bool>,
    /// A read failed and the old state holds: read again on the beat.
    again: bool,
}

/// The BI 40X's controller. On the other models the charger knows of the cable.
struct Port {
    chip: Tusb320,
    known: bool,
    /// The port is device only: sticks go into the USB-A port.
    device_only: DeviceOnly,
    /// It pulls PB15 low when its state changes, as in stock's DT: it is read then and each
    /// minute. Without the line on every pass.
    irq: Option<sys::GpioFalling>,
}

impl Cable {
    pub(super) fn open(has_port: bool) -> Cable {
        let port = if has_port { Port::open() } else { None };
        if has_port && port.is_none() {
            say("USB-C controller: absent");
        }
        Cable { port, attached: UNKNOWN, offer: None, at_start: None, again: false }
    }

    pub(super) fn listen(&mut self) {
        if let Some(port) = &mut self.port {
            port.irq = sys::GpioFalling::request("fffff400.gpio", 15);
            say(if port.irq.is_some() { "USB-C: read on its interrupt" } else { "USB-C: read on every pass" });
        }
    }

    pub(super) fn irq(&self) -> Option<&sys::GpioFalling> {
        self.port.as_ref()?.irq.as_ref()
    }

    /// Whether it has to be read on every pass.
    pub(super) fn polled(&self) -> bool {
        self.port.as_ref().is_some_and(|p| p.irq.is_none())
    }

    /// When the next step to a device-only port is due.
    pub(super) fn due(&self) -> f64 {
        self.port.as_ref().map_or(f64::INFINITY, |p| p.device_only.due())
    }

    /// Whether to read it now, besides each minute.
    pub(super) fn is_due(&self, changed: bool, charger_changed: bool, beat: bool) -> bool {
        self.polled() || changed || self.port.is_none() && charger_changed || now() >= self.due() || self.again && beat
    }

    /// Reads it, and has USB follow; returns whether it changed.
    pub(super) fn look(&mut self, battery: &battery::Battery) -> bool {
        let read = match &self.port {
            Some(p) => p.chip.read(p.irq.is_some(), p.known),
            None => (battery.attached(), None),
        };
        let changed = self.take(read);
        if let Some(p) = &mut self.port {
            p.chip.keep_device_only(&mut p.device_only, self.attached);
        }
        if changed {
            say!("cable: attached state {} (0 none, 1 we are host, 2 we are device)", self.attached);
            // The UDC has no VBUS line, so its pull-up follows the cable: a PC connects
            // anew with each cable, and a charger is never taken for one.
            if self.attached >= 0 {
                let on = self.attached == 2;
                if let Err(e) = usb::soft_connect(on) {
                    say!("USB: {}: {e}", if on { "connect" } else { "disconnect" });
                }
            }
        }
        changed
    }

    /// One failed read is not a cable change, and would hold off deep sleep and the empty
    /// battery until the next read. But no old offer: after 10 s unreadable the charger drops it.
    fn take(&mut self, (attached, offer): (i32, Option<u8>)) -> bool {
        self.offer = offer;
        self.again = attached < 0 && self.attached >= 0;
        if self.again || attached == self.attached {
            return false;
        }
        if self.attached == UNKNOWN && attached >= 0 {
            self.at_start = Some(attached == 2);
        }
        self.attached = attached;
        true
    }
}

impl Port {
    fn open() -> Option<Port> {
        let chip = Tusb320::open()?;
        if chip.take_back() {
            say("USB-C: Rd and Rp were off, left so by a crash: on again");
        }
        let known = chip.is_known();
        Some(Port { chip, known, device_only: DeviceOnly::default(), irq: None })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_read_is_no_change() {
        let mut cable = Cable::open(false);
        assert!(cable.take((2, Some(0x10))));
        assert_eq!((cable.attached, cable.offer, cable.at_start), (2, Some(0x10), Some(true)));
        assert!(!cable.is_due(false, false, true));
        // Again on the beat, without the old offer.
        assert!(!cable.take((-1, None)));
        assert_eq!((cable.attached, cable.offer), (2, None));
        assert!(cable.is_due(false, false, true) && !cable.is_due(false, false, false));
        assert!(!cable.take((2, Some(0x10))) && !cable.is_due(false, false, true));
        assert!(cable.take((0, None)));
        assert_eq!((cable.attached, cable.at_start), (0, Some(true)));
    }

    #[test]
    fn unreadable_from_the_start() {
        let mut cable = Cable::open(false);
        assert!(cable.take((-1, None)) && !cable.take((-1, None)));
        assert!(!cable.is_due(false, false, true));
        assert!(cable.take((0, None)));
        assert_eq!(cable.at_start, None);
    }

    #[test]
    fn without_a_controller_the_charger_says_it() {
        let cable = Cable::open(false);
        assert!(cable.is_due(false, true, false) && cable.is_due(true, false, false));
        assert!(!cable.polled() && cable.due() == f64::INFINITY);
    }

    #[test]
    fn a_cable_that_came_later_was_not_there_at_the_start() {
        let mut cable = Cable::open(false);
        assert!(cable.take((0, None)) && cable.take((2, None)));
        assert_eq!(cable.at_start, Some(false));
    }
}
