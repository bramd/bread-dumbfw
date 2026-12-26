// SPDX-License-Identifier: MIT
//! The log: in memory, in the kernel's log for a serial console, and from time to time on the
//! stick, with the kernel's own lines.

use crate::{append_file, now, sys};
use std::fs::OpenOptions;
use std::io::Write;
use std::sync::Mutex;

struct Log {
    tag: &'static str,
    to_stderr: bool,
    text: String,
}

static LOG: Mutex<Log> = Mutex::new(Log { tag: "dumbfw", to_stderr: false, text: String::new() });
const LOG_MAX: usize = 1024 * 1024; // lines past this are lost: days of gauge and wake-up lines

pub fn log_to(tag: &'static str, to_stderr: bool) {
    let mut log = LOG.lock().unwrap();
    (log.tag, log.to_stderr) = (tag, to_stderr);
}

pub fn say(line: &str) {
    let mut log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    let entry = format!("[{:8.3}] {line}\n", now());
    if log.text.len() + entry.len() < LOG_MAX {
        log.text.push_str(&entry);
    }
    if let Ok(mut k) = OpenOptions::new().write(true).open("/dev/kmsg") {
        let _ = k.write_all(format!("{}: {line}\n", log.tag).as_bytes());
    }
    if log.to_stderr {
        eprintln!("{}: {line}", log.tag);
    }
}

#[macro_export]
macro_rules! say {
    ($($arg:tt)*) => { $crate::say(&format!($($arg)*)) };
}

/// Lines that anyone in range can cause over and over: each once a minute at most, then how
/// often it came meanwhile. Few kinds at a time: past that many, new ones are left out.
struct Seldom(Vec<(String, f64, u32)>);
static SELDOM: Mutex<Seldom> = Mutex::new(Seldom(Vec::new()));
const SELDOM_KINDS: usize = 32;
const SELDOM_EVERY: f64 = 60.0;

impl Seldom {
    /// What to log now that `line` came.
    fn next(&mut self, line: &str, now: f64) -> Vec<String> {
        let mut out = Vec::new();
        self.0.retain(|(l, said, more)| {
            let keep = now - said < SELDOM_EVERY;
            if !keep && *more > 0 {
                out.push(format!("{l} ({more} times more in a minute)"));
            }
            keep
        });
        match self.0.iter().position(|(l, ..)| l == line) {
            Some(i) => self.0[i].2 += 1,
            None if self.0.len() >= SELDOM_KINDS => {}
            None => {
                self.0.push((line.into(), now, 0));
                out.push(line.into());
            }
        }
        out
    }
}

pub fn say_seldom(line: &str) {
    let lines = SELDOM.lock().unwrap_or_else(|e| e.into_inner()).next(line, now());
    lines.iter().for_each(|l| say(l));
}

#[macro_export]
macro_rules! say_seldom {
    ($($arg:tt)*) => { $crate::say_seldom(&format!($($arg)*)) };
}

pub fn log_text() -> String {
    LOG.lock().unwrap_or_else(|e| e.into_inner()).text.clone()
}

/// The kernel's log is a ring: once full, old lines drop off the front, so a position in it
/// goes stale. The last lines saved find the place again; stamps alone don't, as the
/// reader's clock ticks in 10 ms and many lines share one. Everything if they are gone.
fn after<'a>(all: &'a str, anchor: &str) -> &'a str {
    match all.rfind(anchor) {
        Some(at) if !anchor.is_empty() => &all[at + anchor.len()..],
        _ => all,
    }
}

fn last_lines(text: &str, n: usize) -> &str {
    let start = text.trim_end_matches('\n').rmatch_indices('\n').nth(n - 1).map_or(0, |(i, _)| i + 1);
    &text[start..]
}

/// The kernel's log without the lines from `say`: those are in our own.
fn without_ours(kernel: &str) -> String {
    kernel.split_inclusive('\n').filter(|line| !line.contains("] dumbfw: ")).collect()
}

/// How far the session's log is on the stick, and how big the file was then.
#[derive(Default)]
struct Saved {
    size: u64,
    ours: usize,
    kernel: String,
}

static SAVED: Mutex<Saved> = Mutex::new(Saved { size: 0, ours: 0, kernel: String::new() });

impl Saved {
    /// What to add to a file of `size` bytes. One that isn't as we left it, so another stick
    /// or a deleted file, gets everything.
    fn next(&mut self, size: u64, title: &str, ours: &str, kernel: &str) -> String {
        let goes_on = size > 0 && size == self.size;
        if !goes_on {
            *self = Saved::default();
        }
        let more = if goes_on { " (continued)" } else { "" };
        let text = format!("\n==== dumbfw {title}{more} ====\n{}--- dmesg\n{}", &ours[self.ours..], after(kernel, &self.kernel));
        *self = Saved { size: size + text.len() as u64, ours: ours.len(), kernel: last_lines(kernel, 3).into() };
        text
    }
}

/// Adds the log to the file, only what is new since the last time in this session. Returns
/// whether that worked.
pub fn save_log(path: &str, title: &str) -> bool {
    let mut saved = SAVED.lock().unwrap_or_else(|e| e.into_inner());
    let size = std::fs::metadata(path).map_or(0, |m| m.len());
    let kernel = sys::kernel_log().unwrap_or_default();
    let text = saved.next(size, title, &log_text(), &without_ours(&String::from_utf8_lossy(&kernel)));
    // Cut off on a full or pulled stick: everything again next time.
    let result = append_file(path, text.as_bytes());
    if let Err(e) = &result {
        say!("log not saved: {e}");
        *saved = Saved::default();
    }
    result.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_seldom_line_is_said_once_a_minute_with_its_count() {
        let mut seldom = Seldom(Vec::new());
        assert_eq!(seldom.next("a", 0.0), ["a"]);
        assert_eq!(seldom.next("b", 10.0), ["b"]);
        assert!(seldom.next("a", 20.0).is_empty() && seldom.next("a", 59.0).is_empty());
        assert_eq!(seldom.next("a", 60.0), ["a (2 times more in a minute)", "a"]);
        // Nothing to add for one that came once.
        assert_eq!(seldom.next("c", 200.0), ["c"]);
    }

    #[test]
    fn too_many_kinds_of_seldom_lines_are_left_out() {
        let mut seldom = Seldom(Vec::new());
        let said = (0..100).filter(|i| !seldom.next(&i.to_string(), 0.0).is_empty()).count();
        assert_eq!((said, seldom.0.len()), (SELDOM_KINDS, SELDOM_KINDS));
        assert_eq!(seldom.next("new", SELDOM_EVERY), ["new"]);
    }

    #[test]
    fn a_later_save_adds_only_what_is_new() {
        let mut saved = Saved::default();
        let first = saved.next(0, "boot", "a\n", "k\n");
        assert_eq!(first, "\n==== dumbfw boot ====\na\n--- dmesg\nk\n");
        let size = first.len() as u64;
        let second = saved.next(size, "session", "a\nb\n", "k\nl\n");
        assert_eq!(second, "\n==== dumbfw session (continued) ====\nb\n--- dmesg\nl\n");
        // Another stick, with a log of its own, and then one without.
        assert_eq!(saved.next(7, "session", "a\nb\n", "k\nl\n"), "\n==== dumbfw session ====\na\nb\n--- dmesg\nk\nl\n");
        assert_eq!(saved.next(0, "session", "a\n", "k\n"), first.replace("boot", "session"));
    }

    #[test]
    fn saves_without_news_keep_the_place() {
        let mut saved = Saved::default();
        let mut size = saved.next(0, "test", "a\n", "k1\nk2\nk3\nk4\n").len() as u64;
        for _ in 0..2 {
            let text = saved.next(size, "test", "a\n", "k1\nk2\nk3\nk4\n");
            assert_eq!(text, "\n==== dumbfw test (continued) ====\n--- dmesg\n");
            size += text.len() as u64;
        }
        let text = saved.next(size, "test", "a\nb\n", "k1\nk2\nk3\nk4\nk5\n");
        assert_eq!(text, "\n==== dumbfw test (continued) ====\nb\n--- dmesg\nk5\n");
    }

    #[test]
    fn a_log_that_cannot_be_saved_is_told() {
        assert!(!save_log("/nowhere/dumbfw-log.txt", "test"));
    }

    #[test]
    fn our_lines_are_not_in_the_kernel_log_too() {
        let kernel = "<6>[    0.000000] Linux version 6.6.164-dumbfw\n<12>[    1.496162] dumbfw: ready\n<6>[ 2122.658149] PM: suspend exit\n";
        assert_eq!(without_ours(kernel), "<6>[    0.000000] Linux version 6.6.164-dumbfw\n<6>[ 2122.658149] PM: suspend exit\n");
        assert_eq!(without_ours("<12>[    1.496162] dumbfw: ready\n"), "");
    }

    #[test]
    fn kernel_log_resumes_after_the_last_saved_lines() {
        let first = "[0.01] a\n[0.01] b\n[0.01] b\n[0.02] c\n";
        let anchor = last_lines(first, 3);
        assert_eq!(anchor, "[0.01] b\n[0.01] b\n[0.02] c\n");
        // The ring dropped "a" and grew: the same stamps again, only new lines come out.
        assert_eq!(after("[0.01] b\n[0.01] b\n[0.02] c\n[0.02] c\n[0.03] d\n", anchor), "[0.02] c\n[0.03] d\n");
        // The saved lines fell off the front: everything.
        assert_eq!(after("[9.00] x\n", anchor), "[9.00] x\n");
        assert_eq!(after(first, ""), first);
        assert_eq!(last_lines("[0.01] a\n", 3), "[0.01] a\n");
    }
}
