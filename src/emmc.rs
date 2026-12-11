//! Dual boot from the reader's own storage: our image in `dumbfw/` on the stock kernel
//! partition (FAT, mmc 0:2), and a bootloader hook that boots it on a normal power-on.
//! Power + volume up (recovery), charge mode and restarts (stock) are left alone.
use crate::{run, say, sys};
use std::fs;
use std::path::Path;

pub const ON_STICK_INSTALL: &str = "dumbfw-emmc-install";
pub const ON_STICK_UNINSTALL: &str = "dumbfw-emmc-uninstall";
const PART: &str = "/dev/mmcblk0p2";
const MNT: &str = "/emmc";
const DIR: &str = "dumbfw";
const FILES: [&str; 5] =
    ["zImage", "rootfs.cpio.uboot", "bread-sama5d3_bi40.dtb", "bread-sama5d3_br20.dtb", "bread-sama5d3_qt40.dtb"];

/// The one stock variable we change: its else branch, a plain power-on, is normally bootToOSNormal.
const STOCK_HOOK: &str = "if gpio input ${gpioBR20VolUpButton} || gpio input ${gpioQT40HomeButton}; then run bootToRecovery; else run bootToOSNormal; fi";
const OUR_HOOK: &str = "if gpio input ${gpioBR20VolUpButton} || gpio input ${gpioQT40HomeButton}; then run bootToRecovery; else run testDumbfw; fi";

/// The vibration motor at power-on, shorter than stock's own `vibrate250` on its normal boot,
/// which ours replaces. U-Boot waits for it: the time adds to the boot.
const VIBRATE: &str = "gpio set 59; sleep 0.125; gpio clear 59";

/// `fw_setenv -s` script lines. Bootargs as stock's bootToProd, so the restart marker
/// binds and Home still reaches stock. Two boots that never reach our main loop (which
/// resets dumbfwtries) and the next power-on boots stock; a failed load falls through to stock.
pub fn env_script() -> Vec<(&'static str, &'static str)> {
    vec![
        ("dumbfwload", "fatload mmc 0:2 0x21000000 dumbfw/${dtb_name} && fatload mmc 0:2 0x22000000 dumbfw/zImage && fatload mmc 0:2 0x23000000 dumbfw/rootfs.cpio.uboot && bootz 0x22000000 0x23000000 0x21000000"),
        ("dumbfwvibrate", VIBRATE),
        ("bootToDumbfw", "run dumbfwvibrate; setenv bootargs mem=${mem} ${console} ${partitions} boot_type_addr=${boot_type_addr} cells_model=${cells_model} root=/dev/ram0 ro rootwait dumbfwsrc=emmc; run dumbfwload"),
        ("testDumbfw", "if test ${dumbfwtries} -lt 2; then setexpr dumbfwtries ${dumbfwtries} + 1; saveenv; run bootToDumbfw; fi; run bootToOSNormal"),
        ("dumbfwtries", "0"),
        ("testRecoveryButton", OUR_HOOK),
    ]
}

pub fn booted_from_emmc(cmdline: &str) -> bool {
    cmdline.split_whitespace().any(|t| t == "dumbfwsrc=emmc")
}

fn getenv(name: &str) -> Option<String> {
    run(&["/usr/sbin/fw_printenv", "-n", name])
}

/// Writes all lines in one environment update, then reads each back.
fn setenv(lines: &[(&str, &str)]) -> Result<(), String> {
    let script: String = lines.iter().map(|(k, v)| if v.is_empty() { format!("{k}\n") } else { format!("{k} {v}\n") }).collect();
    fs::write("/tmp/dumbfw-env", script).map_err(|e| format!("env script: {e}"))?;
    run(&["/usr/sbin/fw_setenv", "-s", "/tmp/dumbfw-env"]).ok_or("fw_setenv failed")?;
    sys::sync();
    for (k, v) in lines {
        let got = getenv(k);
        let ok = if v.is_empty() { got.is_none() } else { got.as_deref() == Some(v) };
        if !ok {
            return Err(format!("{k} reads back as {got:?}"));
        }
    }
    Ok(())
}

fn mount_part(ro: bool) -> Result<(), String> {
    let flags = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC | if ro { libc::MS_RDONLY } else { 0 };
    sys::mount(PART, MNT, "vfat", flags, "").map_err(|e| format!("mount {PART}: {e}"))
}

/// Copies the image from `src` (the stick) and checks it after a remount, so the
/// comparison reads the eMMC, not the page cache. Stock's own files are never touched.
fn copy_image(src: &str) -> Result<(), String> {
    mount_part(false)?;
    let copied = (|| -> Result<(), String> {
        let dir = format!("{MNT}/{DIR}");
        let _ = fs::create_dir(&dir);
        for f in FILES {
            let tmp = format!("{dir}/{f}.new");
            fs::copy(format!("{src}/{f}"), &tmp).map_err(|e| format!("copy {f}: {e}"))?;
            fs::File::open(&tmp).and_then(|t| t.sync_all()).map_err(|e| format!("sync {f}: {e}"))?;
            fs::rename(&tmp, format!("{dir}/{f}")).map_err(|e| format!("rename {f}: {e}"))?;
        }
        Ok(())
    })();
    sys::umount(MNT);
    copied?;
    mount_part(true)?;
    let checked = FILES.iter().try_for_each(|f| {
        let same = fs::read(format!("{src}/{f}")).ok().is_some_and(|a| fs::read(format!("{MNT}/{DIR}/{f}")).ok() == Some(a));
        if same { Ok(()) } else { Err(format!("{f} differs after copying")) }
    });
    sys::umount(MNT);
    checked
}

pub fn install(src: &str) -> Result<(), String> {
    let hook = getenv("testRecoveryButton").ok_or("cannot read testRecoveryButton")?;
    if hook != STOCK_HOOK && hook != OUR_HOOK {
        return Err(format!("unknown testRecoveryButton, left alone: {hook}"));
    }
    // Lands in the stick log: the environment as it was, for undoing by hand.
    say!("emmc: environment before install:
{}", run(&["/usr/sbin/fw_printenv"]).unwrap_or_default());
    copy_image(src)?;
    setenv(&env_script())
}

pub fn uninstall() -> Result<(), String> {
    let hook = getenv("testRecoveryButton").ok_or("cannot read testRecoveryButton")?;
    if hook != OUR_HOOK && hook != STOCK_HOOK {
        return Err(format!("unknown testRecoveryButton, left alone: {hook}"));
    }
    // The hook first: from here on a power-on boots stock whatever else fails.
    let mut lines: Vec<(&str, &str)> = vec![("testRecoveryButton", STOCK_HOOK)];
    lines.extend(env_script().into_iter().filter(|(k, _)| *k != "testRecoveryButton").map(|(k, _)| (k, "")));
    setenv(&lines)?;
    mount_part(false)?;
    for f in FILES {
        let _ = fs::remove_file(format!("{MNT}/{DIR}/{f}"));
    }
    let _ = fs::remove_dir(format!("{MNT}/{DIR}"));
    sys::umount(MNT);
    sys::sync();
    Ok(())
}

/// Called once our main loop runs: this boot counts as good.
pub fn boot_succeeded() {
    if getenv("dumbfwtries").as_deref() != Some("0") {
        match setenv(&[("dumbfwtries", "0")]) {
            Ok(()) => say("emmc: boot counter reset"),
            Err(e) => say!("emmc: boot counter not reset: {e}"),
        }
    }
}

pub fn trigger(stick: &str) -> Option<&'static str> {
    [ON_STICK_UNINSTALL, ON_STICK_INSTALL].into_iter().find(|f| Path::new(&format!("{stick}/{f}")).exists())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_changes_only_the_plain_power_on() {
        assert_eq!(STOCK_HOOK.replace("run bootToOSNormal; fi", "run testDumbfw; fi"), OUR_HOOK);
    }

    #[test]
    fn env_falls_back_to_stock_and_keeps_the_restart_marker() {
        let env: std::collections::HashMap<_, _> = env_script().into_iter().collect();
        assert!(env["bootToDumbfw"].contains("boot_type_addr=${boot_type_addr}"));
        assert!(env["bootToDumbfw"].contains("dumbfwsrc=emmc"));
        assert!(env["bootToDumbfw"].starts_with("run dumbfwvibrate; "));
        assert!(env["dumbfwvibrate"].starts_with("gpio set 59; ") && env["dumbfwvibrate"].ends_with("; gpio clear 59"));
        assert!(env["testDumbfw"].ends_with("; fi; run bootToOSNormal"));
        assert_eq!(env["dumbfwload"].matches(" && ").count(), 3);
        assert!(env.values().all(|v| !v.contains('\n')));
    }

    #[test]
    fn emmc_token() {
        assert!(booted_from_emmc("mem=262140k root=/dev/ram0 ro rootwait dumbfwsrc=emmc quiet"));
        assert!(!booted_from_emmc("root=/dev/ram0 xdumbfwsrc=emmc"));
    }
}
