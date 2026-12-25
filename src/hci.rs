// SPDX-License-Identifier: MIT
//! Bluetooth HCI: the reset that shows a chip answers, straight over its serial port (H4)
//! before the kernel gets that, and the commands the logs know.

use crate::uart::Uart;
use std::time::{Duration, Instant};

/// Command opcodes, group << 10 | command.
pub mod op {
    pub const READ_LE_HOST: u16 = 0x0c6c;
    pub const READ_FEATURES: u16 = 0x1003;
    pub const READ_BUFFERS: u16 = 0x1005;
    pub const READ_ADDRESS: u16 = 0x1009;
}

const RESET: [u8; 4] = [1, 0x03, 0x0c, 0];

/// Command Complete for the reset, without error. Byte 3, how many commands the chip takes, may vary.
fn is_done(answer: &[u8]) -> bool {
    answer[..3] == [4, 0x0e, 4] && answer[4..] == [0x03, 0x0c, 0]
}

/// Resets Bluetooth, again until it answers; returns whether it took more than one try.
pub fn reset(uart: &mut dyn Uart, limit: Duration) -> Result<bool, String> {
    uart.discard_input();
    let begin = Instant::now();
    let mut input = Vec::new();
    for attempt in 1.. {
        uart.write(&RESET).map_err(|e| format!("write: {e}"))?;
        let sent = Instant::now();
        while let Some(left) = Duration::from_millis(100).checked_sub(sent.elapsed()) {
            // Only what may be the start of an answer, however much noise comes.
            input.drain(..input.len().saturating_sub(6));
            let mut part = [0u8; 256];
            let n = uart.read(&mut part, left.as_millis() as u64 + 1).map_err(|e| format!("read: {e}"))?;
            input.extend_from_slice(&part[..n]);
            if input.windows(7).any(is_done) {
                return Ok(attempt > 1);
            }
        }
        if begin.elapsed() > limit {
            break;
        }
    }
    Err(format!("no answer to a reset, last {input:02x?}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::io;

    const DONE: [u8; 7] = [4, 0x0e, 4, 1, 0x03, 0x0c, 0];

    /// Answers each command with the next canned bytes, a few at a time.
    struct Canned {
        answers: VecDeque<Vec<u8>>,
        out: VecDeque<u8>,
        sent: Vec<Vec<u8>>,
    }

    impl Canned {
        fn new<const N: usize>(answers: [Vec<u8>; N]) -> Self {
            Canned { answers: answers.into(), out: VecDeque::new(), sent: vec![] }
        }
    }

    impl Uart for Canned {
        fn read(&mut self, buf: &mut [u8], timeout_ms: u64) -> io::Result<usize> {
            if self.out.is_empty() {
                std::thread::sleep(Duration::from_millis(timeout_ms));
            }
            let n = self.out.len().min(buf.len()).min(4);
            buf[..n].iter_mut().for_each(|b| *b = self.out.pop_front().unwrap());
            Ok(n)
        }
        fn write(&mut self, data: &[u8]) -> io::Result<()> {
            self.sent.push(data.to_vec());
            self.out.extend(self.answers.pop_front().unwrap_or_default());
            Ok(())
        }
        fn discard_input(&mut self) {
            self.out.clear();
        }
    }

    #[test]
    fn reset_until_an_answer() {
        let limit = Duration::from_secs(10);
        let mut port = Canned::new([DONE.to_vec()]);
        assert_eq!(reset(&mut port, limit), Ok(false));
        let mut port = Canned::new([vec![], DONE.to_vec()]);
        assert_eq!(reset(&mut port, limit), Ok(true));
        assert_eq!(port.sent, [RESET; 2]);
        // The answer to the first try comes in two parts, the last one late.
        let mut port = Canned::new([DONE[..5].to_vec(), DONE[5..].to_vec()]);
        assert_eq!(reset(&mut port, limit), Ok(true));
        assert_eq!(reset(&mut Canned::new([]), Duration::ZERO), Err("no answer to a reset, last []".into()));
    }

    #[test]
    fn what_came_before_the_reset_does_not_count() {
        let mut port = Canned::new([]);
        port.out.extend(DONE);
        assert!(reset(&mut port, Duration::ZERO).is_err());
    }

    #[test]
    fn only_its_own_answer_counts() {
        // Noise, another event, and the answer to another command.
        let mut bytes = vec![0, 0xff, 4, 0x10, 1, 0x42, 4, 0x0e, 4, 1, 0x01, 0x10, 0];
        assert!(reset(&mut Canned::new([bytes.clone()]), Duration::ZERO).is_err());
        bytes.extend([4, 0x0e, 4, 5, 0x03, 0x0c, 0]);
        assert_eq!(reset(&mut Canned::new([bytes]), Duration::ZERO), Ok(false));
        let refused = vec![4, 0x0e, 4, 1, 0x03, 0x0c, 0x0c];
        assert!(reset(&mut Canned::new([refused]), Duration::ZERO).unwrap_err().ends_with("0c, 0c]"));
    }
}
