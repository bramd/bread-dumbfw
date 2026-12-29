// SPDX-License-Identifier: MIT
//! Setting the date and time on the status line.

use super::*;

const DOTS_7_8: u8 = 0xc0;

/// A field of the clock that is being set.
pub(super) struct ClockEdit {
    field: usize,
    /// Seconds changed so far: the clock runs on with them, but they aren't saved yet.
    pub(super) offset: i64,
    /// The day of the month at the start, for months that have it.
    day: i32,
}

impl Shared {
    /// A routing key on the clock line: saves the field that was being set and starts with this
    /// one, unless it is the same. None is beside the fields, and cancels.
    pub(super) fn set_clock_field(&mut self, field: Option<usize>) {
        let Some(field) = field else {
            if self.clock_edit.take().is_some() {
                self.notice(messages::SET_CANCELED);
            }
            return;
        };
        let Some(t) = self.info.clock else { return };
        let before = self.clock_edit.take();
        if let Some(edit) = before.as_ref().filter(|e| e.offset != 0) {
            self.settings.clock_offset += edit.offset;
            save(settings::CLOCK_OFFSET);
        }
        if before.is_none_or(|e| e.field != field) {
            self.clock_edit = Some(ClockEdit { field, offset: 0, day: clock::day(t) });
        }
        self.refresh();
    }

    pub(super) fn step_clock(&mut self, up: bool) {
        if let (Some(edit), Some(t)) = (&mut self.clock_edit, &mut self.info.clock) {
            let new = clock::step(*t, edit.field, up, edit.day);
            edit.offset += new - *t;
            *t = new;
        }
    }

    pub(super) fn mark_clock_field(&self, shown: &mut [u8]) {
        let Some(edit) = &self.clock_edit else { return };
        for (cell, dots) in shown.iter_mut().enumerate() {
            if self.info.switch_at(self.line, cell, cells()) == Some(Switch::ClockField(Some(edit.field))) {
                *dots |= DOTS_7_8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use messages::Group;

    /// 2026-01-31 12:34:56 on the clock line, and nothing saved. On 20 cells the fields
    /// start at 0, 5, 8, 11, 14 and 17.
    fn on_the_clock() {
        let mut st = testing::state();
        (*st, st.line) = (testing::fresh(), status::CLOCK_LINE);
        st.info.clock = Some(1_769_862_896);
        st.sleep.wake(now());
    }

    fn route(cell: u8) {
        Real.press(ROUTING_KEYS.start() + cell);
    }

    fn thumb(forward: bool) {
        assert!(matches!(Real.press(if forward { 20 } else { 18 }), Press::Taken(true)));
        testing::state().refresh();
    }

    /// The clock line with the cells that have dots 7 and 8, and the seconds that are saved.
    fn clock_shown() -> (String, String, i64) {
        let mut st = testing::state();
        st.refresh();
        let text = st.info.line(status::CLOCK_LINE, cells());
        let marked = text.chars().zip(st.shown.unwrap()).filter(|(_, dots)| dots & DOTS_7_8 == DOTS_7_8).map(|(c, _)| c).collect();
        (text, marked, st.settings.clock_offset)
    }

    #[test]
    fn setting_the_clock() {
        let _firmware = testing::firmware();
        on_the_clock();
        route(4); // between two fields
        assert_eq!(clock_shown(), ("2026-01-31 12:34:56".into(), "".into(), 0));
        route(5);
        assert_eq!(clock_shown().1, "01");
        thumb(true);
        assert_eq!(clock_shown(), ("2026-02-28 12:34:56".into(), "02".into(), 0));
        thumb(true);
        assert_eq!(clock_shown(), ("2026-03-31 12:34:56".into(), "03".into(), 0));
        route(11); // another field: saves this one
        testing::wait_until_not_saved();
        route(0); // takes only the message away
        const TWO_MONTHS: i64 = 59 * 86400;
        assert_eq!(clock_shown(), ("2026-03-31 12:34:56".into(), "12".into(), TWO_MONTHS));
        thumb(false);
        route(12); // the same one: saves and stops
        testing::wait_until_not_saved();
        route(0);
        assert_eq!(clock_shown(), ("2026-03-31 11:34:56".into(), "".into(), TWO_MONTHS - 3600));
        assert_eq!(testing::state().line, status::CLOCK_LINE);
    }

    #[test]
    fn a_field_set_back_is_not_saved() {
        let _firmware = testing::firmware();
        on_the_clock();
        route(17);
        thumb(true);
        thumb(false);
        route(17);
        msleep(100);
        assert_eq!((testing::now_shown().as_str(), clock_shown().1.as_str()), ("", ""));
    }

    #[test]
    fn canceling_leaves_the_saved_time() {
        let _firmware = testing::firmware();
        let cancel: [(fn(), _, _); 5] = [
            (|| route(4), "canceled", status::CLOCK_LINE),
            (|| route(19), "canceled", status::CLOCK_LINE),
            (|| Real.home(), "canceled", status::CLOCK_LINE),
            (|| testing::state().show(false), "", 0), // a host takes the cells
            (|| testing::state().cells_off(), "", status::CLOCK_LINE),
        ];
        for (cancel, text, line) in cancel {
            on_the_clock();
            route(0);
            thumb(true);
            assert_eq!(testing::state().clock_edit.as_ref().unwrap().offset, 365 * 86400);
            cancel();
            assert_eq!((testing::now_shown().as_str(), testing::state().line), (text, line));
            let st = testing::state();
            assert!(st.clock_edit.is_none() && st.settings.clock_offset == 0);
        }
    }

    #[test]
    fn a_message_over_the_clock_takes_the_keys() {
        let _firmware = testing::firmware();
        on_the_clock();
        route(8);
        thumb(false);
        let before = clock_shown();
        for cell in [8, 14, 4] {
            notice(messages::POWER_CHARGER_CONNECTED);
            assert!(testing::state().shown.unwrap().iter().all(|c| c & DOTS_7_8 != DOTS_7_8));
            assert!(matches!(Real.press(20), Press::Taken(false)));
            assert!(matches!(Real.press(ROUTING_KEYS.start() + cell), Press::Taken(true)));
            assert_eq!(clock_shown(), before);
        }
        assert_eq!((before.0.as_str(), before.1.as_str()), ("2026-01-30 12:34:56", "30"));
        // One whose time is over, still there, takes none.
        testing::state().message = Message::notice(None, Group::Set, "over".into(), 0.0);
        route(11);
        testing::wait_until_not_saved();
        assert_eq!(testing::state().clock_edit.as_ref().unwrap().field, 3);
    }

    #[test]
    fn an_unknown_clock_is_not_set() {
        let _firmware = testing::firmware();
        on_the_clock();
        testing::state().info.clock = None;
        route(0);
        assert!(testing::state().clock_edit.is_none());
    }
}
