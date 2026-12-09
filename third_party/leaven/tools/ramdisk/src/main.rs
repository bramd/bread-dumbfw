//! Pack the Leaven recovery ramdisk, `rootfs.cpio.uboot`.
//!
//! The input lists the archive's members in the kernel's `gen_init_cpio`
//! format (see `usr/gen_init_cpio.c`), one per line, in archive order:
//!
//! ```text
//! dir   <name> <mode> <uid> <gid>
//! file  <name> <location> <mode> <uid> <gid>
//! slink <name> <target> <mode> <uid> <gid>
//! nod   <name> <mode> <uid> <gid> <c|b> <major> <minor>
//! ```
//!
//! Modes are octal permission bits; the keyword gives the file type. Blank
//! lines and lines starting with `#` are skipped. Unlike `gen_init_cpio`,
//! inode numbers count up from 1, every link count is 1, every timestamp is 0,
//! and hard links aren't supported.
//!
//! The archive is compressed with gzip and wrapped in a U-Boot legacy image
//! header (Linux, ARM, ramdisk, no U-Boot compression), which is how the
//! vendor U-Boot loads it. The compressor is the pure-Rust one pinned in
//! Cargo.lock, so the same members always give the same bytes.

mod cpio;

use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::ExitCode;

use flate2::{read::GzDecoder, Compression, Crc, GzBuilder};

const UIMAGE_MAGIC: u32 = 0x2705_1956;
const UIMAGE_HEADER: usize = 64;
const IH_OS_LINUX: u8 = 5;
const IH_ARCH_ARM: u8 = 2;
const IH_TYPE_RAMDISK: u8 = 3;
const IH_COMP_NONE: u8 = 0;
const UIMAGE_NAME: &[u8] = b"NLS user maint v1 - UNTESTED";

type Result<T> = std::result::Result<T, String>;

const USAGE: &str = "usage: ramdisk SPEC OUTPUT

Packs the members listed in SPEC (gen_init_cpio format) into a gzip cpio
archive in a U-Boot ramdisk image, writes it to OUTPUT, and checks it.";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.as_slice() {
        [spec, output] => run(Path::new(spec), Path::new(output)),
        _ => Err(USAGE.into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("ramdisk: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(spec: &Path, output: &Path) -> Result<()> {
    let text = fs::read_to_string(spec).map_err(at(spec))?;
    let members = parse_spec(&text, |location| fs::read(location).map_err(at(location)))?;
    let archive = cpio::write(&members)?;
    let image = uimage(&gzip(&archive)?)?;
    check(&image, &archive)?;
    write_atomically(output, &image)
}

/// Turn an I/O error into a message naming `path`.
fn at(path: &Path) -> impl Fn(io::Error) -> String + '_ {
    move |e| format!("{}: {e}", path.display())
}

fn write_atomically(path: &Path, data: &[u8]) -> Result<()> {
    let partial = path.with_extension("partial");
    fs::write(&partial, data).map_err(at(&partial))?;
    fs::rename(&partial, path).map_err(at(path))
}

/// Parse a gen_init_cpio list, reading each file's contents with `read`.
fn parse_spec(
    text: &str,
    mut read: impl FnMut(&Path) -> Result<Vec<u8>>,
) -> Result<Vec<cpio::Member>> {
    let mut members = Vec::new();
    for (number, line) in text.lines().enumerate() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.is_empty() || fields[0].starts_with('#') {
            continue;
        }
        let member = parse_line(&fields, &mut read)
            .map_err(|message| format!("line {}: {message}", number + 1))?;
        members.push(member);
    }
    Ok(members)
}

fn parse_line(
    fields: &[&str],
    read: &mut impl FnMut(&Path) -> Result<Vec<u8>>,
) -> Result<cpio::Member> {
    let member = |name: &str, kind, mode, uid, gid, data| -> Result<cpio::Member> {
        Ok(cpio::Member {
            name: name.strip_prefix('/').unwrap_or(name).into(),
            mode: kind | octal_mode(mode)?,
            uid: number(uid)?,
            gid: number(gid)?,
            data,
            rdev_major: 0,
            rdev_minor: 0,
        })
    };
    match fields {
        ["dir", name, mode, uid, gid] => member(name, cpio::S_IFDIR, mode, uid, gid, Vec::new()),
        ["file", name, location, mode, uid, gid] => {
            let data = read(Path::new(location))?;
            member(name, cpio::S_IFREG, mode, uid, gid, data)
        }
        ["slink", name, target, mode, uid, gid] => member(
            name,
            cpio::S_IFLNK,
            mode,
            uid,
            gid,
            target.as_bytes().to_vec(),
        ),
        ["nod", name, mode, uid, gid, kind, major, minor] => {
            let kind = match *kind {
                "c" => cpio::S_IFCHR,
                "b" => cpio::S_IFBLK,
                other => return Err(format!("device type {other:?} is not c or b")),
            };
            let mut node = member(name, kind, mode, uid, gid, Vec::new())?;
            node.rdev_major = number(major)?;
            node.rdev_minor = number(minor)?;
            Ok(node)
        }
        [keyword, ..] if ["dir", "file", "slink", "nod"].contains(keyword) => {
            Err(format!("wrong number of fields for {keyword}"))
        }
        [keyword, ..] => Err(format!("unsupported type {keyword:?}")),
        [] => unreachable!("blank lines are skipped"),
    }
}

fn octal_mode(text: &str) -> Result<u32> {
    match u32::from_str_radix(text, 8) {
        Ok(mode) if mode <= 0o7777 => Ok(mode),
        _ => Err(format!("{text:?} is not an octal permission mode")),
    }
}

fn number(text: &str) -> Result<u32> {
    text.parse()
        .map_err(|_| format!("{text:?} is not a number"))
}

/// Gzip with no name and a zero timestamp, at the best compression level.
fn gzip(data: &[u8]) -> Result<Vec<u8>> {
    let mut encoder = GzBuilder::new()
        .mtime(0)
        .write(Vec::new(), Compression::best());
    encoder.write_all(data).map_err(|e| format!("gzip: {e}"))?;
    encoder.finish().map_err(|e| format!("gzip: {e}"))
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = Crc::new();
    crc.update(data);
    crc.sum()
}

/// Wrap `payload` in a U-Boot legacy image header with a zero timestamp and
/// load address, as the vendor U-Boot expects for a ramdisk.
fn uimage(payload: &[u8]) -> Result<Vec<u8>> {
    let size = u32::try_from(payload.len()).map_err(|_| "the ramdisk is over 4 GiB")?;
    let mut header = [0u8; UIMAGE_HEADER];
    header[0..4].copy_from_slice(&UIMAGE_MAGIC.to_be_bytes());
    // Bytes 4..8 hold the header CRC, computed below with this field zero.
    // Timestamp, load address and entry point stay zero.
    header[12..16].copy_from_slice(&size.to_be_bytes());
    header[24..28].copy_from_slice(&crc32(payload).to_be_bytes());
    header[28] = IH_OS_LINUX;
    header[29] = IH_ARCH_ARM;
    header[30] = IH_TYPE_RAMDISK;
    header[31] = IH_COMP_NONE;
    header[32..32 + UIMAGE_NAME.len()].copy_from_slice(UIMAGE_NAME);
    let header_crc = crc32(&header);
    header[4..8].copy_from_slice(&header_crc.to_be_bytes());
    Ok([&header[..], payload].concat())
}

/// Check both CRCs and that the payload decompresses to exactly `archive`.
fn check(image: &[u8], archive: &[u8]) -> Result<()> {
    if image.len() < UIMAGE_HEADER {
        return Err("the image is shorter than a U-Boot header".into());
    }
    let word = |offset: usize| u32::from_be_bytes(image[offset..offset + 4].try_into().unwrap());
    if word(0) != UIMAGE_MAGIC {
        return Err("the image has no U-Boot header".into());
    }
    let mut header = image[..UIMAGE_HEADER].to_vec();
    header[4..8].fill(0);
    let payload = &image[UIMAGE_HEADER..];
    if crc32(&header) != word(4) {
        return Err("the image header CRC is wrong".into());
    }
    if word(12) as usize != payload.len() || crc32(payload) != word(24) {
        return Err("the image payload length or CRC is wrong".into());
    }
    let mut unpacked = Vec::new();
    GzDecoder::new(payload)
        .read_to_end(&mut unpacked)
        .map_err(|e| format!("the payload does not decompress: {e}"))?;
    if unpacked != archive {
        return Err("the payload does not decompress to the archive".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEC: &str = "\
# A comment, then a blank line.

dir /usr 755 0 0
dir usr/bin 755 0 0
file /usr/bin/busybox busybox 755 0 0
slink /usr/bin/sh busybox 777 0 0
nod /dev/console 600 0 0 c 5 1
file /etc/shadow shadow 600 0 0
";

    fn members() -> Vec<cpio::Member> {
        parse_spec(
            SPEC,
            |path| Ok(format!("<{}>", path.display()).into_bytes()),
        )
        .unwrap()
    }

    #[test]
    fn parses_gen_init_cpio_lines() {
        let members = members();
        let summary: Vec<(&str, u32, &[u8])> = members
            .iter()
            .map(|m| (m.name.as_str(), m.mode, m.data.as_slice()))
            .collect();
        assert_eq!(
            summary,
            [
                ("usr", 0o040755, &b""[..]),
                ("usr/bin", 0o040755, b""),
                ("usr/bin/busybox", 0o100755, b"<busybox>"),
                ("usr/bin/sh", 0o120777, b"busybox"),
                ("dev/console", 0o020600, b""),
                ("etc/shadow", 0o100600, b"<shadow>"),
            ]
        );
        assert_eq!((members[4].rdev_major, members[4].rdev_minor), (5, 1));
    }

    #[test]
    fn rejects_malformed_lines() {
        for line in [
            "dir /usr 755 0",
            "file /a a 755 0 0 /hardlink",
            "dir /usr 0x755 0 0",
            "dir /usr 17777 0 0",
            "nod /dev/x 600 0 0 p 1 1",
            "pipe /fifo 644 0 0",
            "dir /usr 755 root 0",
        ] {
            let error = parse_spec(line, |_| Ok(Vec::new())).unwrap_err();
            assert!(error.starts_with("line 1: "), "{line}: {error}");
        }
    }

    #[test]
    fn image_has_valid_header_and_is_reproducible() {
        let archive = cpio::write(&members()).unwrap();
        let image = uimage(&gzip(&archive).unwrap()).unwrap();
        check(&image, &archive).unwrap();
        assert_eq!(&image[28..32], &[5, 2, 3, 0]);
        assert_eq!(&image[8..12], &[0; 4], "timestamp");
        // gzip: no file name, zero mtime, "unknown" OS.
        assert_eq!(&image[64..68], &[0x1f, 0x8b, 8, 0]);
        assert_eq!(&image[68..72], &[0; 4]);
        assert_eq!(image[73], 255);
        assert_eq!(image, uimage(&gzip(&archive).unwrap()).unwrap());
    }

    #[test]
    fn check_catches_corruption() {
        let archive = cpio::write(&members()).unwrap();
        let image = uimage(&gzip(&archive).unwrap()).unwrap();
        for offset in [10, 100, image.len() - 1] {
            let mut bad = image.clone();
            bad[offset] ^= 1;
            assert!(check(&bad, &archive).is_err(), "byte {offset}");
        }
        assert!(check(&image, b"other").is_err());
    }
}
