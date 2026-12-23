// SPDX-License-Identifier: MIT
//! What a USB-C source offers, on the models without a USB-C chip: the voltage on the CC1
//! and CC2 lines, measured by the SoC's ADC. The plug's way round decides which has it.

/// Both lines in mV.
pub fn read() -> [Option<u16>; 2] {
    [5, 6].map(|channel| crate::read_file(&format!("/sys/bus/iio/devices/iio:device0/in_voltage{channel}_raw"))?.parse().ok().map(millivolts))
}

/// 12 bits for 3.3 V.
fn millivolts(raw: u16) -> u16 {
    (u32::from(raw) * 3300 / 4096) as u16
}

/// The offer in mA, with stock's limits; None when neither line has a valid one.
pub fn offered_ma(lines: [Option<u16>; 2]) -> Option<u16> {
    lines.into_iter().flatten().filter_map(line_ma).max()
}

fn line_ma(mv: u16) -> Option<u16> {
    match mv {
        250..660 => Some(500),
        660..1230 => Some(1500),
        1230..2040 => Some(3000),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_adcs_range() {
        assert_eq!([0, 2048, 4095].map(millivolts), [0, 1650, 3299]);
    }

    /// USB-C's own values: Rd is 5.1 kohm, the source gives 80, 180 or 330 uA.
    #[test]
    fn a_source_of_each_kind() {
        assert_eq!([408, 918, 1683].map(line_ma), [Some(500), Some(1500), Some(3000)]);
    }

    #[test]
    fn the_limits_of_each_offer() {
        let ma = [0, 249, 250, 659, 660, 1229, 1230, 2039, 2040, 3299].map(line_ma);
        assert_eq!(ma, [None, None, Some(500), Some(500), Some(1500), Some(1500), Some(3000), Some(3000), None, None]);
    }

    #[test]
    fn either_line_may_have_the_offer() {
        assert_eq!(offered_ma([Some(1683), Some(4)]), Some(3000));
        assert_eq!(offered_ma([Some(4), Some(918)]), Some(1500));
        assert_eq!(offered_ma([None, Some(408)]), Some(500));
        assert_eq!(offered_ma([Some(4), Some(4)]), None);
        assert_eq!(offered_ma([None, None]), None);
    }
}
