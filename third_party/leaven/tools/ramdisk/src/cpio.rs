//! The newc ("070701") cpio format the kernel unpacks an initramfs from.
//!
//! Each member is a 110-byte ASCII header, the NUL-terminated name and the
//! data, with the name and data each padded to four bytes. A `TRAILER!!!`
//! member ends the archive, which is then padded to 512 bytes.

use std::collections::HashSet;

/// File types, as the top bits of a cpio mode.
pub const S_IFDIR: u32 = 0o040000;
pub const S_IFREG: u32 = 0o100000;
pub const S_IFLNK: u32 = 0o120000;
pub const S_IFCHR: u32 = 0o020000;
pub const S_IFBLK: u32 = 0o060000;

const TRAILER: &str = "TRAILER!!!";

#[derive(Debug, PartialEq)]
pub struct Member {
    pub name: String,
    /// File type and permission bits.
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    /// Contents of a regular file, or the target of a symlink.
    pub data: Vec<u8>,
    pub rdev_major: u32,
    pub rdev_minor: u32,
}

/// Archive `members` in order. Inode numbers count up from 1 in that order;
/// every link count is 1 and every timestamp is 0.
pub fn write(members: &[Member]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (index, member) in members.iter().enumerate() {
        check_name(&member.name)?;
        if !seen.insert(member.name.as_str()) {
            return Err(format!("{} appears twice", member.name));
        }
        let ino = u32::try_from(index + 1).map_err(|_| "too many members")?;
        append(&mut out, member, ino)?;
    }
    let trailer = Member {
        name: TRAILER.into(),
        mode: 0,
        uid: 0,
        gid: 0,
        data: Vec::new(),
        rdev_major: 0,
        rdev_minor: 0,
    };
    append(&mut out, &trailer, 0)?;
    pad(&mut out, 512);
    Ok(out)
}

fn append(out: &mut Vec<u8>, member: &Member, ino: u32) -> Result<(), String> {
    let size = u32::try_from(member.data.len())
        .map_err(|_| format!("{} is larger than cpio allows", member.name))?;
    let name_size = u32::try_from(member.name.len() + 1).map_err(|_| "name too long")?;
    let fields = [
        ino,
        member.mode,
        member.uid,
        member.gid,
        1, // nlink
        0, // mtime
        size,
        0, // devmajor
        0, // devminor
        member.rdev_major,
        member.rdev_minor,
        name_size,
        0, // check, unused by 070701
    ];
    out.extend_from_slice(b"070701");
    for field in fields {
        out.extend_from_slice(format!("{field:08x}").as_bytes());
    }
    out.extend_from_slice(member.name.as_bytes());
    out.push(0);
    pad(out, 4);
    out.extend_from_slice(&member.data);
    pad(out, 4);
    Ok(())
}

fn pad(out: &mut Vec<u8>, to: usize) {
    out.resize(out.len().next_multiple_of(to), 0);
}

/// Accept only relative, normalized names the kernel unpacks where expected.
fn check_name(name: &str) -> Result<(), String> {
    let bad = name.is_empty()
        || name == TRAILER
        || name.starts_with('/')
        || name.contains(['\\', '\0'])
        || name.split('/').any(|part| matches!(part, "" | "." | ".."));
    if bad {
        return Err(format!("{name:?} is not a safe, normalized cpio name"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, data: &[u8]) -> Member {
        Member {
            name: name.into(),
            mode: S_IFREG | 0o755,
            uid: 0,
            gid: 0,
            data: data.to_vec(),
            rdev_major: 0,
            rdev_minor: 0,
        }
    }

    #[test]
    fn writes_newc_headers_padding_and_trailer() {
        let archive = write(&[file("program", b"abcde")]).unwrap();
        assert_eq!(archive.len(), 512);
        // Header fields: ino 1, mode, uid, gid, nlink 1, mtime 0, size 5.
        let expected = concat!(
            "070701", "00000001", "000081ed", "00000000", "00000000", "00000001", "00000000",
            "00000005"
        );
        assert_eq!(&archive[..62], expected.as_bytes());
        // The name ends at 110 + 8 = 118 and pads to 120, then the data.
        assert_eq!(&archive[110..118], b"program\0");
        assert_eq!(&archive[120..125], b"abcde");
        assert_eq!(&archive[125..128], &[0, 0, 0]);
        assert_eq!(&archive[128..134], b"070701");
        assert_eq!(&archive[128 + 110..128 + 121], b"TRAILER!!!\0");
        assert!(archive[128 + 121..].iter().all(|&b| b == 0));
    }

    #[test]
    fn rejects_unsafe_or_repeated_names() {
        for name in ["", "/etc", "a/../b", "a//b", "./a", "a\\b", "TRAILER!!!"] {
            assert!(write(&[file(name, b"")]).is_err(), "{name:?}");
        }
        assert!(write(&[file("a", b""), file("a", b"")])
            .unwrap_err()
            .contains("twice"));
    }
}
