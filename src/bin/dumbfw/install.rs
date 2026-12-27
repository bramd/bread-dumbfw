// SPDX-License-Identifier: MIT
//! Putting dumbfw on the reader's own storage, taking it off, and starting the stick's.

use super::*;
use dumbfw::image;

const INSTALL: &str = "dumbfw-emmc-install";
const UNINSTALL: &str = "dumbfw-emmc-uninstall";
/// Our target readers, by their EEPROM: the BI 40X, the BI 20X and the Mantis.
const TARGETS: [&str; 4] = ["_HWBI40", "_HWBI20", "_APHQT40", "_HWQT40"];

fn asked(stick: &str) -> Option<&'static str> {
    [UNINSTALL, INSTALL].into_iter().find(|f| Path::new(&format!("{stick}/{f}")).exists())
}

/// What to show if this model may not.
fn refused(model: &Model) -> Option<Text> {
    if TARGETS.contains(&model.eeprom) {
        return None;
    }
    say("emmc: not on this model");
    Some(messages::JOB_NOT_ON_THIS_MODEL)
}

/// Installs or removes the eMMC boot, as asked by a file on the stick, which is deleted
/// once done so the next stick boot doesn't repeat it. Returns what came of it, to show once the
/// reader is ready.
pub(super) fn emmc_job(model: &Model) -> Option<Text> {
    let t = asked(STICK)?;
    say!("emmc: {t} asked");
    if let Some(text) = refused(model) {
        return Some(text);
    }
    let install = t == INSTALL;
    notice(if install { messages::STAY_INSTALLING } else { messages::STAY_REMOVING });
    Some(match if install { emmc::install(STICK, &feed_watchdog) } else { emmc::uninstall() } {
        Ok(()) => {
            let _ = fs::remove_file(format!("{STICK}/{t}"));
            say!("emmc: {t} done");
            if install { messages::JOB_INSTALLED } else { messages::JOB_REMOVED }
        }
        Err(e) => {
            say!("emmc: {t} failed: {e}");
            if install { messages::JOB_INSTALL_FAILED } else { messages::JOB_REMOVE_FAILED }
        }
    })
}

/// Checks the stick's firmware, does `work` and saves the log on the stick. What to show if it fails.
fn with_firmware(what: &str, work: impl FnOnce() -> Result<(), (String, Text)>) -> Result<(), Text> {
    say!("{what} asked");
    stick::mounted(|| {
        notice(messages::STAY_CHECKING);
        let result = image::check(STICK, &feed_watchdog).map_err(|e| (e, messages::JOB_NO_FIRMWARE)).and_then(|_| work());
        match &result {
            Ok(()) => say!("{what} done"),
            Err((e, _)) => say!("{what}: {e}"),
        }
        feed_watchdog(); // saving takes a while too
        stick::save_log(what);
        result.map_err(|(_, shown)| shown)
    })
    .unwrap_or(Err(messages::JOB_NO_STICK))
}

/// Installs the stick's image on the eMMC and turns the reader off: the next power-on starts it.
pub(super) fn upgrade(model: &Model) {
    if let Some(text) = refused(model) {
        return notice(text);
    }
    let done = with_firmware("upgrade", || {
        notice(messages::STAY_UPGRADING);
        emmc::install(STICK, &feed_watchdog).map_err(|e| (e, messages::JOB_UPGRADE_FAILED))
    });
    if let Err(shown) = done {
        return notice(shown);
    }
    notice(messages::STAY_UPGRADED);
    feed_watchdog();
    msleep(3000);
    shutdown::power_off(messages::STAY_UPGRADED, model.sound);
}

/// Restarts from the stick.
pub(super) fn start_stick() {
    let done = with_firmware("start from the stick", || {
        if dumbfw::start_stick_next() { Ok(()) } else { Err(("bootinprod not set".into(), messages::JOB_BOOT_SETUP_FAILED)) }
    });
    match done {
        Ok(()) => shutdown::restart(messages::STAY_STARTING_STICK),
        Err(shown) => notice(shown),
    }
}

#[cfg(test)]
mod tests {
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
    fn only_on_the_target_readers() {
        let allowed: Vec<&str> = MODELS.iter().filter(|m| refused(m).is_none()).map(|m| m.product).collect();
        assert_eq!(allowed, ["Brailliant BI 40X", "Brailliant BI 20X", "APH Mantis Q40", "APH Mantis Q40"]);
        assert!(MODELS.iter().filter_map(refused).all(|t| t == messages::JOB_NOT_ON_THIS_MODEL));
    }
}
