// SPDX-License-Identifier: MIT
//! The USB stick: waiting for it at the start, noticing one that comes later, and saving the
//! log on it.

use super::*;

/// At the start: up to 15 s. It stays mounted.
pub(super) fn wait() -> bool {
    for _ in 0..300 {
        if dumbfw::mount_stick() {
            return true;
        }
        msleep(50);
    }
    false
}

pub(super) fn unmount() {
    let _ = sys::unmount(STICK);
    sys::sync();
}

/// Does `work` with the stick mounted; None without a stick.
pub(super) fn mounted<T>(work: impl FnOnce() -> T) -> Option<T> {
    dumbfw::mount_stick().then(|| {
        let done = work();
        unmount();
        done
    })
}

/// The Bluetooth trace, if the stick asks for it. The marker stays: it asks again each time.
pub(super) fn trace_if_asked() {
    if !dumbfw::btsnoop::tracing() && Path::new(&format!("{STICK}/{}", dumbfw::btsnoop::MARKER)).exists() {
        dumbfw::btsnoop::start();
        say("bluetooth: trace asked for by the stick");
    }
}

/// Appends the log to the mounted stick's; returns whether that worked.
pub(super) fn save_log(title: &str) -> bool {
    let saved = dumbfw::save_log(&format!("{STICK}/dumbfw-log.txt"), title);
    // Every Bluetooth packet of the session, for Wireshark; a new one each time.
    let _ = dumbfw::btsnoop::write(&format!("{STICK}/dumbfw-hci.btsnoop"));
    saved
}

pub(super) fn log_message(saved: bool) -> &'static str {
    if saved { messages::LOG_SAVED } else { messages::LOG_NOT_SAVED }
}

/// Saves the whole session's log on a stick plugged in later. The kernel says when a disk
/// comes or goes; without that, it is looked for on the beat.
pub(super) struct Later {
    uevents: Option<sys::Uevents>,
    on_beat: bool,
    /// Look for a stick at the next pass.
    check: bool,
    /// On the stick that is in now.
    saved: bool,
}

impl Later {
    /// `saved`: the stick that is in has the log. Checks once at the start too, for one that
    /// came during boot.
    pub(super) fn listen(is_reader: bool, saved: bool) -> Later {
        let uevents = if is_reader { sys::Uevents::open() } else { None };
        let on_beat = is_reader && uevents.is_none();
        if on_beat {
            say("no uevents: a stick is looked for on the beat");
        }
        Later { uevents, on_beat, check: is_reader, saved }
    }

    pub(super) fn fd(&self) -> i32 {
        self.uevents.as_ref().map_or(-1, |u| u.as_raw_fd())
    }

    /// The kernel said something.
    pub(super) fn event(&mut self) {
        self.check |= self.uevents.as_ref().is_some_and(|u| u.take_block());
    }

    pub(super) fn beat(&mut self) {
        self.check |= self.on_beat;
    }

    /// Saves the log on a stick that doesn't have it, and does `work` while it is mounted.
    /// Returns whether the log was saved too.
    pub(super) fn save_log<T>(&mut self, work: impl FnOnce() -> T) -> Option<(bool, T)> {
        if !self.wants(dumbfw::any_usb_disk) {
            return None;
        }
        let done = mounted(|| {
            let saved = save_log("session");
            trace_if_asked();
            (saved, work())
        });
        self.saved = done.is_some();
        done
    }

    /// Whether there is a disk without the log. Only looks when there is a reason to.
    fn wants(&mut self, disk: impl FnOnce() -> bool) -> bool {
        if !std::mem::take(&mut self.check) {
            return false;
        }
        let disk = disk();
        self.saved &= disk;
        disk && !self.saved
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_stick_gets_the_log_once() {
        let mut later = Later { uevents: None, on_beat: true, check: true, saved: true };
        // The one from the start has it.
        assert!(!later.wants(|| true));
        // No look without a reason.
        assert!(!later.wants(|| panic!("not looked for")));
        later.beat();
        assert!(!later.wants(|| false));
        later.beat();
        assert!(later.wants(|| true));
        // Not mounted that time: again at the next look.
        later.beat();
        assert!(later.wants(|| true));
        later.saved = true;
        later.beat();
        assert!(!later.wants(|| true));
    }

    #[test]
    fn nothing_to_look_for_outside_a_reader() {
        let mut later = Later::listen(false, false);
        later.beat();
        assert!(later.fd() == -1 && !later.wants(|| panic!("not looked for")));
    }
}
