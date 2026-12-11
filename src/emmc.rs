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

/// SHA-256 (FIPS 180-4), to check an image against its `SHA256SUMS`.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
    let mut padded = data.to_vec();
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend((data.len() as u64 * 8).to_be_bytes());
    for block in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(block[4 * i..4 * i + 4].try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            (hh, g, f, e, d, c, b, a) = (g, f, e, d.wrapping_add(t1), c, b, a, t1.wrapping_add(t2));
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 32];
    for (i, x) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&x.to_be_bytes());
    }
    out
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Each image file's hash from a `SHA256SUMS` text (`sha256sum` output, `./` allowed);
/// every one must be there.
fn sums(text: &str) -> Result<Vec<(&'static str, String)>, String> {
    FILES
        .iter()
        .map(|f| {
            let line = text.lines().find(|l| l.split_whitespace().nth(1).is_some_and(|n| n.trim_start_matches('*').trim_start_matches("./") == *f));
            let hash = line.and_then(|l| l.split_whitespace().next()).filter(|h| h.len() == 64);
            hash.map(|h| (*f, h.to_ascii_lowercase())).ok_or(format!("{f} not in SHA256SUMS"))
        })
        .collect()
}

/// Whether `dir` holds a whole image as its `SHA256SUMS` says; the hashes if so.
pub fn check_image(dir: &str, feed: &dyn Fn()) -> Result<Vec<(&'static str, String)>, String> {
    let text = fs::read_to_string(format!("{dir}/SHA256SUMS")).map_err(|e| format!("SHA256SUMS: {e}"))?;
    let sums = sums(&text)?;
    for (f, want) in &sums {
        let data = fs::read(format!("{dir}/{f}")).map_err(|e| format!("{f}: {e}"))?;
        feed();
        if hex(&sha256(&data)) != *want {
            return Err(format!("{f} doesn't match SHA256SUMS"));
        }
    }
    Ok(sums)
}

/// Copies the image from `src` (the stick) next to the old one as `.new` files, checks those
/// after a remount (so the eMMC is read, not the page cache), and only then puts them in
/// place: the old image stays whole until the renames, which take a moment. Stock's own
/// files are never touched. `feed` keeps the watchdog quiet between steps.
fn copy_image(src: &str, sums: &[(&str, String)], feed: &dyn Fn()) -> Result<(), String> {
    let dir = format!("{MNT}/{DIR}");
    let new = |f: &str| format!("{dir}/{f}.new");
    let step = |ro: bool, work: &dyn Fn() -> Result<(), String>| -> Result<(), String> {
        mount_part(ro)?;
        let done = work();
        sys::umount(MNT);
        done
    };
    let copied = step(false, &|| {
        let _ = fs::create_dir(&dir);
        for (f, _) in sums {
            fs::copy(format!("{src}/{f}"), new(f)).map_err(|e| format!("copy {f}: {e}"))?;
            fs::File::open(new(f)).and_then(|t| t.sync_all()).map_err(|e| format!("sync {f}: {e}"))?;
            feed();
        }
        Ok(())
    })
    .and_then(|_| {
        step(true, &|| {
            for (f, want) in sums {
                let data = fs::read(new(f)).map_err(|e| format!("read back {f}: {e}"))?;
                feed();
                if hex(&sha256(&data)) != *want {
                    return Err(format!("{f} differs after copying"));
                }
            }
            Ok(())
        })
    });
    if let Err(e) = copied {
        let _ = step(false, &|| {
            sums.iter().for_each(|(f, _)| drop(fs::remove_file(new(f))));
            Ok(())
        });
        return Err(e);
    }
    step(false, &|| {
        for (f, _) in sums {
            fs::rename(new(f), format!("{dir}/{f}")).map_err(|e| format!("rename {f}: {e}"))?;
        }
        fs::File::open(&dir).and_then(|d| d.sync_all()).map_err(|e| format!("sync {DIR}: {e}"))
    })?;
    sys::sync();
    Ok(())
}

/// Installs the image in `src` on the eMMC, or upgrades it: the image is checked against
/// its `SHA256SUMS` first, and only bootloader variables that differ are written.
pub fn install(src: &str, feed: &dyn Fn()) -> Result<(), String> {
    let hook = getenv("testRecoveryButton").ok_or("cannot read testRecoveryButton")?;
    if hook != STOCK_HOOK && hook != OUR_HOOK {
        return Err(format!("unknown testRecoveryButton, left alone: {hook}"));
    }
    let sums = check_image(src, feed)?;
    if hook == STOCK_HOOK {
        // Lands in the stick log: the environment as it was, for undoing by hand.
        say!("emmc: environment before install:\n{}", run(&["/usr/sbin/fw_printenv"]).unwrap_or_default());
    }
    copy_image(src, &sums, feed)?;
    feed();
    let changed: Vec<_> = env_script().into_iter().filter(|(k, v)| getenv(k).as_deref() != Some(v)).collect();
    if changed.is_empty() { Ok(()) } else { setenv(&changed) }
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
        let _ = fs::remove_file(format!("{MNT}/{DIR}/{f}.new"));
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
    fn sha256_known_answers() {
        assert_eq!(hex(&sha256(b"")), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(hex(&sha256(b"abc")), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let two_blocks = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
        assert_eq!(hex(&sha256(two_blocks)), "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1");
        assert_eq!(hex(&sha256(&[b'a'; 1000])), "41edece42d63e8d9bf515a9ba6932e1c20cbc9f5a5d134645adb5db1b9737ea3");
    }

    #[test]
    fn sums_need_every_file() {
        let h = |c: char| c.to_string().repeat(64);
        let text = format!("{}  zImage\n{}  rootfs.cpio.uboot\n{}  ./bread-sama5d3_bi40.dtb\n{} *./bread-sama5d3_br20.dtb\n{}  ./bread-sama5d3_qt40.dtb\n", h('a'), h('b'), h('c'), h('d'), h('E'));
        let got = sums(&text).unwrap();
        assert_eq!(got.len(), 5);
        assert_eq!(got[0], ("zImage", h('a')));
        assert_eq!(got[3].1, h('d'));
        assert_eq!(got[4].1, h('e'));
        assert!(sums(&text.replace("  zImage", "  zImage2")).is_err());
        assert!(sums(&text.replace(&h('b'), "abc")).is_err());
    }

    #[test]
    fn a_whole_image_checks_and_a_damaged_one_doesnt() {
        let dir = std::env::temp_dir().join(format!("dumbfw-image-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let mut text = String::new();
        for f in FILES {
            fs::write(dir.join(f), f.as_bytes()).unwrap();
            text += &format!("{}  {f}\n", hex(&sha256(f.as_bytes())));
        }
        fs::write(dir.join("SHA256SUMS"), &text).unwrap();
        let d = dir.to_str().unwrap();
        assert_eq!(check_image(d, &|| {}).unwrap().len(), 5);
        fs::write(dir.join("zImage"), b"damaged").unwrap();
        assert_eq!(check_image(d, &|| {}).unwrap_err(), "zImage doesn't match SHA256SUMS");
        fs::remove_file(dir.join("SHA256SUMS")).unwrap();
        assert!(check_image(d, &|| {}).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn emmc_token() {
        assert!(booted_from_emmc("mem=262140k root=/dev/ram0 ro rootwait dumbfwsrc=emmc quiet"));
        assert!(!booted_from_emmc("root=/dev/ram0 xdumbfwsrc=emmc"));
    }
}
