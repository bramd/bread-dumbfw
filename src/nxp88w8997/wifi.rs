// SPDX-License-Identifier: MIT
//! Has the chip's WiFi half sleep.

use super::firmware::status;
use super::sdio::{poll, reg, Sdio, BUSY, CMD_PORT};
use std::time::{Duration, Instant};

/// lrdmwl's host_int_enable: data and command port, both ways.
const INT_ALL: u8 = 0xc3;
const TYPE_CMD: u16 = 1;
const TYPE_EVENT: u16 = 3;
const CMD_DEEPSLEEP: u16 = 0x1209;
const DEEPSLEEP_ANSWER: u16 = CMD_DEEPSLEEP | 0x8000;
/// Events read before a command's answer, at most.
const EVENTS_MAX: usize = 8;

/// Sends WiFi's half of the firmware to deep sleep, as Laird's driver (lrdmwl,
/// HOSTCMD_CMD_DEEPSLEEP) does a second after WiFi falls idle. Bluetooth goes on, over the
/// serial port. Gives the firmware's result, 0 when it took the command.
pub fn deep_sleep(sdio: &mut dyn Sdio) -> Result<u16, String> {
    // As lrdmwl does before its first command: the firmware only reports an answer the host
    // allows. Taken back afterwards, so nothing is pending.
    sdio.write(reg::INT_MASK, INT_ALL).map_err(|e| format!("mask: {e}"))?;
    let result = command(sdio);
    let _ = sdio.write(reg::INT_MASK, 0);
    result
}

/// Sends the command and waits for its answer: the firmware's result.
fn command(sdio: &mut dyn Sdio) -> Result<u16, String> {
    // Reading clears what the boot loader left, so that the log has only this command's bits.
    sdio.read(reg::INT_STATUS).map_err(|e| format!("status: {e}"))?;
    // The SDIO header (whole length, type), then the command: code, length, sequence number
    // and MAC id, result, 1 = enter.
    let mut block = [0u8; 256];
    for (to, word) in block.chunks_exact_mut(2).zip([256, TYPE_CMD, CMD_DEEPSLEEP, 9, 1, 0, 1]) {
        to.copy_from_slice(&word.to_le_bytes());
    }
    sdio.send(CMD_PORT, &block).map_err(|e| format!("sending: {e}"))?;
    let begin = Instant::now();
    let mut events = 0;
    loop {
        // The length tells, not the status bit, which can be missed.
        let mut seen = 0u8;
        let waited = poll("answer", Duration::from_secs(2).saturating_sub(begin.elapsed()), BUSY, || {
            seen |= sdio.read(reg::INT_STATUS)?;
            let len = u16::from_le_bytes([sdio.read(reg::CMD_LEN_0)?, sdio.read(reg::CMD_LEN_1)?]) as usize;
            Ok((len > 0).then_some(len))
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
            (TYPE_CMD, DEEPSLEEP_ANSWER) => return Ok(word(10)),
            // An event the firmware had waiting; the answer comes after it. Not forever:
            // the same event read again and again would keep Bluetooth from starting.
            (TYPE_EVENT, _) if events < EVENTS_MAX => events += 1,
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
    fn wifi_deep_sleep() {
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

    #[test]
    fn wifi_answers_of_any_length_without_the_status_bit() {
        for len in [12, 256, 257, 4096] {
            let mut answers = vec![answer(TYPE_EVENT, 5, 0), answer(TYPE_CMD, 0x9209, 0)];
            answers[0].resize(300, 0);
            answers[1].resize(len, 0);
            let mut chip = SdioRom { answers, no_status: true, ..Default::default() };
            assert_eq!(deep_sleep(&mut chip), Ok(0), "{len} bytes");
        }
    }

    #[test]
    fn wifi_answers_that_make_no_sense() {
        for (wrong, error) in [
            (answer(TYPE_CMD, 0x9210, 0), "unexpected answer: type 1, code 9210"),
            (vec![0; 11], "answer of 11 bytes"),
            (vec![0; 4097], "answer of 4097 bytes"),
        ] {
            let mut chip = SdioRom { answers: vec![wrong], ..Default::default() };
            assert_eq!(deep_sleep(&mut chip), Err(error.into()));
        }
    }
}
