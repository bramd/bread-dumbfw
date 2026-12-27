//! Dual boot from the reader's own storage: our image on stock's kernel partition (FAT,
//! mmc 0:2), and a bootloader hook that boots it on a normal power-on. Power + volume up
//! (recovery), charge mode and restarts (stock) are left alone.
//!
//! Each image gets its own folder, `dumbfw-` and the start of its `SHA256SUMS`'s hash.
//! An upgrade fills and checks a new folder, then switches with one write of the bootloader's
//! environment. U-Boot keeps that twice (`fw_env.config`), so a cut-off write leaves the old
//! image in use. The old folder stays as a fallback until the next upgrade.
use crate::messages::{self, Text};
use crate::{image, run, say, sys};
use std::fs;

const PART: &str = "/dev/mmcblk0p2";
const MNT: &str = "/emmc";
/// The one folder of installs before folders per image.
const LEGACY_DIR: &str = "dumbfw";
/// The one stock variable we change; its else branch is a plain power-on.
const STOCK_HOOK: &str = "if gpio input ${gpioBR20VolUpButton} || gpio input ${gpioQT40HomeButton}; then run bootToRecovery; else run bootToOSNormal; fi";
const OUR_HOOK: &str = "if gpio input ${gpioBR20VolUpButton} || gpio input ${gpioQT40HomeButton}; then run bootToRecovery; else run testDumbfw; fi";

/// `starting` on the cells at power-on, as stock's bootToOSNormal shows `Starting` with its own
/// U-Boot command, before the kernel loads. Base64 of the cells ⠎⠞⠁⠗⠞⠊⠝⠛.
const MESSAGE: &str = "brdisp message 0 Dh4BFx4KHRs=; brdisp enable 0";

/// The vibration motor at power-on, shorter than stock's own `vibrate250` on its normal boot,
/// which ours replaces. U-Boot waits for it: the time adds to the boot.
const VIBRATE: &str = "gpio set 59; sleep 0.125; gpio clear 59";

/// `fw_setenv -s` script lines, without the folders (`dumbfwdir`, `dumbfwold`): an install
/// sets those.
/// - Bootargs as stock's bootToProd, so the restart marker binds and Home still reaches
///   stock; `dumbfwdir=` tells us which folder booted.
/// - Boots that never reach our main loop (which resets dumbfwtries) count: two of the active
///   folder, then the one before it (`dumbfwold`) up to four in all, then stock. A failed
///   load falls through to the next.
/// - U-Boot itself saves the switch to `dumbfwold`, so it sticks even when the firmware there
///   predates folders per image and only resets the tries.
/// - `dumbfwold` always names a folder, if need be the active one, so its tries never load
///   from the partition's root.
/// - Only commands the stock U-Boot already ran on a plain power-on (test -lt, setexpr,
///   saveenv, brdisp, gpio): a script error here would stop it in U-Boot.
const ENV_SCRIPT: [(&str, &str); 6] = [
    // The RAM disk first: stock's own root has a zImage and dtb, but none.
    ("dumbfwload", "fatload mmc 0:2 0x23000000 ${dumbfwdir}/rootfs.cpio.uboot && fatload mmc 0:2 0x21000000 ${dumbfwdir}/${dtb_name} && fatload mmc 0:2 0x22000000 ${dumbfwdir}/zImage && bootz 0x22000000 0x23000000 0x21000000"),
    ("dumbfwmessage", MESSAGE),
    ("dumbfwvibrate", VIBRATE),
    ("bootToDumbfw", "run dumbfwmessage; run dumbfwvibrate; setenv bootargs mem=${mem} ${console} ${partitions} boot_type_addr=${boot_type_addr} cells_model=${cells_model} root=/dev/ram0 ro rootwait dumbfwsrc=emmc dumbfwdir=${dumbfwdir}; run dumbfwload"),
    ("testDumbfw", "if test ${dumbfwtries} -lt 2; then setexpr dumbfwtries ${dumbfwtries} + 1; saveenv; run bootToDumbfw; fi; if test ${dumbfwtries} -lt 4; then setexpr dumbfwtries ${dumbfwtries} + 1; setenv dumbfwdir ${dumbfwold}; saveenv; run bootToDumbfw; fi; run bootToOSNormal"),
    ("testRecoveryButton", OUR_HOOK),
];

pub fn booted_from_emmc(cmdline: &str) -> bool {
    cmdline.split_whitespace().any(|t| t == "dumbfwsrc=emmc")
}

/// The folder this boot came from: named on the command line, or the one folder of an
/// install from before folders per image.
pub fn booted_dir(cmdline: &str) -> String {
    let named = cmdline.split_whitespace().find_map(|t| t.strip_prefix("dumbfwdir=")).filter(|d| is_image_dir(d));
    named.unwrap_or(LEGACY_DIR).to_string()
}

/// Our folders, and only those: `dumbfw` or `dumbfw-` with hex.
fn is_image_dir(name: &str) -> bool {
    name == LEGACY_DIR || name.strip_prefix("dumbfw-").is_some_and(|h| !h.is_empty() && h.len() <= 16 && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The folder for the image with this `SHA256SUMS`.
fn folder_name(sums_text: &str) -> String {
    format!("dumbfw-{}", &image::sha256(sums_text.as_bytes())[..8])
}

fn getenv(name: &str) -> Option<String> {
    run(&["/usr/sbin/fw_printenv", "-n", name])
}

/// Writes all lines in one environment update, then reads each back.
fn setenv(lines: &[(String, String)]) -> Result<(), String> {
    let script: String = lines.iter().map(|(k, v)| if v.is_empty() { format!("{k}\n") } else { format!("{k} {v}\n") }).collect();
    fs::write("/tmp/dumbfw-env", script).map_err(|e| format!("env script: {e}"))?;
    run(&["/usr/sbin/fw_setenv", "-s", "/tmp/dumbfw-env"]).ok_or("fw_setenv failed")?;
    sys::sync();
    for (k, v) in lines {
        let got = getenv(k);
        let ok = if v.is_empty() { got.is_none() } else { got.as_deref() == Some(v.as_str()) };
        if !ok {
            return Err(format!("{k} reads back as {got:?}"));
        }
    }
    Ok(())
}

/// Mounts the partition, does `work` and unmounts it again.
fn mounted<T>(ro: bool, work: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let flags = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC | if ro { libc::MS_RDONLY } else { 0 };
    sys::mount(PART, MNT, "vfat", flags, "").map_err(|e| format!("mount {PART}: {e}"))?;
    let done = work();
    let _ = sys::unmount(MNT);
    done
}

/// Folders an install removes: every one of ours but the active one.
fn stale<'a>(names: impl Iterator<Item = &'a str>, active: Option<&str>) -> Vec<String> {
    names.filter(|n| is_image_dir(n) && Some(*n) != active).map(String::from).collect()
}

/// Our folders on the mounted partition, but not the active one.
fn stale_dirs(active: Option<&str>) -> Result<Vec<String>, String> {
    let names: Vec<String> = fs::read_dir(MNT).map_err(|e| format!("list {MNT}: {e}"))?.filter_map(|e| e.ok()?.file_name().into_string().ok()).collect();
    Ok(stale(names.iter().map(String::as_str), active))
}

fn free_bytes() -> Option<u64> {
    let path = std::ffi::CString::new(MNT).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::statvfs(path.as_ptr(), &mut st) } == 0).then(|| st.f_bavail as u64 * st.f_frsize as u64)
}

/// Copies the image from `src` into a folder of its own, after removing those of earlier images
/// except the active one. Checked after a remount, so the eMMC is read, not the page cache.
/// A failed copy removes its folder again. `feed` keeps the watchdog quiet.
fn copy_image(src: &str, name: &str, sums: &[(String, String)], active: Option<&str>, feed: &dyn Fn()) -> Result<(), String> {
    let dir = format!("{MNT}/{name}");
    let files: Vec<&str> = sums.iter().map(|s| s.0.as_str()).chain(["SHA256SUMS"]).collect();
    let size: u64 = files.iter().filter_map(|f| fs::metadata(format!("{src}/{f}")).ok()).map(|m| m.len()).sum();
    let copied = mounted(false, || {
        for old in stale_dirs(active)? {
            say!("emmc: removing {old}");
            fs::remove_dir_all(format!("{MNT}/{old}")).map_err(|e| format!("remove {old}: {e}"))?;
            feed();
        }
        // Room for the files and their clusters.
        let need = size + 64 * 1024 + 2 * 1024 * sums.len() as u64;
        if let Some(free) = free_bytes().filter(|f| *f < need) {
            return Err(format!("{free} bytes free, {need} needed"));
        }
        fs::create_dir(&dir).map_err(|e| format!("create {name}: {e}"))?;
        for f in &files {
            fs::copy(format!("{src}/{f}"), format!("{dir}/{f}")).map_err(|e| format!("copy {f}: {e}"))?;
            fs::File::open(format!("{dir}/{f}")).and_then(|t| t.sync_all()).map_err(|e| format!("sync {f}: {e}"))?;
            feed();
        }
        fs::File::open(&dir).and_then(|d| d.sync_all()).map_err(|e| format!("sync {name}: {e}"))
    })
    .and_then(|_| mounted(true, || image::check_files(&dir, sums, feed).map_err(|e| format!("after copying: {e}"))));
    if copied.is_err() {
        let _ = mounted(false, || fs::remove_dir_all(&dir).map_err(|e| e.to_string()));
    }
    sys::sync();
    copied
}

/// Variables of `ENV_SCRIPT` that differ from `env`.
fn script_changes(env: &dyn Fn(&str) -> Option<String>) -> Vec<(String, String)> {
    ENV_SCRIPT.into_iter().filter(|(k, v)| env(k).as_deref() != Some(*v)).map(|(k, v)| (k.into(), v.into())).collect()
}

/// The write before an install removes the fallback's folder: the active one becomes its own
/// fallback, so that `dumbfwold` names a folder even if the install fails or is cut off.
fn own_fallback_lines(env: &dyn Fn(&str) -> Option<String>, active: Option<&str>) -> Vec<(String, String)> {
    active.filter(|a| env("dumbfwold").as_deref() != Some(*a)).map(|a| ("dumbfwold".into(), a.into())).into_iter().collect()
}

/// The one write that makes `new` the image booted: our variables, the new folder, the
/// one it replaces as fallback, and a fresh count of tries. `dumbfwnew` is for `boot_lines`.
fn switch_lines(env: &dyn Fn(&str) -> Option<String>, new: &str, active: Option<&str>) -> Vec<(String, String)> {
    let mut lines = script_changes(env);
    lines.push(("dumbfwdir".into(), new.into()));
    lines.push(("dumbfwold".into(), active.unwrap_or(new).into()));
    lines.push(("dumbfwnew".into(), new.into()));
    lines.push(("dumbfwtries".into(), "0".into()));
    lines
}

/// What a reinstall of the active image writes: our variables, and the tries back to 0. They may
/// have climbed in failed boots, and the next plain power-on would then boot stock.
fn reinstall_lines(env: &dyn Fn(&str) -> Option<String>) -> Vec<(String, String)> {
    let mut lines = script_changes(env);
    if env("dumbfwtries").as_deref() != Some("0") {
        lines.push(("dumbfwtries".into(), "0".into()));
    }
    lines
}

/// The folder in use: the environment says, or an older install had just the one.
fn active_dir(env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    if env("testRecoveryButton").as_deref() != Some(OUR_HOOK) {
        return None;
    }
    Some(env("dumbfwdir").filter(|d| is_image_dir(d)).unwrap_or(LEGACY_DIR.into()))
}

/// The power-on hook, if it is stock's or ours.
fn known_hook() -> Result<String, String> {
    let hook = getenv("testRecoveryButton").ok_or("cannot read testRecoveryButton")?;
    if hook != STOCK_HOOK && hook != OUR_HOOK {
        return Err(format!("unknown testRecoveryButton, left alone: {hook}"));
    }
    Ok(hook)
}

/// Installs the image in `src` on the eMMC, or upgrades it.
pub fn install(src: &str, feed: &dyn Fn()) -> Result<(), String> {
    let hook = known_hook()?;
    let (text, sums) = image::check(src, feed)?;
    if hook == STOCK_HOOK {
        // Lands in the stick log: the environment as it was, for undoing by hand.
        say!("emmc: environment before install:\n{}", run(&["/usr/sbin/fw_printenv"]).unwrap_or_default());
    }
    let name = folder_name(&text);
    let active = active_dir(&getenv);
    if active.as_deref() == Some(name.as_str()) {
        // Already in use: it can't be replaced in place, only found whole.
        mounted(true, || image::check_files(&format!("{MNT}/{name}"), &sums, feed)).map_err(|e| format!("{name} is in use and damaged: {e}"))?;
        say!("emmc: {name} is already in use");
        let changes = reinstall_lines(&getenv);
        return if changes.is_empty() { Ok(()) } else { setenv(&changes) };
    }
    let changes = own_fallback_lines(&getenv, active.as_deref());
    if !changes.is_empty() {
        setenv(&changes)?;
    }
    copy_image(src, &name, &sums, active.as_deref(), feed)?;
    feed();
    setenv(&switch_lines(&getenv, &name, active.as_deref()))?;
    say!("emmc: {name} installed, {} kept as fallback", active.as_deref().unwrap_or("nothing"));
    Ok(())
}

/// What an uninstall writes: first stock's hook, then none of our variables.
fn uninstall_lines() -> Vec<(String, String)> {
    let ours = ENV_SCRIPT.into_iter().map(|(k, _)| k).filter(|k| *k != "testRecoveryButton").chain(["dumbfwdir", "dumbfwold", "dumbfwnew", "dumbfwtries"]);
    [("testRecoveryButton", STOCK_HOOK)].into_iter().chain(ours.map(|k| (k, ""))).map(|(k, v)| (k.into(), v.into())).collect()
}

pub fn uninstall() -> Result<(), String> {
    known_hook()?;
    // The environment first: from here on a power-on boots stock whatever else fails.
    setenv(&uninstall_lines())?;
    mounted(false, || {
        for old in stale_dirs(None)? {
            if let Err(e) = fs::remove_dir_all(format!("{MNT}/{old}")) {
                say!("emmc: remove {old}: {e}");
            }
        }
        Ok(())
    })?;
    sys::sync();
    Ok(())
}

/// What a good boot from `booted` writes: the tries back to 0, this firmware's own
/// variables, and that folder as the active one. Also a line for the log if tries before it
/// failed, and whether this is the fallback of a newer image that didn't start.
fn boot_lines(env: &dyn Fn(&str) -> Option<String>, booted: &str) -> (Vec<(String, String)>, Option<String>, bool) {
    let mut lines = script_changes(env);
    let tries: u32 = env("dumbfwtries").and_then(|t| t.parse().ok()).unwrap_or(0);
    let mut news = (tries > 1).then(|| format!("emmc: failed tries before this one: {}; now on {booted}", tries - 1));
    let dir = env("dumbfwdir");
    if dir.as_deref() != Some(booted) {
        // None: an install from before folders per image.
        if let Some(d) = dir {
            news = Some(format!("emmc: {booted} booted instead of {d}: now the one in use"));
        }
        lines.push(("dumbfwdir".into(), booted.into()));
        lines.push(("dumbfwold".into(), booted.into()));
    }
    if env("dumbfwtries").as_deref() != Some("0") {
        lines.push(("dumbfwtries".into(), "0".into()));
    }
    // Told once: from now on `booted` counts as the newest.
    let newer = env("dumbfwnew").is_some_and(|n| n != booted);
    if newer {
        lines.push(("dumbfwnew".into(), booted.into()));
    }
    // An older firmware upgrades without setting `dumbfwnew`: then `booted` is the new one, not the fallback.
    (lines, news, newer && env("dumbfwold").as_deref() == Some(booted))
}

/// Called once our main loop runs: this boot counts as good. One environment write. Returns what
/// the user should know.
pub fn boot_succeeded(cmdline: &str) -> Option<Text> {
    let booted = booted_dir(cmdline);
    let (lines, news, old) = boot_lines(&getenv, &booted);
    if let Some(news) = news {
        say(&news);
    }
    if !lines.is_empty() {
        let names = lines.iter().map(|l| l.0.as_str()).collect::<Vec<_>>().join(", ");
        if let Err(e) = setenv(&lines) {
            say!("emmc: booted {booted}, setting {names} failed: {e}");
            return Some(messages::JOB_BOOT_SETUP_FAILED);
        }
        say!("emmc: booted {booted}, set {names}");
    }
    old.then_some(messages::JOB_OLD_VERSION)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |k: &str| map.get(k).cloned()
    }

    fn ours(extra: &[(&'static str, &'static str)]) -> Vec<(&'static str, &'static str)> {
        let mut e = ENV_SCRIPT.to_vec();
        e.extend_from_slice(extra);
        e
    }

    fn by_name(lines: &[(String, String)]) -> HashMap<&str, &str> {
        lines.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect()
    }

    fn base64(bytes: &[u8]) -> String {
        const ABC: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let n = chunk.iter().enumerate().fold(0u32, |n, (i, &b)| n | ((b as u32) << (16 - 8 * i)));
            for i in 0..4 {
                out.push(if i <= chunk.len() { ABC[((n >> (18 - 6 * i)) & 63) as usize] as char } else { '=' });
            }
        }
        out
    }

    #[test]
    fn base64_as_stock_writes_its_messages() {
        // startingMsg in stock's environment: ⡎⠞⠁⠗⠞⠊⠝⠛, "Starting".
        assert_eq!(base64(&[0x4e, 0x1e, 0x01, 0x17, 0x1e, 0x0a, 0x1d, 0x1b]), "Th4BFx4KHRs=");
    }

    #[test]
    fn the_active_folder_becomes_its_own_fallback() {
        let env = env_of(&ours(&[("dumbfwdir", "dumbfw-aa"), ("dumbfwold", "dumbfw-bb"), ("dumbfwtries", "0")]));
        assert_eq!(own_fallback_lines(&env, Some("dumbfw-aa")), [("dumbfwold".to_string(), "dumbfw-aa".to_string())]);
        // Nothing to write if it is already so, or on a first install.
        let env = env_of(&ours(&[("dumbfwdir", "dumbfw-aa"), ("dumbfwold", "dumbfw-aa")]));
        assert!(own_fallback_lines(&env, Some("dumbfw-aa")).is_empty());
        assert!(own_fallback_lines(&env_of(&[]), None).is_empty());
    }

    #[test]
    fn hook_changes_only_the_plain_power_on() {
        assert_eq!(STOCK_HOOK.replace("run bootToOSNormal; fi", "run testDumbfw; fi"), OUR_HOOK);
    }

    #[test]
    fn env_falls_back_to_the_old_folder_then_stock_and_keeps_the_restart_marker() {
        let env: HashMap<_, _> = ENV_SCRIPT.into_iter().collect();
        assert!(env["bootToDumbfw"].contains("boot_type_addr=${boot_type_addr}"));
        assert!(env["bootToDumbfw"].contains("dumbfwsrc=emmc dumbfwdir=${dumbfwdir};"));
        assert!(env["bootToDumbfw"].starts_with("run dumbfwmessage; run dumbfwvibrate; "));
        // As stock's bootToOSNormal: the message, then the cells on.
        let cells = [0x0e, 0x1e, 0x01, 0x17, 0x1e, 0x0a, 0x1d, 0x1b]; // ⠎⠞⠁⠗⠞⠊⠝⠛
        assert_eq!(env["dumbfwmessage"], format!("brdisp message 0 {}; brdisp enable 0", base64(&cells)));
        assert!(env["dumbfwvibrate"].starts_with("gpio set 59; ") && env["dumbfwvibrate"].ends_with("; gpio clear 59"));
        let test = env["testDumbfw"];
        assert!(test.starts_with("if test ${dumbfwtries} -lt 2; then setexpr dumbfwtries ${dumbfwtries} + 1; saveenv; run bootToDumbfw; fi; "));
        // The fallback is saved before it boots: it stays, whatever firmware is in it.
        assert!(test.contains("test ${dumbfwtries} -lt 4; then setexpr dumbfwtries ${dumbfwtries} + 1; setenv dumbfwdir ${dumbfwold}; saveenv; run bootToDumbfw; fi"));
        assert!(test.ends_with("; fi; run bootToOSNormal"));
        assert_eq!(env["dumbfwload"].matches(" && ").count(), 3);
        assert_eq!(env["dumbfwload"].matches("${dumbfwdir}/").count(), 3);
        assert!(env["dumbfwload"].starts_with("fatload mmc 0:2 0x23000000 ${dumbfwdir}/rootfs.cpio.uboot && "));
        assert!(env["dumbfwload"].contains("0x21000000 ${dumbfwdir}/${dtb_name} ") && env["dumbfwload"].contains("0x22000000 ${dumbfwdir}/zImage "));
        assert!(env["dumbfwload"].ends_with("bootz 0x22000000 0x23000000 0x21000000"), "kernel, RAM disk, dtb");
        // Only what stock's U-Boot ran for us before.
        assert!(!test.contains("test -n") && !test.contains('"'));
        assert!(env.values().all(|v| !v.contains('\n')));
        assert!(!env.contains_key("dumbfwdir") && !env.contains_key("dumbfwtries"));
    }

    #[test]
    fn emmc_token_and_folder() {
        assert!(booted_from_emmc("mem=262140k root=/dev/ram0 ro rootwait dumbfwsrc=emmc quiet"));
        assert!(!booted_from_emmc("root=/dev/ram0 xdumbfwsrc=emmc"));
        assert_eq!(booted_dir("rootwait dumbfwsrc=emmc dumbfwdir=dumbfw-0123abcd quiet"), "dumbfw-0123abcd");
        assert_eq!(booted_dir("rootwait dumbfwsrc=emmc"), "dumbfw", "an install from before folders");
        assert_eq!(booted_dir("dumbfwsrc=emmc dumbfwdir=/etc"), "dumbfw");
        assert_eq!(booted_dir("dumbfwsrc=emmc dumbfwdir="), "dumbfw");
    }

    #[test]
    fn a_folder_per_image() {
        let a = folder_name("x  zImage\n");
        assert_eq!(a, format!("dumbfw-{}", &image::sha256(b"x  zImage\n")[..8]));
        assert_ne!(a, folder_name("y  zImage\n"));
        assert!(is_image_dir(&a));
        assert!(is_image_dir("dumbfw"));
        for odd in ["dumbfw-", "dumbfw-xyz", "dumbfwx", "uImage", "dumbfw-0123456789abcdef0"] {
            assert!(!is_image_dir(odd), "{odd}");
        }
    }

    #[test]
    fn an_install_removes_all_but_the_active_folder_and_stock() {
        let names = ["zImage", "dumbfw", "dumbfw-11111111", "dumbfw-22222222", "System Volume Information", "dumbfw-notes"];
        assert_eq!(stale(names.into_iter(), Some("dumbfw-22222222")), ["dumbfw", "dumbfw-11111111"]);
        assert_eq!(stale(names.into_iter(), Some("dumbfw")), ["dumbfw-11111111", "dumbfw-22222222"]);
        assert_eq!(stale(names.into_iter(), None), ["dumbfw", "dumbfw-11111111", "dumbfw-22222222"]);
    }

    #[test]
    fn the_one_folder_an_install_keeps_is_the_fallback() {
        const NAMES: [&str; 5] = ["zImage", "dumbfw", "dumbfw-11111111", "dumbfw-22222222", "System Volume Information"];
        for (env, removed) in [
            (ours(&[("dumbfwdir", "dumbfw-22222222"), ("dumbfwold", "dumbfw-11111111")]), &["dumbfw", "dumbfw-11111111"]),
            (ours(&[("dumbfwdir", "dumbfw-22222222"), ("dumbfwold", "dumbfw-33333333")]), &["dumbfw", "dumbfw-11111111"]),
            (ours(&[]), &["dumbfw-11111111", "dumbfw-22222222"]), // from before folders per image
        ] {
            let mut now: HashMap<String, String> = env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            let active = active_dir(&env_of(&env)).unwrap();
            now.extend(own_fallback_lines(&env_of(&env), Some(&active)));
            let stale = stale(NAMES.into_iter(), Some(&active));
            assert_eq!(stale, *removed);
            assert_eq!(now["dumbfwold"], active);
        }
    }

    #[test]
    fn one_write_switches_to_the_new_folder_with_the_old_as_fallback() {
        let env = env_of(&ours(&[("dumbfwdir", "dumbfw-11111111"), ("dumbfwtries", "0")]));
        let active = active_dir(&env);
        assert_eq!(active.as_deref(), Some("dumbfw-11111111"));
        let lines = switch_lines(&env, "dumbfw-22222222", active.as_deref());
        let set = by_name(&lines);
        assert_eq!(set.len(), 4, "our variables are already right: {lines:?}");
        assert_eq!(set["dumbfwdir"], "dumbfw-22222222");
        assert_eq!(set["dumbfwold"], "dumbfw-11111111");
        assert_eq!(set["dumbfwtries"], "0");
    }

    #[test]
    fn a_reinstall_of_the_active_image_resets_the_tries_when_stuck() {
        // All four tries used up by a passing load failure: without the reset the next plain
        // power-on boots stock again.
        let env = env_of(&ours(&[("dumbfwdir", "dumbfw-11111111"), ("dumbfwold", "dumbfw-11111111"), ("dumbfwtries", "4")]));
        assert_eq!(active_dir(&env).as_deref(), Some("dumbfw-11111111"), "the already-in-use branch is taken");
        assert!(script_changes(&env).is_empty());
        assert_eq!(reinstall_lines(&env), [("dumbfwtries".to_string(), "0".to_string())]);
    }

    #[test]
    fn a_reinstall_leaves_the_tries_alone_when_they_are_already_zero() {
        let env = env_of(&ours(&[("dumbfwdir", "dumbfw-11111111"), ("dumbfwold", "dumbfw-11111111"), ("dumbfwtries", "0")]));
        assert!(reinstall_lines(&env).is_empty());
    }

    #[test]
    fn a_reinstall_still_writes_script_changes() {
        let env = env_of(&ours(&[("dumbfwdir", "dumbfw-11111111"), ("dumbfwold", "dumbfw-11111111"), ("dumbfwtries", "3"), ("dumbfwvibrate", "gpio set 59; sleep 0.5; gpio clear 59")]));
        let lines = reinstall_lines(&env);
        let set = by_name(&lines);
        assert_eq!(set["dumbfwvibrate"], VIBRATE);
        assert_eq!(set["dumbfwtries"], "0");
        assert_eq!(set.len(), 2, "only the changed variable and the tries: {set:?}");
    }

    #[test]
    fn a_first_install_writes_everything_and_has_no_fallback() {
        let env = env_of(&[("testRecoveryButton", STOCK_HOOK)]);
        assert_eq!(active_dir(&env), None);
        let lines = switch_lines(&env, "dumbfw-22222222", None);
        let set = by_name(&lines);
        assert_eq!(set["testRecoveryButton"], OUR_HOOK);
        assert_eq!(set["dumbfwold"], "dumbfw-22222222", "never empty: its tries would load from the root");
        assert_eq!(lines.len(), ENV_SCRIPT.len() + 4);
    }

    #[test]
    fn an_install_from_before_folders_has_dumbfw_as_its_folder() {
        let env = env_of(&[("testRecoveryButton", OUR_HOOK), ("dumbfwload", "fatload mmc 0:2 0x21000000 dumbfw/${dtb_name}"), ("dumbfwtries", "0")]);
        assert_eq!(active_dir(&env).as_deref(), Some("dumbfw"));
        // Its first boot of this firmware: our variables, and its folder named.
        let (lines, news, _) = boot_lines(&env, "dumbfw");
        let set = by_name(&lines);
        assert_eq!(news, None);
        assert_eq!(set["dumbfwdir"], "dumbfw");
        assert_eq!(set["dumbfwold"], "dumbfw");
        assert_eq!(set["dumbfwload"], ENV_SCRIPT[0].1);
        assert!(!set.contains_key("dumbfwtries"));
    }

    #[test]
    fn a_good_boot_resets_the_tries_and_nothing_else() {
        let env = env_of(&ours(&[("dumbfwdir", "dumbfw-22222222"), ("dumbfwold", "dumbfw-11111111"), ("dumbfwtries", "1")]));
        let (lines, news, _) = boot_lines(&env, "dumbfw-22222222");
        assert_eq!(lines, [("dumbfwtries".to_string(), "0".to_string())]);
        assert_eq!(news, None);
        let env = env_of(&ours(&[("dumbfwdir", "dumbfw-22222222"), ("dumbfwold", "dumbfw-11111111"), ("dumbfwtries", "2")]));
        assert_eq!(boot_lines(&env, "dumbfw-22222222").1.as_deref(), Some("emmc: failed tries before this one: 1; now on dumbfw-22222222"));
        let env = env_of(&ours(&[("dumbfwdir", "dumbfw-22222222"), ("dumbfwtries", "0")]));
        assert!(boot_lines(&env, "dumbfw-22222222").0.is_empty(), "nothing to write: no write");
    }

    #[test]
    fn a_boot_of_the_fallback_is_logged_and_it_stays_active() {
        // U-Boot saved the switch itself.
        let env = env_of(&ours(&[("dumbfwdir", "dumbfw-11111111"), ("dumbfwold", "dumbfw-11111111"), ("dumbfwtries", "3")]));
        let (lines, news, _) = boot_lines(&env, "dumbfw-11111111");
        assert_eq!(lines, [("dumbfwtries".to_string(), "0".to_string())]);
        assert_eq!(news.as_deref(), Some("emmc: failed tries before this one: 2; now on dumbfw-11111111"));
    }

    /// As much of U-Boot as our script uses. A `run` gives the folder it started, if any.
    struct UBoot {
        saved: HashMap<String, String>,
        ram: HashMap<String, String>,
        /// The folders that load.
        loads: Vec<&'static str>,
    }

    impl UBoot {
        /// After an install of `new` with `active` in use.
        fn installed(new: &str, active: &'static str, loads: &[&'static str]) -> UBoot {
            let env = ours(&[("dumbfwdir", active), ("dumbfwold", active), ("dumbfwtries", "0")]);
            let mut saved: HashMap<String, String> = env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            saved.extend(switch_lines(&env_of(&env), new, Some(active)));
            UBoot { saved, ram: HashMap::new(), loads: loads.to_vec() }
        }

        /// The folder a power-on starts, or "stock".
        fn power_on(&mut self) -> String {
            self.ram = self.saved.clone();
            self.run("testDumbfw").expect("a script that ends must start stock")
        }

        /// What our firmware does once it runs: the line it logs, and whether it is the fallback.
        fn good_boot(&mut self, folder: &str) -> (Option<String>, bool) {
            let saved = self.saved.clone();
            let (lines, news, old) = boot_lines(&|k| saved.get(k).cloned(), folder);
            self.saved.extend(lines);
            (news, old)
        }

        fn run(&mut self, name: &str) -> Option<String> {
            if name == "bootToOSNormal" {
                return Some("stock".into());
            }
            let script = self.ram[name].clone();
            let mut skip = false;
            for step in script.split(';').map(str::trim) {
                let step = step.strip_prefix("then ").unwrap_or(step);
                if step == "fi" {
                    skip = false;
                    continue;
                }
                if skip {
                    continue;
                }
                let step = self.ram.iter().fold(step.to_string(), |s, (k, v)| s.replace(&format!("${{{k}}}"), v));
                match step.split(' ').collect::<Vec<_>>()[..] {
                    ["if", "test", a, "-lt", b] => skip = a.parse::<u32>().unwrap() >= b.parse().unwrap(),
                    ["setexpr", name, a, "+", b] => {
                        let sum = a.parse::<u32>().unwrap() + b.parse::<u32>().unwrap();
                        self.ram.insert(name.into(), sum.to_string());
                    }
                    ["setenv", name, ref value @ ..] => {
                        self.ram.insert(name.into(), value.join(" "));
                    }
                    ["saveenv"] => self.saved = self.ram.clone(),
                    ["run", name] => {
                        if let Some(folder) = self.run(name) {
                            return Some(folder);
                        }
                    }
                    ["fatload", ..] => return self.loads.iter().find(|f| step.matches(&format!(" {f}/")).count() == 3).map(|f| f.to_string()),
                    ["brdisp" | "gpio" | "sleep", ..] => {}
                    _ => panic!("U-Boot step not known here: {step}"),
                }
            }
            None
        }
    }

    #[test]
    fn power_ons_go_from_the_new_image_to_the_old_one_to_stock() {
        const NEW: &str = "dumbfw-22222222";
        const OLD: &str = "dumbfw-11111111";
        // Which load, which of those run well, what each power-on starts, and what the good
        // one logs.
        let both = &[NEW, OLD][..];
        for (loads, good, starts, failed) in [
            (both, both, &[NEW, NEW][..], None),
            (both, &[OLD], &[NEW, NEW, OLD, OLD], Some(2)),
            (&[OLD], &[OLD], &[OLD, OLD], Some(1)),
            (both, &[], &[NEW, NEW, OLD, OLD, "stock", "stock"], None),
            (&[OLD], &[], &[OLD, OLD, OLD, "stock"], None),
            (&[NEW], &[], &[NEW, NEW, "stock", "stock"], None),
            (&[], &[], &["stock", "stock"], None),
        ] {
            let mut uboot = UBoot::installed(NEW, OLD, loads);
            let mut news = Vec::new();
            for start in starts {
                let started = uboot.power_on();
                assert_eq!(started, *start, "loads {loads:?}, good {good:?}");
                if good.contains(&started.as_str()) {
                    news.extend(Some(uboot.good_boot(&started)).filter(|n| *n != (None, false)));
                    assert_eq!((&uboot.saved["dumbfwdir"], uboot.saved["dumbfwtries"].as_str()), (&started, "0"));
                }
            }
            let line = failed.map(|n| (Some(format!("emmc: failed tries before this one: {n}; now on {OLD}")), true));
            assert_eq!(news, Vec::from_iter(line));
        }
        // It hangs only once.
        let mut uboot = UBoot::installed(NEW, OLD, both);
        assert_eq!((uboot.power_on(), uboot.power_on()), (NEW.into(), NEW.into()));
        uboot.good_boot(NEW);
        assert_eq!((uboot.power_on(), uboot.power_on(), uboot.power_on()), (NEW.into(), NEW.into(), OLD.into()), "a fresh count");
    }

    #[test]
    fn the_fallback_is_told_once_after_each_upgrade() {
        const OLD: &str = "dumbfw-11111111";
        let fail = |uboot: &mut UBoot, times| (0..times).for_each(|_| drop(uboot.power_on()));
        let good = |uboot: &mut UBoot| {
            let started = uboot.power_on();
            let old = uboot.good_boot(&started).1;
            (started, old)
        };
        let mut uboot = UBoot::installed("dumbfw-22222222", OLD, &[OLD, "dumbfw-22222222", "dumbfw-33333333"]);
        fail(&mut uboot, 1);
        assert_eq!(good(&mut uboot), ("dumbfw-22222222".into(), false), "a try that failed, no fallback");
        fail(&mut uboot, 2);
        assert_eq!(good(&mut uboot), (OLD.into(), true));
        fail(&mut uboot, 1);
        assert_eq!(good(&mut uboot), (OLD.into(), false), "told already");
        // The next upgrade, also by a firmware that doesn't know `dumbfwnew`.
        for knows in [true, false] {
            let mut uboot = UBoot { saved: uboot.saved.clone(), ram: HashMap::new(), loads: uboot.loads.clone() };
            let saved = uboot.saved.clone();
            let lines = switch_lines(&|k| saved.get(k).cloned(), "dumbfw-33333333", Some(OLD));
            uboot.saved.extend(lines.into_iter().filter(|(k, _)| knows || k != "dumbfwnew"));
            assert_eq!(good(&mut uboot), ("dumbfw-33333333".into(), false));
            fail(&mut uboot, 2);
            assert_eq!(good(&mut uboot), (OLD.into(), true));
        }
    }

    #[test]
    fn a_boot_from_another_folder_than_the_active_one_makes_it_active() {
        let env = env_of(&ours(&[("dumbfwdir", "dumbfw-22222222"), ("dumbfwold", "dumbfw-11111111"), ("dumbfwtries", "1")]));
        let (lines, news, _) = boot_lines(&env, "dumbfw-11111111");
        let set = by_name(&lines);
        assert_eq!(set["dumbfwdir"], "dumbfw-11111111");
        assert_eq!(set["dumbfwold"], "dumbfw-11111111");
        assert_eq!(set["dumbfwtries"], "0");
        assert_eq!(news.as_deref(), Some("emmc: dumbfw-11111111 booted instead of dumbfw-22222222: now the one in use"));
    }

    #[test]
    fn a_new_firmware_writes_its_own_variables_at_boot() {
        let env = env_of(&[("testRecoveryButton", OUR_HOOK), ("dumbfwdir", "dumbfw-22222222"), ("dumbfwtries", "1"), ("dumbfwvibrate", "gpio set 59; sleep 0.5; gpio clear 59")]);
        let (lines, ..) = boot_lines(&env, "dumbfw-22222222");
        let set = by_name(&lines);
        assert_eq!(set["dumbfwvibrate"], VIBRATE);
        assert!(set.contains_key("testDumbfw") && set.contains_key("bootToDumbfw"));
        assert!(!set.contains_key("testRecoveryButton"));
    }

    #[test]
    fn the_script_only_uses_names_that_exist() {
        let env = HashMap::from(ENV_SCRIPT);
        for v in env.values() {
            for name in v.split("run ").skip(1).map(|r| r.split(';').next().unwrap().trim()) {
                assert!(env.contains_key(name) || ["bootToOSNormal", "bootToRecovery"].contains(&name), "run {name}");
            }
            for name in v.split("${").skip(1).map(|r| r.split('}').next().unwrap()).filter(|n| n.starts_with("dumbfw")) {
                assert!(["dumbfwdir", "dumbfwold", "dumbfwtries"].contains(&name), "{name}");
            }
        }
    }

    #[test]
    fn an_uninstall_clears_all_an_install_writes() {
        let gone = uninstall_lines();
        assert_eq!(gone[0].0, "testRecoveryButton");
        let gone = by_name(&gone);
        for (k, _) in switch_lines(&|_| None, "dumbfw-11111111", None) {
            let want = if k == "testRecoveryButton" { STOCK_HOOK } else { "" };
            assert_eq!(gone.get(k.as_str()), Some(&want), "{k}");
        }
    }
}
