// SPDX-License-Identifier: MIT
//! The chip's firmware, and loading it over SDIO.
//!
//! An image is a row of blocks: a 16-byte header (command, address, payload
//! length, checksum; little-endian) and the payload. The last block has command 4. The
//! chip's boot loader asks for the pieces by length; with bit 0 set it wants the last piece
//! again, because the checksum was wrong.

use super::sdio::{poll, reg, Sdio, BUSY, DATA_PORT};
use std::io;
use std::time::{Duration, Instant};

const FIRMWARE_READY: u16 = 0xfedc;
const MAX_WANTED: usize = 2312;
const HEADER: usize = 16;
const CMD_LAST: u32 = 4;
/// Opens the images that hold WiFi and Bluetooth together; its length field is not a payload.
const CMD_COMBINED: u32 = 7;

fn word(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(data[at..at + 4].try_into().unwrap())
}

/// A checked firmware image, with the offsets where its headers and payloads start.
pub struct Image {
    data: Vec<u8>,
    starts: Vec<usize>,
}

impl Image {
    pub fn parse(data: Vec<u8>) -> Result<Image, String> {
        let mut starts = Vec::new();
        let mut at = 0;
        let mut command = 0;
        while at < data.len() {
            if data.len() - at < HEADER {
                return Err(format!("cut off in the header at {at}"));
            }
            command = word(&data, at);
            let payload = if command == CMD_COMBINED { 0 } else { word(&data, at + 8) as usize };
            if command == 0 || command > 0xff || payload > data.len() - at - HEADER {
                return Err(format!("no firmware block at {at}"));
            }
            starts.push(at);
            at += HEADER;
            if payload > 0 {
                starts.push(at);
                at += payload;
            }
        }
        if command != CMD_LAST {
            return Err("no closing block".into());
        }
        Ok(Image { data, starts })
    }

    /// The length of the header or payload from `at` on.
    fn piece(&self, at: usize) -> usize {
        let next = self.starts.partition_point(|&s| s <= at);
        self.starts.get(next).copied().unwrap_or(self.data.len()) - at
    }
}

#[derive(Debug, Default)]
pub struct Loaded {
    pub bytes: usize,
    pub pieces: usize,
    /// Pieces sent again: the chip reported a wrong checksum.
    pub resent: usize,
    /// Requests for another length than the image's own layout.
    pub odd_lengths: usize,
    /// Waiting until the chip takes data and says how much, sending it, and
    /// waiting for the firmware to start.
    pub waited: Duration,
    pub sent: Duration,
    pub started: Duration,
}

const MAX_RESENT: usize = 50;
const MAX_LOAD: Duration = Duration::from_secs(60);

pub fn status(sdio: &mut dyn Sdio) -> io::Result<u16> {
    Ok(u16::from_le_bytes([sdio.read(reg::FW_STATUS_0)?, sdio.read(reg::FW_STATUS_1)?]))
}

/// Loads an image through the SDIO boot loader and waits until it runs.
pub fn load(sdio: &mut dyn Sdio, image: &Image) -> Result<Loaded, String> {
    let begin = Instant::now();
    if status(sdio).map_err(|e| format!("firmware status: {e}"))? == FIRMWARE_READY {
        return Err("the chip already runs firmware".into());
    }
    // What mwifiex and stock's driver set before loading: one data port, and status bits
    // that clear themselves.
    for (addr, bits) in [
        (reg::CONFIG_2_1, 0x01),
        (reg::CMD_CONFIG_0, 0x04),
        (reg::CMD_CONFIG_1, 0x01),
        (reg::INT_RESET, 0xff),
        (reg::MISC_CONFIG, 0x10),
    ] {
        let set = sdio.read(addr).and_then(|v| sdio.write(addr, v | bits));
        set.map_err(|e| format!("setting register {addr:02x}: {e}"))?;
    }
    let mut stats = Loaded::default();
    let mut next = 0;
    let mut last = 0..0;
    let second = Duration::from_secs(1);
    // Like mwifiex, no look at the length register after the last block: the firmware
    // that starts then may use it for something else.
    while next < image.data.len() {
        let at = format!("at {next} of {}", image.data.len());
        if begin.elapsed() > MAX_LOAD {
            return Err(format!("too slow, {at}: {stats:?}"));
        }
        let waiting = Instant::now();
        poll(&format!("ready for data {at}"), second, BUSY, || {
            Ok((sdio.read(reg::CARD_STATUS)? & 0x09 == 0x09).then_some(()))
        })?;
        let wanted = poll(&format!("length wanted {at}"), second, BUSY, || {
            let len = u16::from_le_bytes([sdio.read(reg::WANTED_0)?, sdio.read(reg::WANTED_1)?]) as usize;
            Ok((len > 0).then_some(len))
        })?;
        let again = wanted & 1 == 1 && !last.is_empty();
        if wanted & !1 > MAX_WANTED {
            return Err(format!("chip wants {wanted} bytes {at}"));
        }
        let range = if again {
            stats.resent += 1;
            if stats.resent > MAX_RESENT {
                return Err(format!("too many errors {at}: {stats:?}"));
            }
            last.clone()
        } else {
            let len = wanted & !1;
            if len != image.piece(next) {
                stats.odd_lengths += 1;
            }
            next..(next + len).min(image.data.len())
        };
        let mut block = image.data[range.clone()].to_vec();
        block.resize(block.len().next_multiple_of(256), 0);
        stats.waited += waiting.elapsed();
        let sending = Instant::now();
        if let Err(e) = sdio.send(DATA_PORT, &block) {
            let _ = sdio.write(reg::CONFIG, 0x04); // end the broken transfer
            return Err(format!("sending {at}: {e}"));
        }
        stats.sent += sending.elapsed();
        stats.pieces += 1;
        next = range.end;
        last = range;
    }
    stats.bytes = next;
    let starting = Instant::now();
    let mut last_status = 0;
    poll("firmware start", Duration::from_secs(10), Duration::ZERO, || {
        last_status = status(sdio)?;
        Ok((last_status == FIRMWARE_READY).then_some(()))
    })
    .map_err(|e| format!("{e}, status {last_status:04x}, {stats:?}"))?;
    stats.started = starting.elapsed();
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::super::sdio::testing::SdioRom;
    use super::*;

    fn image_bytes(payloads: &[usize], combined: bool) -> Vec<u8> {
        let mut v = Vec::new();
        let mut block = |cmd: u32, len: u32, payload: usize| {
            for w in [cmd, 0x1000, len, 0] {
                v.extend_from_slice(&w.to_le_bytes());
            }
            v.extend((0..payload).map(|i| (i * 7) as u8));
        };
        if combined {
            block(7, 3, 0);
        }
        for &p in payloads {
            block(1, p as u32, p);
        }
        block(4, 0, 0);
        v
    }

    #[test]
    fn image_layout_is_checked() {
        let good = image_bytes(&[2048, 100], true);
        let image = Image::parse(good.clone()).unwrap();
        assert_eq!(image.starts, [0, 16, 32, 2080, 2096, 2196]);
        assert_eq!([image.piece(0), image.piece(16), image.piece(32), image.piece(2196)], [16, 16, 2048, 16]);
        let error = |data: &[u8]| Image::parse(data.to_vec()).err().unwrap();
        assert_eq!(error(&good[..good.len() - 1]), "cut off in the header at 2196");
        assert_eq!(error(&good[..good.len() - 16]), "no closing block");
        assert_eq!(error(&good[..2100]), "no firmware block at 2080");
        assert_eq!(error(&[]), "no closing block");
        assert_eq!(error(b"<html>this is not firmware</html>"), "no firmware block at 0");
    }

    #[test]
    fn sdio_load_with_errors() {
        let data = image_bytes(&[2048, 300], true);
        let image = Image::parse(data.clone()).unwrap();
        let rom = || SdioRom { image: data.clone(), wanted: vec![16, 16, 2048, 16, 300, 16], ..Default::default() };
        // Bits already set in the registers stay.
        let regs = [reg::CONFIG_2_1, reg::CMD_CONFIG_0, reg::CMD_CONFIG_1, reg::INT_RESET, reg::MISC_CONFIG];
        let mut chip = SdioRom { bad: vec![1, 4, 5], regs: regs.map(|r| (r, 0x20)).into(), ..rom() };
        let stats = load(&mut chip, &image).unwrap();
        assert_eq!(chip.got, data);
        assert_eq!((stats.resent, stats.pieces, stats.odd_lengths), (3, 9, 0));
        assert_eq!(regs.map(|r| chip.regs[&r]), [0x21, 0x24, 0x21, 0xff, 0x30]);
        // Loaders that take a header and its payload in one go work too.
        let mut chip = SdioRom { wanted: vec![16, 2064, 316, 16], ..rom() };
        assert_eq!(load(&mut chip, &image).unwrap().odd_lengths, 2);
        assert_eq!(chip.got, data);
        assert_eq!(load(&mut chip, &image).unwrap_err(), "the chip already runs firmware");
    }

    #[test]
    fn sdio_load_gives_up() {
        let data = image_bytes(&[2048, 300], true);
        let image = Image::parse(data.clone()).unwrap();
        let rom = || SdioRom { image: data.clone(), wanted: vec![16, 16, 2048, 16, 300, 16], ..Default::default() };
        // The same block wrong each time.
        let mut chip = SdioRom { bad: (3..100).collect(), ..rom() };
        assert!(load(&mut chip, &image).unwrap_err().starts_with("too many errors at 2080 of 2412"));
        assert_eq!(chip.sends, 3 + MAX_RESENT);
        // The largest block may be wrong once too.
        let largest = image_bytes(&[MAX_WANTED], false);
        let mut chip = SdioRom { image: largest.clone(), wanted: vec![16, MAX_WANTED, 16], bad: vec![2], ..Default::default() };
        assert_eq!(load(&mut chip, &Image::parse(largest).unwrap()).unwrap().resent, 1);
        // No more blocks after one it refuses.
        let mut chip = SdioRom { refuses_after: Some(2), ..rom() };
        assert_eq!(load(&mut chip, &image).unwrap_err(), "ready for data at 32 of 2412: timeout");
        assert_eq!(chip.sends, 2);
        // A transfer that fails is ended on the chip's side too.
        let mut chip = SdioRom { fails_at: Some(2), ..rom() };
        assert!(load(&mut chip, &image).unwrap_err().starts_with("sending at 16 of 2412: "));
        assert_eq!((chip.sends, chip.regs[&reg::CONFIG]), (2, 0x04));
        let mut chip = SdioRom { wanted: vec![16, 4096], ..rom() };
        assert_eq!(load(&mut chip, &image).unwrap_err(), "chip wants 4096 bytes at 16 of 2412");
    }
}
