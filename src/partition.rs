// SPDX-License-Identifier: MIT
//! Files on stock's ext4 partitions. Stock formats its profile partition when it fails to
//! mount, so damaging that would cost the user every setting:
//! - The kernel refuses writes to a partition, except during `change_files`. A read-only
//!   mount is not enough: ext4 still replays the journal and cleans up orphans.
//! - Each file stays the old one or becomes the new one, also when the power fails halfway,
//!   and nothing is ever repaired or formatted.
//!
//! Everything here can take a while, so it does not belong in the main loop.

use crate::{msleep, say, sys};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{fchown, FileExt, MetadataExt, OpenOptionsExt};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const MNT: &str = "/run/partition";
const FLAGS: libc::c_ulong = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;

/// One mount at a time.
static MOUNTED: Mutex<()> = Mutex::new(());

fn err(what: &'static str) -> impl Fn(io::Error) -> String {
    move |e| format!("{what}: {e}")
}

fn read_locked<T>(part: &str, read: impl FnOnce(&str) -> T) -> Result<T, String> {
    sys::set_block_read_only(part, true).map_err(err("write protect"))?;
    fs::create_dir_all(MNT).map_err(err("mount point"))?;
    // errors=continue: the partition's own setting could be to panic.
    sys::mount(part, MNT, "ext4", FLAGS | libc::MS_RDONLY, "noload,errors=continue").map_err(err("mount"))?;
    let result = read(MNT);
    let _ = sys::unmount(MNT);
    Ok(result)
}

/// Mounts a partition without a single write to it, and gives `read` the folder.
pub fn read<T>(part: &str, read: impl FnOnce(&str) -> T) -> Result<T, String> {
    let _mounted = MOUNTED.lock().unwrap();
    read_locked(part, read)
}

/// A whole text file; an error when it is larger than `max`.
fn read_text(path: &str, max: u64) -> Result<String, String> {
    let mut bytes = Vec::new();
    File::open(path).and_then(|f| f.take(max + 1).read_to_end(&mut bytes)).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > max {
        return Err(format!("more than {max} bytes"));
    }
    String::from_utf8(bytes).map_err(|_| "not UTF-8".into())
}

/// Like `read_text`, but None when the file isn't there at all.
pub fn read_text_if_there(path: &str, max: u64) -> Result<Option<String>, String> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
        Ok(_) => read_text(path, max).map(Some),
    }
}

/// Whether ext4 noted damage in its superblock. Then we keep our hands off.
fn has_errors(part: &str) -> io::Result<bool> {
    const STATE: u64 = 1024 + 0x3a;
    const ERROR_FS: u16 = 2;
    let mut state = [0; 2];
    File::open(part)?.read_exact_at(&mut state, STATE)?;
    Ok(u16::from_le_bytes(state) & ERROR_FS != 0)
}

/// Replaces the text file `name` by what `change` makes of it, and reads it back; None
/// leaves it alone. A missing file counts as an empty one, but its folder must be there.
pub fn replace_file(part: &str, name: &str, max: u64, change: impl FnOnce(&str) -> Result<Option<String>, String>) -> Result<(), String> {
    change_files(part, |dir| {
        let path = format!("{dir}/{name}");
        Ok(replace(&path, max, change)?.map(|text| (path, text)).into_iter().collect())
    })
}

/// Mounts once for all that `change` does in the folder it gets. That returns the files it wrote,
/// with their final text, to be read back. An error leaves what was changed before it.
pub fn change_files(part: &str, change: impl FnOnce(&str) -> Result<Vec<(String, String)>, String>) -> Result<(), String> {
    let _mounted = MOUNTED.lock().unwrap();
    if has_errors(part).map_err(err("superblock"))? {
        return Err("the file system is marked as damaged".into());
    }
    fs::create_dir_all(MNT).map_err(err("mount point"))?;
    sys::set_block_read_only(part, false).map_err(err("write access"))?;
    // Replays the journal if needed, as stock does.
    let changed = sys::mount(part, MNT, "ext4", FLAGS, "errors=remount-ro").map_err(err("mount")).and_then(|_| {
        // The mount itself can mark it: a journal error from stock's last session is only
        // written to the superblock then.
        let changed = match has_errors(part) {
            Ok(false) => change(MNT),
            Ok(true) => Err("the file system was marked as damaged when mounted".into()),
            Err(e) => Err(err("superblock")(e)),
        };
        if let Err(e) = sys::unmount(MNT) {
            // Never seen: we are the only user. At least nothing is written any more.
            say!("partition: unmount: {e}");
            let _ = sys::mount(part, MNT, "", FLAGS | libc::MS_REMOUNT | libc::MS_RDONLY, "");
        }
        changed
    });
    sys::set_block_read_only(part, true).map_err(err("write protect"))?;
    let files = changed?;
    if files.is_empty() {
        return Ok(());
    }
    read_locked(part, |_| {
        files.iter().try_for_each(|(path, text)| if read_text(path, text.len() as u64)? == *text { Ok(()) } else { Err("a file reads back differently".into()) })
    })?
}

/// A new file takes the old one's place once it is on the disk.
pub(crate) fn replace(path: &str, max: u64, change: impl FnOnce(&str) -> Result<Option<String>, String>) -> Result<Option<String>, String> {
    let (old, old_text) = match fs::symlink_metadata(path) {
        Ok(old) if !old.is_file() => return Err("not a plain file".into()),
        Ok(old) => (Some(old), read_text(path, max)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (None, String::new()),
        Err(e) => return Err(err("file")(e)),
    };
    let Some(text) = change(&old_text)? else { return Ok(None) };
    if text.len() as u64 > max {
        return Err("the new file is too large".into());
    }
    let new = format!("{path}.dumbfw");
    let _ = fs::remove_file(&new); // left over from a power cut
    let written = (|| {
        let mut f = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&new)?;
        f.write_all(text.as_bytes())?;
        if let Some(old) = &old {
            fchown(&f, Some(old.uid()), Some(old.gid()))?;
            f.set_permissions(old.permissions())?;
        }
        f.sync_all()?;
        fs::rename(&new, path)
    })();
    if let Err(e) = written {
        let _ = fs::remove_file(&new);
        return Err(format!("writing: {e}"));
    }
    let folder = path.rsplit_once('/').map_or(".", |p| p.0);
    File::open(folder).and_then(|d| d.sync_all()).map_err(err("folder"))?;
    Ok(Some(text))
}

/// For a reboot or power-off: waits until nothing is mounted, and keeps it that way.
/// False when that took longer than `limit`.
pub fn close(limit: Duration) -> bool {
    let end = Instant::now() + limit;
    loop {
        if let Ok(guard) = MOUNTED.try_lock() {
            std::mem::forget(guard);
            return true;
        }
        if Instant::now() > end {
            return false;
        }
        msleep(10);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn replaces_or_leaves_alone() {
        let dir = std::env::temp_dir().join(format!("dumbfw-partition-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.xml").to_str().unwrap().to_string();
        fs::write(&path, "old").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        fs::write(format!("{path}.dumbfw"), "half").unwrap();

        assert_eq!(replace(&path, 10, |old| Ok(Some(format!("{old}+new")))), Ok(Some("old+new".into())));
        assert_eq!(fs::read_to_string(&path).unwrap(), "old+new");
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o640);

        assert_eq!(replace(&path, 10, |_| Ok(None)), Ok(None));
        assert!(replace(&path, 10, |_| Err("no".into())).is_err());
        assert!(replace(&path, 10, |_| Ok(Some("x".repeat(11)))).is_err());
        assert!(replace(&path, 3, |_| unreachable!()).is_err());
        assert_eq!(replace(&format!("{path}.missing"), 10, |old| Err(format!("<{old}>"))), Err("<>".into()));
        assert!(replace(&format!("{path}.no/folder"), 10, |_| Ok(Some("x".into()))).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "old+new");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        assert_eq!(replace(&format!("{path}.missing"), 10, |_| Ok(Some("x".into()))), Ok(Some("x".into())));
        assert_eq!(fs::read_to_string(format!("{path}.missing")).unwrap(), "x");
        assert_eq!(fs::metadata(format!("{path}.missing")).unwrap().permissions().mode() & 0o777, 0o600);
        let link = format!("{path}.link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert_eq!(replace(&link, 10, |_| unreachable!()), Err("not a plain file".into()));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_a_missing_file_is_none() {
        let dir = std::env::temp_dir().join(format!("dumbfw-read-text-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.txt").to_str().unwrap().to_string();
        assert_eq!(read_text_if_there(&path, 4), Ok(None));
        fs::write(&path, "four").unwrap();
        assert_eq!(read_text_if_there(&path, 4), Ok(Some("four".into())));
        assert_eq!(read_text_if_there(&path, 3), Err("more than 3 bytes".into()));
        fs::write(&path, [0xff]).unwrap();
        assert_eq!(read_text_if_there(&path, 4), Err("not UTF-8".into()));
        assert!(read_text_if_there(dir.to_str().unwrap(), 4).is_err()); // a folder
        fs::remove_dir_all(&dir).unwrap();
    }

    /// The only test that takes the lock, as it keeps it.
    #[test]
    fn stays_closed() {
        assert!(close(Duration::ZERO));
        assert!(!close(Duration::ZERO));
    }
}
