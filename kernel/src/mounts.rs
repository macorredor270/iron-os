//! The file systems a program can see: the tree in memory and the disk, which
//! goes to `/mnt`. What drives the disk belongs to the platform.

extern crate alloc;

use crate::errno::{EACCES, EBUSY, EINVAL, EIO, ENODEV};
use crate::sync::SpinLock;
use alloc::format;
use alloc::string::String;

/// Where the disk goes.
pub const PLACE: &str = "/mnt";
/// The name of the disk's volume as a device.
pub const DEVICE: &str = "/dev/disk";
/// Volumes whose label starts like this are IRON OS's own: they are mounted
/// when it starts and keep the home directory.
const OWN_LABEL: &str = "iron";
const HOME: &str = "/root";

/// The disk of the platform.
#[derive(Clone, Copy)]
pub struct Disk {
    pub mount: fn() -> Result<usize, &'static str>,
    pub unmount: fn() -> Result<(), &'static str>,
    /// Kind and label of its volume, if there is one.
    pub volume: fn() -> Option<(&'static str, String)>,
    /// All and free bytes of the mounted volume.
    pub space: fn() -> Option<(u64, u64)>,
}

static DISK: SpinLock<Option<Disk>> = SpinLock::new(None);

pub fn set_disk(disk: Disk) {
    *DISK.lock() = Some(disk);
}

fn disk() -> Option<Disk> {
    *DISK.lock()
}

pub fn mounted() -> bool {
    crate::power::DISK_AT_MNT.load(core::sync::atomic::Ordering::Acquire)
}

/// `/proc/mounts`.
pub fn table() -> String {
    let mut table = String::from("root / tmpfs rw 0 0\n");
    if mounted() {
        let kind = disk().and_then(|disk| (disk.volume)());
        let kind = kind.map_or("ext2", |(kind, _)| kind);
        table.push_str(&format!("{DEVICE} {PLACE} {kind} rw 0 0\n"));
    }
    table
}

/// All and free bytes of what holds the absolute `path`, if it is the disk.
pub fn space(path: &str) -> Option<(u64, u64)> {
    let rest = path.strip_prefix(PLACE)?;
    if !mounted() || !(rest.is_empty() || rest.starts_with('/')) {
        return None;
    }
    (disk()?.space)()
}

/// `mount(2)`: only the disk, and only at its place.
pub fn mount(source: &str, target: &str, kind: &str) -> Result<(), i64> {
    if !(source == DEVICE || source.is_empty()) {
        return Err(ENODEV);
    }
    if target.trim_end_matches('/') != PLACE || !matches!(kind, "" | "auto" | "ext2" | "ext4") {
        return Err(EINVAL);
    }
    if mounted() {
        return Err(EBUSY);
    }
    let disk = disk().ok_or(ENODEV)?;
    (disk.volume)().ok_or(ENODEV)?;
    (disk.mount)().map(|_| ()).map_err(|_| EIO)
}

/// `umount2(2)`. Not while the home directory is there.
pub fn unmount(target: &str) -> Result<(), i64> {
    let target = target.trim_end_matches('/');
    if !mounted() || !(target == PLACE || target == DEVICE) {
        return Err(EINVAL);
    }
    if home_on_disk() {
        return Err(EBUSY);
    }
    (disk().ok_or(ENODEV)?.unmount)().map_err(|_| EACCES)
}

fn home_on_disk() -> bool {
    crate::vfs::with(|fs| {
        let home = fs.lookup(crate::vfs::ROOT, HOME, false).ok()?;
        fs.readlink(home).ok().map(|to| to.starts_with(PLACE))
    })
    .flatten()
    .unwrap_or(false)
}

/// Mounts the disk if it is one of IRON OS's own, and moves the home directory
/// there: a disk of another system is left alone until somebody asks for it.
/// The number of files, or why it failed; `None` if there is no such disk.
pub fn start() -> Option<Result<usize, &'static str>> {
    let disk = disk()?;
    let (_, label) = (disk.volume)()?;
    if mounted() || !label.to_ascii_lowercase().starts_with(OWN_LABEL) {
        return None;
    }
    let files = match (disk.mount)() {
        Ok(files) => files,
        Err(message) => return Some(Err(message)),
    };
    match crate::vfs::with(move_home) {
        Some(Ok(())) => Some(Ok(files)),
        _ => Some(Err("the home directory stays in memory")),
    }
}

/// What the system put in the home directory goes to the one on the disk, where
/// it does not have it, and a link takes its place.
fn move_home(fs: &mut crate::vfs::FileSystem) -> Result<(), i64> {
    use crate::vfs::ROOT;
    let kept = format!("{PLACE}{HOME}");
    if fs.lookup(ROOT, &kept, true).is_err() {
        fs.mkdir(ROOT, &kept, 0o700)?;
    }
    if let Ok(home) = fs.lookup(ROOT, HOME, false) {
        if !fs.is_directory(home) {
            return Ok(());
        }
        for entry in fs.entries(home)? {
            if matches!(entry.name.as_str(), "." | "..") {
                continue;
            }
            let (from, to) = (
                format!("{HOME}/{}", entry.name),
                format!("{kept}/{}", entry.name),
            );
            if fs.lookup(ROOT, &to, false).is_err() {
                fs.rename(ROOT, &from, &to)?;
            } else if fs.unlink(ROOT, &from).is_err() {
                // A directory that is on the disk too: that one counts.
                fs.rename(ROOT, &from, &format!("/tmp/.{}", entry.name))?;
            }
        }
        fs.rmdir(ROOT, HOME)?;
    }
    fs.symlink(ROOT, &kept, HOME).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vfs::{FileSystem, ROOT};

    #[test]
    fn the_home_directory_moves_to_the_disk() {
        let mut fs = FileSystem::new(|| 0);
        for directory in ["/mnt/root/both", "/root/both", "/root/new", "/tmp"] {
            fs.mkdir_all(directory, 0o755).unwrap();
        }
        fs.write_file("/root/.profile", b"system", 0o644).unwrap();
        fs.write_file("/root/first", b"1", 0o644).unwrap();
        fs.write_file("/mnt/root/.profile", b"mine", 0o644).unwrap();
        move_home(&mut fs).unwrap();
        let mut text = [0; 16];
        let ino = fs.lookup(ROOT, "/root/.profile", true).unwrap();
        let length = fs.read(ino, 0, &mut text).unwrap();
        assert_eq!(&text[..length], b"mine");
        for path in ["/mnt/root/first", "/mnt/root/new", "/root/both"] {
            assert!(fs.lookup(ROOT, path, true).is_ok(), "{path}");
        }
        // Again, as after a restart with the link already there.
        move_home(&mut fs).unwrap();
    }

    #[test]
    fn without_a_disk_there_is_only_memory() {
        assert_eq!(table(), "root / tmpfs rw 0 0\n");
        assert_eq!(mount(DEVICE, "/mnt", "ext4"), Err(ENODEV));
        assert_eq!(mount("/dev/sda1", "/mnt", "ext4"), Err(ENODEV));
        assert_eq!(mount(DEVICE, "/home", "ext4"), Err(EINVAL));
        assert_eq!(unmount("/mnt"), Err(EINVAL));
        assert_eq!(space("/mnt/a"), None);
    }
}
