// SPDX-License-Identifier: MIT
//! The cable and the charger of every model but the BI 40X. Its BQ24075 has no bus, only
//! pins. The kernel makes the cable's and the charging pin keys of the wake-up device, so a
//! change comes as an event.

use crate::charging::Charge;
use crate::sys;
use std::fs::File;

/// As the USB-C chip of the BI 40X says it: nothing attached, or we are the device.
pub fn attached(lines: &File) -> i32 {
    match sys::key_down(lines, sys::KEY_CONNECT) {
        None => -1,
        Some(false) => 0,
        Some(true) => 2,
    }
}

pub fn charge(lines: &File) -> Option<Charge> {
    Some(charge_from(sys::key_down(lines, sys::KEY_CONNECT)?, sys::key_down(lines, sys::KEY_BATTERY)?))
}

fn charge_from(cable: bool, charging: bool) -> Charge {
    Charge { state: if cable && charging { 2 } else { 0 }, power: cable }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn charging_only_with_a_cable() {
        assert_eq!(charge_from(false, false), Charge { state: 0, power: false });
        assert_eq!(charge_from(false, true), Charge { state: 0, power: false });
        assert_eq!(charge_from(true, false), Charge { state: 0, power: true });
        assert_eq!(charge_from(true, true), Charge { state: 2, power: true });
    }
}
