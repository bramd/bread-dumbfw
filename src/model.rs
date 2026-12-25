// SPDX-License-Identifier: MIT
//! The reader's model and what drives its cells, from its EEPROM. The record is described in
//! device/drivers/hardware.md.

/// By the record's number, from 1, with the number of cells.
pub const MODELS: [(&str, u8); 7] = [
    ("_APHBT20", 20),
    ("_APHQT40", 40),
    ("_HWBT20", 20),
    ("_HWQT40", 40),
    ("_NLSBR20", 20),
    ("_HWBI40", 40),
    ("_HWBI20", 20),
];

/// The EEPROM's contents, unchecked.
pub fn record() -> Option<Vec<u8>> {
    ["/sys/bus/nvmem/devices/0-00500/nvmem", "/sys/bus/i2c/devices/0-0050/eeprom"]
        .iter()
        .find_map(|path| std::fs::read(path).ok())
}

/// The model's name, or `None` if the record is damaged or unknown.
pub fn name(record: &[u8]) -> Option<&'static str> {
    let record = record.get(..72)?;
    if record[..4] != 0xbeadcafe_u32.to_le_bytes() || record[60..64] != checksum(&record[..60]).to_le_bytes() || record[4] != 0 {
        return None;
    }
    let (name, cells) = MODELS.get(usize::from(record[7]).checked_sub(1)?)?;
    (record[5] == *cells).then_some(name)
}

/// What drives the cells, as the display driver wants it. The wrong one could harm them, so
/// anything unclear is `None`.
pub fn cell_type(record: &[u8], cmdline: &str) -> Option<&'static str> {
    name(record)?;
    match record[68] {
        0 => Some("KGS_HV513"),
        1 => Some("KGS_HV509"),
        // Never filled in, as on a Mantis: what the bootloader chose.
        255 => {
            let chosen: Vec<_> = cmdline.split_whitespace().filter_map(|w| w.strip_prefix("cells_model=")).collect();
            match chosen[..] {
                ["KGS_HV513"] => Some("KGS_HV513"),
                ["KGS_HV509"] => Some("KGS_HV509"),
                _ => None,
            }
        }
        _ => None,
    }
}

/// CRC-32 without the usual inversion at the end.
fn checksum(data: &[u8]) -> u32 {
    data.iter().fold(!0, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |crc, _| if crc & 1 == 1 { (crc >> 1) ^ 0xedb88320 } else { crc >> 1 })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_checksum(mut record: Vec<u8>) -> Vec<u8> {
        let sum = checksum(&record[..60]);
        record[60..64].copy_from_slice(&sum.to_le_bytes());
        record
    }

    fn made(model: u8, cells: u8, cell_type: u8) -> Vec<u8> {
        let mut record = vec![0; 128];
        record[..8].copy_from_slice(&[0xfe, 0xca, 0xad, 0xbe, 0, cells, 0, model]);
        record[68] = cell_type;
        with_checksum(record)
    }

    #[test]
    fn checksum_as_published() {
        assert_eq!(!checksum(b"123456789"), 0xcbf43926);
    }

    #[test]
    fn models() {
        assert_eq!(name(&made(6, 40, 0)), Some("_HWBI40"));
        assert_eq!(name(&made(1, 20, 0)), Some("_APHBT20"));
        assert_eq!(name(&made(6, 20, 0)), None);
        assert_eq!(name(&made(0, 20, 0)), None);
        assert_eq!(name(&made(8, 20, 0)), None);
        assert_eq!(name(&made(6, 40, 0)[..71]), None);
        for at in [30, 63] {
            let mut damaged = made(6, 40, 0);
            damaged[at] ^= 1;
            assert_eq!(name(&damaged), None, "byte {at}");
        }
        // The magic and the format count too, also when the checksum is right.
        for at in [0, 4] {
            let mut other = made(6, 40, 0);
            other[at] ^= 1;
            assert_eq!(name(&with_checksum(other)), None, "byte {at}");
        }
    }

    #[test]
    fn cell_types() {
        let mantis = made(2, 40, 255);
        assert_eq!(cell_type(&made(6, 40, 0), "cells_model=KGS_HV509"), Some("KGS_HV513"));
        assert_eq!(cell_type(&made(6, 40, 1), ""), Some("KGS_HV509"));
        assert_eq!(cell_type(&made(6, 40, 2), "cells_model=KGS_HV513"), None);
        assert_eq!(cell_type(&made(6, 20, 0), ""), None);
        assert_eq!(cell_type(&made(6, 40, 0)[..71], ""), None);
        assert_eq!(cell_type(&mantis, "quiet cells_model=KGS_HV513 ro\n"), Some("KGS_HV513"));
        assert_eq!(cell_type(&mantis, "cells_model=KGS_HV509"), Some("KGS_HV509"));
        assert_eq!(cell_type(&mantis, "quiet"), None);
        assert_eq!(cell_type(&mantis, "cells_model=HW_HV509"), None);
        assert_eq!(cell_type(&mantis, "cells_model=KGS_HV513 cells_model=KGS_HV513"), None);
    }
}
