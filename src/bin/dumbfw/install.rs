// SPDX-License-Identifier: MIT
//! Putting dumbfw on the reader's own storage, and taking it off.

use super::*;

const INSTALL: &str = "dumbfw-emmc-install";
const UNINSTALL: &str = "dumbfw-emmc-uninstall";

fn asked(stick: &str) -> Option<&'static str> {
    [UNINSTALL, INSTALL].into_iter().find(|f| Path::new(&format!("{stick}/{f}")).exists())
}

/// Whether this model may; says so if not.
fn allowed(model: &Model) -> bool {
    // shortcut: BI 40X only, until a tester's model has booted this way.
    if !model.is_bi40x() {
        say("emmc: only tried on the BI 40X");
        notice(messages::ONLY_ON_BI40X);
    }
    model.is_bi40x()
}

/// Installs or removes the eMMC boot, as asked by a file on the stick, which is deleted
/// once done so the next stick boot doesn't repeat it.
pub(super) fn emmc_job(model: &Model) {
    let Some(t) = asked(STICK) else { return };
    say!("emmc: {t} asked");
    if !allowed(model) {
        return;
    }
    let install = t == INSTALL;
    announce(if install { messages::INSTALLING } else { messages::REMOVING });
    match if install { emmc::install(STICK, &feed_watchdog) } else { emmc::uninstall() } {
        Ok(()) => {
            let _ = fs::remove_file(format!("{STICK}/{t}"));
            say!("emmc: {t} done");
            notice(if install { messages::INSTALLED } else { messages::REMOVED });
        }
        Err(e) => {
            say!("emmc: {t} failed: {e}");
            notice(if install { messages::INSTALL_FAILED } else { messages::REMOVE_FAILED });
        }
    }
}

/// Home with volume up, held: installs the stick's image on the eMMC, as
/// `dumbfw-emmc-install` does, and turns the reader off: the next power-on starts it.
pub(super) fn upgrade(model: &Model, route: Option<sound::Route>) {
    say("emmc: upgrade asked");
    if !allowed(model) {
        return;
    }
    let work = || {
        announce(messages::CHECKING);
        let result = emmc::check_image(STICK, &feed_watchdog).map_err(|e| (e, messages::NO_FIRMWARE)).and_then(|_| {
            announce(messages::UPGRADING);
            emmc::install(STICK, &feed_watchdog).map_err(|e| (e, messages::UPGRADE_FAILED))
        });
        match &result {
            Ok(()) => say("emmc: upgraded"),
            Err((e, _)) => say!("emmc: upgrade: {e}"),
        }
        feed_watchdog(); // saving takes a while too
        stick::save_log("upgrade");
        result.map_err(|(_, shown)| shown)
    };
    match stick::mounted(work) {
        None => notice(messages::NO_STICK),
        Some(Err(shown)) => notice(shown),
        Some(Ok(())) => {
            announce(messages::UPGRADED);
            feed_watchdog();
            msleep(3000);
            shutdown::power_off(messages::UPGRADED, route);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{firmware, now_shown, state};
    use super::*;

    #[test]
    fn a_file_on_the_stick_asks_and_removing_goes_first() {
        let stick = std::env::temp_dir().join(format!("dumbfw-asked-{}", std::process::id()));
        fs::create_dir_all(&stick).unwrap();
        let mut seen = vec![asked(stick.to_str().unwrap())];
        for name in [INSTALL, UNINSTALL] {
            fs::write(stick.join(name), "").unwrap();
            seen.push(asked(stick.to_str().unwrap()));
        }
        fs::remove_dir_all(&stick).unwrap();
        assert_eq!(seen, [None, Some(INSTALL), Some(UNINSTALL)]);
    }

    #[test]
    fn only_on_the_bi40x() {
        let _firmware = firmware();
        for model in MODELS {
            state().message = None;
            assert_eq!(allowed(model), model.product == "Brailliant BI 40X");
            assert_eq!(now_shown(), if allowed(model) { "" } else { messages::ONLY_ON_BI40X });
        }
    }
}
