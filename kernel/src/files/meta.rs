//! File metadata, directory and path system calls.

use super::*;
use crate::cred::{R, W, X};

/// Encodes `struct stat` for the user ABI.
pub fn stat_bytes(layout: StatLayout, stat: &Stat) -> Vec<u8> {
    let seconds = stat.modified / 1_000_000_000;
    let nanoseconds = stat.modified % 1_000_000_000;
    let blocks = stat.size.div_ceil(512);
    let mut out = Vec::new();
    let mut put = |bytes: &[u8]| out.extend_from_slice(bytes);
    match layout {
        StatLayout::X86_64 => {
            put(&1u64.to_le_bytes()); // st_dev
            put(&stat.ino.to_le_bytes());
            put(&(stat.links as u64).to_le_bytes());
            put(&stat.mode.to_le_bytes());
            put(&stat.uid.to_le_bytes());
            put(&stat.gid.to_le_bytes());
            put(&0u32.to_le_bytes());
            put(&stat.rdev.to_le_bytes());
            put(&stat.size.to_le_bytes());
            put(&4096u64.to_le_bytes());
            put(&blocks.to_le_bytes());
            for _ in 0..3 {
                put(&seconds.to_le_bytes());
                put(&nanoseconds.to_le_bytes());
            }
            put(&[0u8; 24]);
        }
        StatLayout::Generic64 => {
            put(&1u64.to_le_bytes());
            put(&stat.ino.to_le_bytes());
            put(&stat.mode.to_le_bytes());
            put(&stat.links.to_le_bytes());
            put(&stat.uid.to_le_bytes());
            put(&stat.gid.to_le_bytes());
            put(&stat.rdev.to_le_bytes());
            put(&0u64.to_le_bytes());
            put(&stat.size.to_le_bytes());
            put(&4096u32.to_le_bytes());
            put(&0u32.to_le_bytes());
            put(&blocks.to_le_bytes());
            for _ in 0..3 {
                put(&seconds.to_le_bytes());
                put(&nanoseconds.to_le_bytes());
            }
            put(&[0u8; 8]);
        }
        StatLayout::I386Stat64 => {
            put(&1u64.to_le_bytes()); // st_dev
            put(&[0u8; 4]);
            put(&(stat.ino as u32).to_le_bytes()); // __st_ino
            put(&stat.mode.to_le_bytes());
            put(&stat.links.to_le_bytes());
            put(&stat.uid.to_le_bytes());
            put(&stat.gid.to_le_bytes());
            put(&stat.rdev.to_le_bytes());
            put(&[0u8; 4]);
            put(&stat.size.to_le_bytes());
            put(&4096u32.to_le_bytes());
            put(&blocks.to_le_bytes());
            for _ in 0..3 {
                put(&(seconds as u32).to_le_bytes());
                put(&(nanoseconds as u32).to_le_bytes());
            }
            put(&stat.ino.to_le_bytes()); // st_ino (64-bit)
        }
    }
    out
}

/// Encodes `struct statx`; only the basic fields are filled in.
fn statx_bytes(stat: &Stat) -> Vec<u8> {
    const STATX_BASIC_STATS: u32 = 0x7ff;
    let seconds = stat.modified / 1_000_000_000;
    let nanoseconds = (stat.modified % 1_000_000_000) as u32;
    let major = (stat.rdev >> 8) as u32 & 0xfff;
    let minor = stat.rdev as u32 & 0xff | (stat.rdev >> 12) as u32 & 0xf_ff00;
    let mut out = Vec::new();
    let mut put = |bytes: &[u8]| out.extend_from_slice(bytes);
    put(&STATX_BASIC_STATS.to_le_bytes());
    put(&4096u32.to_le_bytes());
    put(&0u64.to_le_bytes()); // stx_attributes
    put(&stat.links.to_le_bytes());
    put(&stat.uid.to_le_bytes());
    put(&stat.gid.to_le_bytes());
    put(&stat.mode.to_le_bytes()); // 16-bit mode and padding
    put(&stat.ino.to_le_bytes());
    put(&stat.size.to_le_bytes());
    put(&stat.size.div_ceil(512).to_le_bytes());
    put(&0u64.to_le_bytes()); // stx_attributes_mask
    for known in [true, false, true, true] {
        // atime, btime (not kept, absent from the mask), ctime, mtime
        put(&if known { seconds } else { 0 }.to_le_bytes());
        put(&if known { nanoseconds } else { 0 }.to_le_bytes());
        put(&0u32.to_le_bytes());
    }
    put(&major.to_le_bytes());
    put(&minor.to_le_bytes());
    put(&0u32.to_le_bytes()); // stx_dev_major
    put(&1u32.to_le_bytes()); // stx_dev_minor
    out.resize(256, 0);
    out
}

fn stat_inode(ino: Ino) -> Result<Stat, i64> {
    vfs::with(|fs| fs.stat(ino)).unwrap_or(Err(ENOSYS))
}

fn copy_out(user: &mut dyn UserSpace, address: u64, bytes: &[u8]) -> Result<i64, i64> {
    if user.copy_to_user(address, bytes) {
        Ok(0)
    } else {
        Err(EFAULT)
    }
}

pub fn fstat(process: &mut Process, user: &mut dyn UserSpace, fd: u64, address: u64) -> i64 {
    result((|| {
        let file = process.files.lock().get(fd)?;
        let stat = stat_open(&file)?;
        let bytes = stat_bytes(user.stat_layout(), &stat);
        copy_out(user, address, &bytes)
    })())
}

const CWD: u64 = AT_FDCWD as i64 as u64;
const PROC_MAGIC: u64 = 0x9fa0;
const EXT2_MAGIC: u64 = 0xef53;
const TMPFS_MAGIC: u64 = 0x0102_1994;

pub fn statfs(
    process: &mut Process,
    user: &mut dyn UserSpace,
    path: u64,
    address: u64,
    wide: bool,
) -> i64 {
    result((|| {
        let path = read_path(user, path)?;
        let path = super::proc::absolute(process, CWD, path);
        if super::proc::entry(process, user, &path).is_some() {
            return statfs_out(user, (address, wide), PROC_MAGIC, None);
        }
        let start = base(process, CWD, &path)?;
        let whole = with_fs(&process.cred, |fs| {
            fs.lookup(start, &path, true)
                .and_then(|ino| fs.path_of(ino))
        })?;
        match crate::mounts::space(&whole) {
            Some(space) => statfs_out(user, (address, wide), EXT2_MAGIC, Some(space)),
            None => statfs_out(user, (address, wide), TMPFS_MAGIC, None),
        }
    })())
}

pub fn fstatfs(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fd: u64,
    address: u64,
    wide: bool,
) -> i64 {
    result((|| {
        let file = process.files.lock().get(fd)?;
        let magic = if file.snapshot.is_some() {
            PROC_MAGIC
        } else {
            TMPFS_MAGIC
        };
        statfs_out(user, (address, wide), magic, None)
    })())
}

/// `struct statfs`, or `struct statfs64` (i386) if `wide`. The tree lives in
/// memory, so its space is the machine's memory; that of a disk is given.
fn statfs_out(
    user: &mut dyn UserSpace,
    (address, wide): (u64, bool),
    magic: u64,
    space: Option<(u64, u64)>,
) -> Result<i64, i64> {
    const BLOCK: u64 = 4096;
    let (total, free) = if magic == PROC_MAGIC {
        (0, 0)
    } else {
        space.unwrap_or_else(|| user.memory_bytes())
    };
    let space = [total / BLOCK, free / BLOCK, free / BLOCK, 0, 0];
    let word = user.word();
    let mut bytes = Vec::new();
    let put = |bytes: &mut Vec<u8>, value: u64| {
        bytes.extend_from_slice(&value.to_le_bytes()[..word]);
    };
    put(&mut bytes, magic);
    put(&mut bytes, BLOCK);
    for value in space {
        match wide || word == 8 {
            true => bytes.extend_from_slice(&value.to_le_bytes()),
            false => put(&mut bytes, value.min(u32::MAX.into())),
        }
    }
    bytes.extend_from_slice(&[0; 8]); // f_fsid
    for value in [255, BLOCK, 0, 0, 0, 0, 0] {
        put(&mut bytes, value); // f_namelen, f_frsize, f_flags, f_spare[4]
    }
    copy_out(user, address, &bytes)
}

/// Stat of an open file; pipes and the console work without a VFS entry.
fn stat_open(file: &OpenFile) -> Result<Stat, i64> {
    let special = |mode, rdev| Stat {
        ino: 0,
        mode,
        links: 1,
        uid: file.owner.0,
        gid: file.owner.1,
        size: 0,
        rdev,
        modified: 0,
    };
    if file.unix.is_some() {
        return Ok(special(0o140_600, 0));
    }
    if file.socket.is_some() || file.netlink.is_some() {
        return Ok(special(0o140_777, 0));
    }
    if file.pipe.is_some() {
        return Ok(special(0o010_600, 0));
    }
    if file.eventfd.is_some()
        || file.timerfd.is_some()
        || file.epoll.is_some()
        || file.inotify.is_some()
    {
        return Ok(special(0o600, 0));
    }
    if file.snapshot.is_some() {
        // As on Linux, `/proc` files report size 0.
        let mode = if file.directory { 0o040_555 } else { 0o100_444 };
        return Ok(special(mode, 0));
    }
    if file.device == Some(Device::Console) {
        let console = vfs::with(|fs| fs.lookup(ROOT, "/dev/console", true).ok()).flatten();
        return match console {
            Some(ino) => stat_inode(ino),
            None => Ok(special(0o020_620, 136 << 8)), // /dev/pts/0
        };
    }
    stat_inode(file.ino)
}

fn stat_at(
    process: &mut Process,
    user: &mut dyn UserSpace,
    dirfd: u64,
    path: u64,
    flags: u64,
) -> Result<Stat, i64> {
    let path = read_path(user, path)?;
    let path = super::proc::absolute(process, dirfd, path);
    if path.is_empty() {
        if flags & AT_EMPTY_PATH == 0 {
            return Err(ENOENT);
        }
        if dirfd as i32 == AT_FDCWD {
            return stat_inode(cwd(process));
        }
        let file = process.files.lock().get(dirfd)?;
        return stat_open(&file);
    }
    if let Some(kind) = super::proc::entry(process, user, &path) {
        let follow = flags & AT_SYMLINK_NOFOLLOW == 0;
        if follow && matches!(kind, super::proc::Entry::Link) {
            if path == "/proc/self/exe" {
                let ino = with_fs(&process.cred, |fs| {
                    fs.lookup(ROOT, &process.executable, true)
                })?;
                return stat_inode(ino);
            }
            let number = path.rsplit('/').next().and_then(|n| n.parse().ok());
            let file = process.files.lock().get(number.ok_or(ENOENT)?)?;
            return stat_open(&file);
        }
        let mut stat = super::proc::stat(&kind);
        (stat.uid, stat.gid) = super::proc::owner(process, &path);
        return Ok(stat);
    }
    let start = base(process, dirfd, &path)?;
    let ino = with_fs(&process.cred, |fs| {
        fs.lookup(start, &path, flags & AT_SYMLINK_NOFOLLOW == 0)
    })?;
    stat_inode(ino)
}

/// `fstatat`/`newfstatat`/`fstatat64`, and `stat`/`lstat` (dirfd = AT_FDCWD).
pub fn fstatat(
    process: &mut Process,
    user: &mut dyn UserSpace,
    dirfd: u64,
    path: u64,
    address: u64,
    flags: u64,
) -> i64 {
    result((|| {
        let stat = stat_at(process, user, dirfd, path, flags)?;
        let bytes = stat_bytes(user.stat_layout(), &stat);
        copy_out(user, address, &bytes)
    })())
}

/// `statx`: 32-bit glibc uses it for every `stat` call.
pub fn statx(
    process: &mut Process,
    user: &mut dyn UserSpace,
    dirfd: u64,
    path: u64,
    flags: u64,
    mask: u64,
    address: u64,
) -> i64 {
    const STATX_RESERVED: u64 = 0x8000_0000;
    const AT_STATX_SYNC_TYPE: u64 = 0x6000;
    if mask & STATX_RESERVED != 0 || flags & AT_STATX_SYNC_TYPE == AT_STATX_SYNC_TYPE {
        return -EINVAL;
    }
    result((|| {
        let stat = stat_at(process, user, dirfd, path, flags)?;
        copy_out(user, address, &statx_bytes(&stat))
    })())
}

/// `getdents64`: `struct linux_dirent64` records; the offset is the index of
/// the next entry.
pub fn getdents64(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fd: u64,
    address: u64,
    length: u64,
) -> i64 {
    result((|| {
        let file = process.files.lock().get(fd)?;
        if !file.directory {
            return Err(ENOTDIR);
        }
        // A `/proc` directory carries its children as "type name" lines.
        let entries = match &file.snapshot {
            Some(listing) => listing
                .lines()
                .skip(1)
                .filter_map(|line| line.split_once(' '))
                .map(|(kind, name)| (0, kind.parse().unwrap_or(0), String::from(name)))
                .collect::<Vec<(u64, u8, String)>>(),
            None => with_fs(&process.cred, |fs| fs.entries(file.ino))?
                .into_iter()
                .map(|entry| (entry.ino, entry.kind as u8, String::from(&*entry.name)))
                .collect(),
        };
        let mut offset = file.offset.lock();
        let mut out = Vec::new();
        let mut index = *offset as usize;
        while let Some((ino, kind, name)) = entries.get(index) {
            let record = (19 + name.len() + 1).next_multiple_of(8);
            if out.len() + record > length as usize {
                if out.is_empty() {
                    return Err(EINVAL);
                }
                break;
            }
            out.extend_from_slice(&ino.to_le_bytes());
            out.extend_from_slice(&((index + 1) as u64).to_le_bytes());
            out.extend_from_slice(&(record as u16).to_le_bytes());
            out.push(*kind);
            out.extend_from_slice(name.as_bytes());
            out.resize(out.len() + record - 19 - name.len(), 0);
            index += 1;
        }
        if !user.copy_to_user(address, &out) {
            return Err(EFAULT);
        }
        *offset = index as u64;
        Ok(out.len() as i64)
    })())
}

pub fn mkdirat(
    process: &mut Process,
    user: &mut dyn UserSpace,
    dirfd: u64,
    path: u64,
    mode: u64,
) -> i64 {
    result((|| {
        let path = read_path(user, path)?;
        let start = base(process, dirfd, &path)?;
        let umask = process.fs.lock().umask;
        with_fs(&process.cred, |fs| {
            fs.mkdir(start, &path, mode as u32 & !umask & 0o7777)
        })
        .map(|_| 0)
    })())
}

pub fn unlinkat(
    process: &mut Process,
    user: &mut dyn UserSpace,
    dirfd: u64,
    path: u64,
    flags: u64,
) -> i64 {
    result((|| {
        let path = read_path(user, path)?;
        let start = base(process, dirfd, &path)?;
        with_fs(&process.cred, |fs| {
            if flags & AT_REMOVEDIR != 0 {
                fs.rmdir(start, &path)
            } else {
                fs.unlink(start, &path)
            }
        })
        .map(|_| 0)
    })())
}

pub fn renameat(
    process: &mut Process,
    user: &mut dyn UserSpace,
    old_dirfd: u64,
    old: u64,
    new_dirfd: u64,
    new: u64,
) -> i64 {
    result((|| {
        let old = read_path(user, old)?;
        let new = read_path(user, new)?;
        let old_start = base(process, old_dirfd, &old)?;
        let new_start = base(process, new_dirfd, &new)?;
        // Resolve both names to absolute paths in one tree.
        with_fs(&process.cred, |fs| {
            let old = absolute(fs, old_start, &old)?;
            let new = absolute(fs, new_start, &new)?;
            fs.rename(ROOT, &old, &new)
        })
        .map(|_| 0)
    })())
}

pub fn linkat(
    process: &mut Process,
    user: &mut dyn UserSpace,
    old_dirfd: u64,
    old: u64,
    new_dirfd: u64,
    new: u64,
    flags: u64,
) -> i64 {
    const AT_SYMLINK_FOLLOW: u64 = 0x400;
    result((|| {
        // AT_EMPTY_PATH (naming an open descriptor) is not offered.
        if flags & !AT_SYMLINK_FOLLOW != 0 {
            return Err(EINVAL);
        }
        let old = read_path(user, old)?;
        let new = read_path(user, new)?;
        let old_start = base(process, old_dirfd, &old)?;
        let new_start = base(process, new_dirfd, &new)?;
        with_fs(&process.cred, |fs| {
            let ino = fs.lookup(old_start, &old, flags & AT_SYMLINK_FOLLOW != 0)?;
            fs.link(ino, new_start, &new)
        })
        .map(|_| 0)
    })())
}

pub(super) fn absolute(fs: &vfs::FileSystem, start: Ino, path: &str) -> Result<String, i64> {
    if path.starts_with('/') {
        return Ok(String::from(path));
    }
    let mut base = fs.path_of(start)?;
    if !base.ends_with('/') {
        base.push('/');
    }
    base.push_str(path);
    Ok(base)
}

pub fn symlinkat(
    process: &mut Process,
    user: &mut dyn UserSpace,
    target: u64,
    dirfd: u64,
    path: u64,
) -> i64 {
    result((|| {
        let target = read_path(user, target)?;
        let path = read_path(user, path)?;
        let start = base(process, dirfd, &path)?;
        with_fs(&process.cred, |fs| fs.symlink(start, &target, &path)).map(|_| 0)
    })())
}

pub fn readlinkat(
    process: &mut Process,
    user: &mut dyn UserSpace,
    dirfd: u64,
    path: u64,
    address: u64,
    size: u64,
) -> i64 {
    result((|| {
        let path = read_path(user, path)?;
        let path = super::proc::absolute(process, dirfd, path);
        if size == 0 || size as i64 > i32::MAX as i64 {
            return Err(EINVAL);
        }
        if let Some(target) = super::proc::link(process, &path) {
            let target = target?;
            let bytes = &target.as_bytes()[..target.len().min(size as usize)];
            return if user.copy_to_user(address, bytes) {
                Ok(bytes.len() as i64)
            } else {
                Err(EFAULT)
            };
        }
        let start = base(process, dirfd, &path)?;
        let target = with_fs(&process.cred, |fs| {
            let ino = fs.lookup(start, &path, false)?;
            Ok(String::from(fs.readlink(ino)?))
        })?;
        let bytes = &target.as_bytes()[..target.len().min(size as usize)];
        if user.copy_to_user(address, bytes) {
            Ok(bytes.len() as i64)
        } else {
            Err(EFAULT)
        }
    })())
}

pub fn getcwd(process: &mut Process, user: &mut dyn UserSpace, address: u64, size: u64) -> i64 {
    result((|| {
        let proc_cwd = process.fs.lock().proc_cwd.clone();
        let path = match proc_cwd {
            Some(path) => path,
            None => with_fs(&process.cred, |fs| fs.path_of(cwd(process)))?,
        };
        if (size as usize) < path.len() + 1 {
            return Err(ERANGE);
        }
        let mut bytes = path.into_bytes();
        bytes.push(0);
        if user.copy_to_user(address, &bytes) {
            Ok(bytes.len() as i64)
        } else {
            Err(EFAULT)
        }
    })())
}

pub fn chdir(process: &mut Process, user: &mut dyn UserSpace, path: u64) -> i64 {
    result((|| {
        let path = read_path(user, path)?;
        let path = super::proc::absolute(process, AT_FDCWD as u64, path);
        if matches!(
            super::proc::entry(process, user, &path),
            Some(super::proc::Entry::Directory(_))
        ) {
            // The real `/proc` directory stands in wherever an inode is needed.
            let ino = with_fs(&process.cred, |fs| fs.lookup(ROOT, "/proc", true))?;
            let mut state = process.fs.lock();
            (state.cwd, state.proc_cwd) = (ino, Some(path));
            return Ok(0);
        }
        let start = cwd(process);
        let ino = with_fs(&process.cred, |fs| {
            let ino = fs.lookup(start, &path, true)?;
            if fs.is_directory(ino) {
                fs.access(ino, X)?;
                Ok(ino)
            } else {
                Err(ENOTDIR)
            }
        })?;
        let mut state = process.fs.lock();
        (state.cwd, state.proc_cwd) = (ino, None);
        Ok(0)
    })())
}

pub fn fchdir(process: &mut Process, fd: u64) -> i64 {
    result((|| {
        let file = process.files.lock().get(fd)?;
        if !file.directory {
            return Err(ENOTDIR);
        }
        with_fs(&process.cred, |fs| fs.access(file.ino, X))?;
        process.fs.lock().cwd = file.ino;
        Ok(0)
    })())
}

pub fn ftruncate(process: &mut Process, fd: u64, length: u64) -> i64 {
    result((|| {
        let file = process.files.lock().get(fd)?;
        if !file.writable() {
            return Err(EINVAL);
        }
        if file.device.is_some() || file.pipe.is_some() || file.directory {
            return Err(EINVAL);
        }
        with_fs(&process.cred, |fs| fs.truncate(file.ino, length)).map(|_| 0)
    })())
}

pub fn truncate(process: &mut Process, user: &mut dyn UserSpace, path: u64, length: u64) -> i64 {
    result((|| {
        let path = read_path(user, path)?;
        let start = cwd(process);
        with_fs(&process.cred, |fs| {
            let ino = fs.lookup(start, &path, true)?;
            fs.access(ino, W)?;
            fs.truncate(ino, length)
        })
        .map(|_| 0)
    })())
}

/// `faccessat`: asks about the real ids, not the effective ones.
pub fn faccessat(
    process: &mut Process,
    user: &mut dyn UserSpace,
    dirfd: u64,
    path: u64,
    mode: u64,
) -> i64 {
    result((|| {
        let path = read_path(user, path)?;
        let path = super::proc::absolute(process, dirfd, path);
        if super::proc::entry(process, user, &path).is_some() {
            return Ok(0);
        }
        let start = base(process, dirfd, &path)?;
        let real = Arc::new(process.cred.real());
        with_fs(&real, |fs| {
            let ino = fs.lookup(start, &path, true)?;
            fs.access(ino, mode as u32 & (R | W | X))
        })
        .map(|_| 0)
    })())
}

pub fn fchownat(
    process: &mut Process,
    user: &mut dyn UserSpace,
    dirfd: u64,
    path: u64,
    uid: u64,
    gid: u64,
    flags: u64,
) -> i64 {
    result((|| {
        let path = read_path(user, path)?;
        // AT_EMPTY_PATH: the descriptor itself.
        if path.is_empty() && flags & 0x1000 != 0 {
            return Ok(fchown(process, dirfd, uid, gid))
                .and_then(|r| if r < 0 { Err(-r) } else { Ok(r) });
        }
        let start = base(process, dirfd, &path)?;
        with_fs(&process.cred, |fs| {
            let ino = fs.lookup(start, &path, flags & AT_SYMLINK_NOFOLLOW == 0)?;
            fs.chown(ino, uid as u32, gid as u32)
        })
        .map(|_| 0)
    })())
}

pub fn fchown(process: &mut Process, fd: u64, uid: u64, gid: u64) -> i64 {
    result((|| {
        let file = process.files.lock().get(fd)?;
        if file.pipe.is_some() || file.ino == 0 {
            return Ok(0);
        }
        with_fs(&process.cred, |fs| {
            fs.chown(file.ino, uid as u32, gid as u32)
        })
        .map(|_| 0)
    })())
}

pub fn fchmodat(
    process: &mut Process,
    user: &mut dyn UserSpace,
    dirfd: u64,
    path: u64,
    mode: u64,
) -> i64 {
    result((|| {
        let path = read_path(user, path)?;
        let start = base(process, dirfd, &path)?;
        with_fs(&process.cred, |fs| {
            let ino = fs.lookup(start, &path, true)?;
            fs.chmod(ino, mode as u32)
        })
        .map(|_| 0)
    })())
}

pub fn fchmod(process: &mut Process, fd: u64, mode: u64) -> i64 {
    result((|| {
        let file = process.files.lock().get(fd)?;
        if file.pipe.is_some() || file.ino == 0 {
            return Ok(0);
        }
        with_fs(&process.cred, |fs| fs.chmod(file.ino, mode as u32)).map(|_| 0)
    })())
}

/// The modification time asked of `utimensat`, the second `timespec`. The
/// outer `None` leaves it alone and the inner one means now.
fn wanted_time(
    user: &mut dyn UserSpace,
    times: u64,
    wide: bool,
) -> Result<Option<Option<u64>>, i64> {
    const UTIME_NOW: i64 = 0x3fff_ffff;
    const UTIME_OMIT: i64 = 0x3fff_fffe;
    if times == 0 {
        return Ok(Some(None));
    }
    let mut raw = [0u8; 16];
    let (seconds, nanoseconds) = if wide {
        if !user.copy_from_user(times + 16, &mut raw) {
            return Err(EFAULT);
        }
        // The upper half of `tv_nsec` is padding for 32-bit programs.
        let low = i32::from_le_bytes(raw[8..12].try_into().unwrap());
        (i64::from_le_bytes(raw[..8].try_into().unwrap()), low as i64)
    } else {
        if !user.copy_from_user(times + 8, &mut raw[..8]) {
            return Err(EFAULT);
        }
        let field = |at: usize| i32::from_le_bytes(raw[at..at + 4].try_into().unwrap()) as i64;
        (field(0), field(4))
    };
    match nanoseconds {
        UTIME_NOW => Ok(Some(None)),
        UTIME_OMIT => Ok(None),
        // Times before 1970 are kept as 1970.
        0..=999_999_999 => Ok(Some(Some(
            (seconds.max(0) as u64)
                .saturating_mul(1_000_000_000)
                .saturating_add(nanoseconds as u64),
        ))),
        _ => Err(EINVAL),
    }
}

/// `wide`: the times are 64-bit `timespec`s. Access times are not kept.
pub fn utimensat(
    process: &mut Process,
    user: &mut dyn UserSpace,
    dirfd: u64,
    path: u64,
    times: u64,
    flags: u64,
    wide: bool,
) -> i64 {
    result((|| {
        let time = wanted_time(user, times, wide)?;
        let follow = flags & AT_SYMLINK_NOFOLLOW == 0;
        let ino = if path == 0 {
            let file = process.files.lock().get(dirfd)?;
            if file.pipe.is_some() || file.ino == 0 {
                return Ok(0);
            }
            file.ino
        } else {
            let path = read_path(user, path)?;
            let start = base(process, dirfd, &path)?;
            with_fs(&process.cred, |fs| fs.lookup(start, &path, follow))?
        };
        let Some(time) = time else {
            return Ok(0);
        };
        with_fs(&process.cred, |fs| fs.touch(ino, time)).map(|_| 0)
    })())
}
