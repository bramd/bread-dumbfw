// SPDX-License-Identifier: MIT
//! Has the chip's WiFi half sleep.

use super::firmware::status;
use super::sdio::{poll, reg, Sdio, CMD_ANSWERED, CMD_PORT};
use std::time::{Duration, Instant};

/// lrdmwl's host_int_enable: data and command port, both ways.
const INT_ALL: u8 = 0xc3;
const TYPE_CMD: u16 = 1;
const TYPE_EVENT: u16 = 3;
const CMD_DEEPSLEEP: u16 = 0x1209;
const CMD_ANSWER: u16 = 0x8000;
/// Events read before a command's answer, at most.
const EVENTS_MAX: usize = 8;

/// WiFi is never used, but its firmware runs once loaded. This sends it the command
/// Laird's driver sends a second after WiFi falls idle: deep sleep (lrdmwl's
/// HOSTCMD_CMD_DEEPSLEEP). Bluetooth goes on, over the serial port. Gives the firmware's
/// result, 0 when it took the command.
pub fn deep_sleep(sdio: &mut dyn Sdio) -> Result<u16, String> {
    // The firmware only reports an answer through a status bit the host allows, as
    // lrdmwl does before its first command; taken back afterwards, so nothing is pending.
    sdio.write(reg::INT_MASK, INT_ALL).map_err(|e| format!("mask: {e}"))?;
    let result = command(sdio, CMD_DEEPSLEEP, &[1]);
    let _ = sdio.write(reg::INT_MASK, 0);
    result
}

/// Sends a command to WiFi's firmware and waits for its answer: the firmware's result.
fn command(sdio: &mut dyn Sdio, code: u16, body: &[u8]) -> Result<u16, String> {
    // A status left over from the boot loader: read once, which clears it.
    sdio.read(reg::INT_STATUS).map_err(|e| format!("status: {e}"))?;
    // A 4-byte SDIO header (whole length, type), then the command: code, length, sequence
    // number, MAC id, result, and its one byte, 1 = enter.
    let mut block = vec![0u8; 256];
    block[0..2].copy_from_slice(&256u16.to_le_bytes());
    block[2..4].copy_from_slice(&TYPE_CMD.to_le_bytes());
    block[4..6].copy_from_slice(&code.to_le_bytes());
    block[6..8].copy_from_slice(&(8 + body.len() as u16).to_le_bytes());
    block[8] = 1;
    block[12..12 + body.len()].copy_from_slice(body);
    sdio.send(CMD_PORT, &block).map_err(|e| format!("sending: {e}"))?;
    let begin = Instant::now();
    let mut events = 0;
    loop {
        // The length too: an answer whose status bit was missed still has one.
        let mut seen = 0u8;
        let waited = poll("answer", Duration::from_secs(2).saturating_sub(begin.elapsed()), || {
            let status = sdio.read(reg::INT_STATUS)?;
            let len = u16::from_le_bytes([sdio.read(reg::CMD_LEN_0)?, sdio.read(reg::CMD_LEN_1)?]) as usize;
            seen |= status;
            Ok((status & CMD_ANSWERED != 0 || len > 0).then_some(len))
        });
        let len = waited.map_err(|e| {
            let card = sdio.read(reg::CARD_STATUS).map_or("?".into(), |c| format!("{c:02x}"));
            format!("{e}; status bits seen {seen:02x}, card {card}, firmware {:04x?}", status(sdio).ok())
        })?;
        if !(12..=4096).contains(&len) {
            return Err(format!("answer of {len} bytes"));
        }
        let mut answer = vec![0u8; len.next_multiple_of(256)];
        sdio.recv(CMD_PORT, &mut answer).map_err(|e| format!("reading the answer: {e}"))?;
        let word = |at: usize| u16::from_le_bytes([answer[at], answer[at + 1]]);
        match (word(2), word(4)) {
            (TYPE_CMD, answered) if answered == code | CMD_ANSWER => return Ok(word(10)),
            // An event the firmware had waiting; the answer comes after it. Not forever:
            // the same event read again and again would keep Bluetooth from starting.
            (TYPE_EVENT, _) if events < EVENTS_MAX && begin.elapsed() < Duration::from_secs(2) => events += 1,
            (TYPE_EVENT, _) => return Err(format!("only events, {} of them", events + 1)),
            (kind, code) => return Err(format!("unexpected answer: type {kind}, code {code:04x}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::sdio::testing::SdioRom;
    use super::*;

    fn answer(kind: u16, code: u16, result: u16) -> Vec<u8> {
        let mut a = vec![0u8; 13];
        a[2..4].copy_from_slice(&kind.to_le_bytes());
        a[4..6].copy_from_slice(&code.to_le_bytes());
        a[10..12].copy_from_slice(&result.to_le_bytes());
        a
    }

    #[test]
    fn wifi_deep_sleep_after_an_event() {
        let mut chip = SdioRom { answers: vec![answer(TYPE_EVENT, 5, 0), answer(TYPE_CMD, 0x9209, 0)], ..Default::default() };
        assert_eq!(deep_sleep(&mut chip), Ok(0));
        let c = &chip.commands[0];
        assert_eq!((c.len(), &c[..13]), (256, &[0, 1, 1, 0, 0x09, 0x12, 9, 0, 1, 0, 0, 0, 1][..]));
        let mut chip = SdioRom { answers: vec![answer(TYPE_CMD, 0x9209, 2)], ..Default::default() };
        assert_eq!(deep_sleep(&mut chip), Ok(2));
        let mut silent = SdioRom::default();
        assert!(deep_sleep(&mut silent).unwrap_err().starts_with("answer: timeout; status bits seen 00"));
        // The mask is given for the command and taken back after.
        assert_eq!(silent.regs[&reg::INT_MASK], 0);
        // A firmware that only sends events doesn't keep Bluetooth waiting.
        let mut chatty = SdioRom { answers: vec![answer(TYPE_EVENT, 5, 0); EVENTS_MAX + 2], ..Default::default() };
        assert_eq!(deep_sleep(&mut chatty), Err(format!("only events, {} of them", EVENTS_MAX + 1)));
        assert_eq!(chatty.regs[&reg::INT_MASK], 0);
    }
}
