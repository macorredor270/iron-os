//! Virtual file system: one in-memory tree (tmpfs) shared by the whole
//! system, with directories, regular files, symbolic links and device
//! nodes.
//!
//! - Paths are resolved like Linux: absolute or relative to a directory,
//!   `.` and `..`, repeated slashes, symbolic links (up to 40 per lookup),
//!   `ENOTDIR`/`ENOENT`/`ELOOP`/`ENAMETOOLONG` as appropriate.
//! - Errors are Linux errno values (positive), see [`crate::errno`].
//! - Device semantics (console, /dev/zero...) live in the system-call layer;
//!   here a device is only a node with an identity.
//! - Persistence arrives with the disk milestone (H8); this tree is in RAM.

extern crate alloc;

use crate::cred::{Cred, KEEP, R, W, X};
use crate::errno::*;
use crate::inotify::{
    self, IN_ATTRIB, IN_CREATE, IN_DELETE, IN_ISDIR, IN_MODIFY, IN_MOVE_SELF, IN_MOVED_FROM,
    IN_MOVED_TO,
};
use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

pub type Ino = u64;
pub type Result<T> = core::result::Result<T, i64>;

/// Inode number of `/`.
pub const ROOT: Ino = 1;
pub const NAME_MAX: usize = 255;
pub const PATH_MAX: usize = 4096;
const SYMLINK_LIMIT: u32 = 40;
/// Largest regular file kept in memory.
pub const FILE_MAX: usize = 1 << 30;

/// File type bits of `st_mode`.
pub const S_IFMT: u32 = 0o170_000;
pub const S_IFDIR: u32 = 0o040_000;
pub const S_IFREG: u32 = 0o100_000;
pub const S_IFLNK: u32 = 0o120_000;
pub const S_IFCHR: u32 = 0o020_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Device {
    Null,
    Zero,
    Random,
    Console,
    /// `/dev/fb0` (B7).
    Framebuffer,
    /// `/dev/input/mice` (B7).
    Mouse,
    /// Unix98 pseudoterminal multiplexer (`/dev/ptmx`).
    Ptmx,
    /// Unix98 pseudoterminal slave (`/dev/pts/N`).
    PtySlave(u32),
}

impl Device {
    /// Linux major/minor numbers, as `st_rdev`.
    pub const fn rdev(self) -> u64 {
        let (major, minor) = match self {
            Device::Null => (1, 3),
            Device::Zero => (1, 5),
            Device::Random => (1, 9),
            Device::Console => (5, 1),
            Device::Framebuffer => (29, 0),
            Device::Mouse => (13, 63),
            Device::Ptmx => (5, 2),
            Device::PtySlave(number) => (136, number),
        };
        ((major as u64) << 8) | minor as u64
    }
}

#[derive(Debug)]
pub enum Node {
    Directory(BTreeMap<String, Ino>),
    File(Vec<u8>),
    Symlink(String),
    Device(Device),
    /// The name of a bound `AF_UNIX` socket, by its registry number.
    Socket(u64),
}

#[derive(Debug)]
pub struct Inode {
    pub node: Node,
    /// Permission bits (`0o7777`).
    pub permissions: u32,
    pub uid: u32,
    pub gid: u32,
    pub links: u32,
    /// Modification time, nanoseconds since boot (no wall clock yet).
    pub modified: u64,
    /// Parent directory (directories only; `/` is its own parent).
    parent: Ino,
}

/// `stat` information, independent of any ABI layout.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Stat {
    pub ino: Ino,
    /// Type and permission bits.
    pub mode: u32,
    pub links: u32,
    pub uid: u32,
    pub gid: u32,
    pub size: u64,
    pub rdev: u64,
    pub modified: u64,
}

/// Directory entry type, as `d_type` of `getdents64`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntryType {
    Directory = 4,
    File = 8,
    Symlink = 10,
    CharDevice = 2,
    Socket = 12,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DirEntry {
    pub name: String,
    pub ino: Ino,
    pub kind: EntryType,
}

pub struct FileSystem {
    inodes: BTreeMap<Ino, Inode>,
    next: Ino,
    clock: fn() -> u64,
    /// Who the current operation is for. `None` is root and the kernel itself.
    pub actor: Option<alloc::sync::Arc<Cred>>,
}

/// Clears set-user-id, and set-group-id where it means execution.
fn drop_set_id(permissions: &mut u32) {
    *permissions &= !0o4000;
    if *permissions & 0o010 != 0 {
        *permissions &= !0o2000;
    }
}

/// Changes are refused once the machine is going down (see `power`).
fn writable() -> Result<()> {
    if crate::power::writes_stopped() {
        Err(-crate::errno::EROFS)
    } else {
        Ok(())
    }
}

impl FileSystem {
    /// An empty tree with only `/` (mode 0755). `clock` timestamps changes.
    pub fn new(clock: fn() -> u64) -> Self {
        let mut inodes = BTreeMap::new();
        inodes.insert(
            ROOT,
            Inode {
                node: Node::Directory(BTreeMap::new()),
                permissions: 0o755,
                uid: 0,
                gid: 0,
                links: 2,
                modified: clock(),
                parent: ROOT,
            },
        );
        Self {
            inodes,
            next: ROOT + 1,
            clock,
            actor: None,
        }
    }

    pub fn inode(&self, ino: Ino) -> Result<&Inode> {
        self.inodes.get(&ino).ok_or(ENOENT)
    }

    /// The one permission check: may the actor use `ino` in the `mask` ways?
    pub fn access(&self, ino: Ino, mask: u32) -> Result<()> {
        let Some(cred) = &self.actor else {
            return Ok(());
        };
        let inode = self.inode(ino)?;
        if cred.permits(inode.permissions, inode.uid, inode.gid, mask) {
            Ok(())
        } else {
            Err(EACCES)
        }
    }

    /// Changing what a directory holds: write and search on it, and in a
    /// sticky one only the owner of the entry or of the directory.
    fn may_remove(&self, parent: Ino, ino: Ino) -> Result<()> {
        self.access(parent, W | X)?;
        if let Some(cred) = &self.actor {
            let directory = self.inode(parent)?;
            if directory.permissions & 0o1000 != 0
                && cred.fsuid != directory.uid
                && cred.fsuid != self.inode(ino)?.uid
            {
                return Err(EPERM);
            }
        }
        Ok(())
    }

    fn owns(&self, ino: Ino) -> Result<()> {
        match &self.actor {
            Some(cred) if cred.fsuid != self.inode(ino)?.uid => Err(EPERM),
            _ => Ok(()),
        }
    }

    /// `chown`; `KEEP` leaves an id as it is. Only root gives files away, the
    /// owner may move one to a group of theirs.
    pub fn chown(&mut self, ino: Ino, uid: u32, gid: u32) -> Result<()> {
        writable()?;
        let inode = self.inode(ino)?;
        if let Some(cred) = &self.actor {
            let owner = cred.fsuid == inode.uid;
            if (uid != KEEP && !(owner && uid == inode.uid))
                || (gid != KEEP && !(owner && cred.in_group(gid)))
            {
                return Err(EPERM);
            }
        }
        let now = (self.clock)();
        let inode = self.inode_mut(ino)?;
        if uid != KEEP {
            inode.uid = uid;
        }
        if gid != KEEP {
            inode.gid = gid;
        }
        if matches!(inode.node, Node::File(_)) && (uid != KEEP || gid != KEEP) {
            drop_set_id(&mut inode.permissions);
        }
        inode.modified = now;
        inotify::inode_changed(self, ino, IN_ATTRIB);
        Ok(())
    }

    fn inode_mut(&mut self, ino: Ino) -> Result<&mut Inode> {
        self.inodes.get_mut(&ino).ok_or(ENOENT)
    }

    fn children(&self, ino: Ino) -> Result<&BTreeMap<String, Ino>> {
        match &self.inode(ino)?.node {
            Node::Directory(children) => Ok(children),
            _ => Err(ENOTDIR),
        }
    }

    fn children_mut(&mut self, ino: Ino) -> Result<&mut BTreeMap<String, Ino>> {
        match &mut self.inode_mut(ino)?.node {
            Node::Directory(children) => Ok(children),
            _ => Err(ENOTDIR),
        }
    }

    pub fn is_directory(&self, ino: Ino) -> bool {
        matches!(
            self.inodes.get(&ino).map(|inode| &inode.node),
            Some(Node::Directory(_))
        )
    }

    /// Resolves `path` from directory `start` (ignored for absolute paths).
    /// `follow` decides whether a final symbolic link is followed.
    pub fn lookup(&self, start: Ino, path: &str, follow: bool) -> Result<Ino> {
        let mut budget = SYMLINK_LIMIT;
        self.resolve(start, path, follow, &mut budget)
    }

    fn resolve(&self, start: Ino, path: &str, follow: bool, budget: &mut u32) -> Result<Ino> {
        if path.is_empty() {
            return Err(ENOENT);
        }
        if path.len() >= PATH_MAX {
            return Err(ENAMETOOLONG);
        }
        let mut current = if path.starts_with('/') { ROOT } else { start };
        if !self.is_directory(current) {
            return Err(ENOTDIR);
        }
        let components: Vec<&str> = path
            .split('/')
            .filter(|part| !part.is_empty() && *part != ".")
            .collect();
        // A trailing slash requires a directory and follows a final link.
        let follow = follow || path.ends_with('/');
        for (index, &name) in components.iter().enumerate() {
            let last = index + 1 == components.len();
            if name.len() > NAME_MAX {
                return Err(ENAMETOOLONG);
            }
            if name == ".." {
                self.access(current, X)?;
                current = self.inode(current)?.parent;
                continue;
            }
            self.access(current, X)?;
            let next = *self.children(current)?.get(name).ok_or(ENOENT)?;
            if let Node::Symlink(target) = &self.inode(next)?.node
                && (!last || follow)
            {
                if *budget == 0 {
                    return Err(ELOOP);
                }
                *budget -= 1;
                current = self.resolve(current, target, true, budget)?;
            } else {
                current = next;
            }
            if !last && !self.is_directory(current) {
                return Err(ENOTDIR);
            }
        }
        if path.ends_with('/') && !self.is_directory(current) {
            return Err(ENOTDIR);
        }
        Ok(current)
    }

    /// Directory that will contain `path` and the final name.
    pub fn lookup_parent<'p>(&self, start: Ino, path: &'p str) -> Result<(Ino, &'p str)> {
        let trimmed = path.trim_end_matches('/');
        if trimmed.is_empty() {
            return Err(if path.is_empty() { ENOENT } else { EEXIST });
        }
        let (directory, name) = match trimmed.rfind('/') {
            Some(index) => (&trimmed[..=index], &trimmed[index + 1..]),
            None => (".", trimmed),
        };
        if name.len() > NAME_MAX {
            return Err(ENAMETOOLONG);
        }
        let parent = self.lookup(start, directory, true)?;
        if !self.is_directory(parent) {
            return Err(ENOTDIR);
        }
        Ok((parent, name))
    }

    fn insert(&mut self, parent: Ino, name: &str, node: Node, permissions: u32) -> Result<Ino> {
        if name == "." || name == ".." {
            return Err(EEXIST);
        }
        if self.children(parent)?.contains_key(name) {
            return Err(EEXIST);
        }
        self.access(parent, W | X)?;
        let directory = matches!(node, Node::Directory(_));
        let mut permissions = permissions & 0o7777;
        let (uid, mut gid) = self
            .actor
            .as_ref()
            .map_or((0, 0), |cred| (cred.fsuid, cred.fsgid));
        // A set-group-id directory hands its group down.
        let above = self.inode(parent)?;
        if above.permissions & 0o2000 != 0 {
            gid = above.gid;
            if directory {
                permissions |= 0o2000;
            }
        }
        let ino = self.next;
        self.next += 1;
        let now = (self.clock)();
        self.inodes.insert(
            ino,
            Inode {
                node,
                permissions,
                uid,
                gid,
                links: if directory { 2 } else { 1 },
                modified: now,
                parent: if directory { parent } else { 0 },
            },
        );
        let parent_inode = self.inode_mut(parent)?;
        parent_inode.modified = now;
        if directory {
            parent_inode.links += 1;
        }
        self.children_mut(parent)?.insert(name.to_string(), ino);
        Ok(ino)
    }

    /// Creates a node at `path`; `EEXIST` if the name is taken.
    /// Name under which `directory` holds `ino`, if it does.
    pub fn name_in(&self, directory: Ino, ino: Ino) -> Option<String> {
        self.children(directory)
            .ok()?
            .iter()
            .find(|(_, child)| **child == ino)
            .map(|(name, _)| name.clone())
    }

    pub fn create(&mut self, start: Ino, path: &str, node: Node, permissions: u32) -> Result<Ino> {
        writable()?;
        let (parent, name) = self.lookup_parent(start, path)?;
        if name == "." || name == ".." {
            return Err(EEXIST);
        }
        let ino = self.insert(parent, name, node, permissions)?;
        let directory = if self.is_directory(ino) { IN_ISDIR } else { 0 };
        inotify::entry_changed(parent, name, IN_CREATE | directory, 0);
        Ok(ino)
    }

    pub fn mkdir(&mut self, start: Ino, path: &str, permissions: u32) -> Result<Ino> {
        self.create(start, path, Node::Directory(BTreeMap::new()), permissions)
    }

    /// `mkdir -p`: creates every missing directory of `path`.
    pub fn mkdir_all(&mut self, path: &str, permissions: u32) -> Result<Ino> {
        let mut current = ROOT;
        for name in path.split('/').filter(|part| !part.is_empty()) {
            current = match self.lookup(current, name, true) {
                Ok(ino) if self.is_directory(ino) => ino,
                Ok(_) => return Err(ENOTDIR),
                Err(ENOENT) => {
                    self.insert(current, name, Node::Directory(BTreeMap::new()), permissions)?
                }
                Err(error) => return Err(error),
            };
        }
        Ok(current)
    }

    /// Writes a whole file, creating it (and its directories) if needed.
    pub fn write_file(&mut self, path: &str, data: &[u8], permissions: u32) -> Result<Ino> {
        if let Some(index) = path.trim_end_matches('/').rfind('/') {
            self.mkdir_all(&path[..index], 0o755)?;
        }
        let ino = match self.lookup(ROOT, path, true) {
            Ok(ino) => ino,
            Err(ENOENT) => self.create(ROOT, path, Node::File(Vec::new()), permissions)?,
            Err(error) => return Err(error),
        };
        self.truncate(ino, 0)?;
        self.write(ino, 0, data)?;
        Ok(ino)
    }

    fn release(&mut self, ino: Ino) {
        if let Some(inode) = self.inodes.get_mut(&ino) {
            inode.links = inode.links.saturating_sub(1);
            if inode.links == 0 || matches!(inode.node, Node::Directory(_)) {
                self.inodes.remove(&ino);
            }
        }
    }

    /// `link`: another name for `ino`, which is not a directory. As Linux's
    /// `protected_hardlinks`, only the owner (or root) may name a file that is
    /// not a plain one they can read and write, or that is set-id.
    pub fn link(&mut self, ino: Ino, start: Ino, path: &str) -> Result<()> {
        writable()?;
        let inode = self.inode(ino)?;
        if matches!(inode.node, Node::Directory(_)) {
            return Err(EPERM);
        }
        let foreign = self
            .actor
            .as_ref()
            .is_some_and(|cred| cred.fsuid != 0 && cred.fsuid != inode.uid);
        let permissions = inode.permissions;
        if foreign
            && (!matches!(inode.node, Node::File(_))
                || permissions & 0o4000 != 0
                || permissions & 0o2010 == 0o2010
                || self.access(ino, R | W).is_err())
        {
            return Err(EPERM);
        }
        let (parent, name) = self.lookup_parent(start, path)?;
        if name == "." || name == ".." || self.children(parent)?.contains_key(name) {
            return Err(EEXIST);
        }
        self.access(parent, W | X)?;
        let now = (self.clock)();
        self.inode_mut(ino)?.links += 1;
        self.inode_mut(parent)?.modified = now;
        self.children_mut(parent)?.insert(name.to_string(), ino);
        inotify::entry_changed(parent, name, IN_CREATE, 0);
        Ok(())
    }

    /// Removes a non-directory name (`unlink`).
    pub fn unlink(&mut self, start: Ino, path: &str) -> Result<()> {
        writable()?;
        let (parent, name) = self.lookup_parent(start, path)?;
        let ino = *self.children(parent)?.get(name).ok_or(ENOENT)?;
        if self.is_directory(ino) {
            return Err(EISDIR);
        }
        self.may_remove(parent, ino)?;
        self.children_mut(parent)?.remove(name);
        self.inode_mut(parent)?.modified = (self.clock)();
        self.release(ino);
        inotify::entry_changed(parent, name, IN_DELETE, 0);
        if !self.inodes.contains_key(&ino) {
            inotify::inode_removed(ino);
        }
        Ok(())
    }

    /// Removes an empty directory (`rmdir`).
    pub fn rmdir(&mut self, start: Ino, path: &str) -> Result<()> {
        if !path.is_empty() && path.trim_end_matches('/').is_empty() {
            return Err(EBUSY); // "/"
        }
        let (parent, name) = self.lookup_parent(start, path)?;
        if name == "." {
            return Err(EINVAL);
        }
        if name == ".." {
            return Err(ENOTEMPTY);
        }
        let ino = *self.children(parent)?.get(name).ok_or(ENOENT)?;
        if ino == ROOT {
            return Err(EBUSY);
        }
        self.may_remove(parent, ino)?;
        if !self.children(ino)?.is_empty() {
            return Err(ENOTEMPTY);
        }
        self.children_mut(parent)?.remove(name);
        let now = (self.clock)();
        let parent_inode = self.inode_mut(parent)?;
        parent_inode.links -= 1;
        parent_inode.modified = now;
        self.inodes.remove(&ino);
        inotify::inode_removed(ino);
        inotify::entry_changed(parent, name, IN_DELETE | IN_ISDIR, 0);
        Ok(())
    }

    fn is_ancestor(&self, ancestor: Ino, mut ino: Ino) -> bool {
        loop {
            if ino == ancestor {
                return true;
            }
            if ino == ROOT {
                return false;
            }
            ino = match self.inodes.get(&ino) {
                Some(inode) => inode.parent,
                None => return false,
            };
        }
    }

    /// Moves `from` to `to`, replacing a compatible existing target.
    pub fn rename(&mut self, start: Ino, from: &str, to: &str) -> Result<()> {
        writable()?;
        let (old_parent, old_name) = self.lookup_parent(start, from)?;
        let (new_parent, new_name) = self.lookup_parent(start, to)?;
        if [old_name, new_name]
            .iter()
            .any(|name| *name == "." || *name == "..")
        {
            return Err(EINVAL);
        }
        let ino = *self.children(old_parent)?.get(old_name).ok_or(ENOENT)?;
        let directory = self.is_directory(ino);
        if directory && self.is_ancestor(ino, new_parent) {
            return Err(EINVAL); // moving a directory inside itself
        }
        self.may_remove(old_parent, ino)?;
        self.access(new_parent, W | X)?;
        if let Some(&existing) = self.children(new_parent)?.get(new_name) {
            if existing == ino {
                return Ok(());
            }
            self.may_remove(new_parent, existing)?;
            match (directory, self.is_directory(existing)) {
                (true, false) => return Err(ENOTDIR),
                (false, true) => return Err(EISDIR),
                (true, true) if !self.children(existing)?.is_empty() => return Err(ENOTEMPTY),
                _ => {}
            }
            if self.is_directory(existing) {
                self.inode_mut(new_parent)?.links -= 1;
                self.inodes.remove(&existing);
            } else {
                self.release(existing);
            }
            self.children_mut(new_parent)?.remove(new_name);
        }
        self.children_mut(old_parent)?.remove(old_name);
        self.children_mut(new_parent)?
            .insert(new_name.to_string(), ino);
        let now = (self.clock)();
        if directory {
            self.inode_mut(ino)?.parent = new_parent;
            self.inode_mut(old_parent)?.links -= 1;
            self.inode_mut(new_parent)?.links += 1;
        }
        self.inode_mut(old_parent)?.modified = now;
        self.inode_mut(new_parent)?.modified = now;
        // Both halves of a rename share a cookie.
        let cookie = ino as u32;
        let kind = if directory { IN_ISDIR } else { 0 };
        inotify::entry_changed(old_parent, old_name, IN_MOVED_FROM | kind, cookie);
        inotify::entry_changed(new_parent, new_name, IN_MOVED_TO | kind, cookie);
        inotify::inode_changed(self, ino, IN_MOVE_SELF);
        Ok(())
    }

    pub fn symlink(&mut self, start: Ino, target: &str, path: &str) -> Result<Ino> {
        if target.is_empty() {
            return Err(ENOENT);
        }
        if target.len() >= PATH_MAX {
            return Err(ENAMETOOLONG);
        }
        self.create(start, path, Node::Symlink(target.to_string()), 0o777)
    }

    pub fn readlink(&self, ino: Ino) -> Result<&str> {
        match &self.inode(ino)?.node {
            Node::Symlink(target) => Ok(target),
            _ => Err(EINVAL),
        }
    }

    /// Reads a regular file at `offset`; 0 at or past the end.
    pub fn read(&self, ino: Ino, offset: u64, buffer: &mut [u8]) -> Result<usize> {
        match &self.inode(ino)?.node {
            Node::File(data) => {
                let start = usize::try_from(offset).map_or(data.len(), |at| at.min(data.len()));
                let count = buffer.len().min(data.len() - start);
                buffer[..count].copy_from_slice(&data[start..start + count]);
                Ok(count)
            }
            Node::Directory(_) => Err(EISDIR),
            _ => Err(EINVAL),
        }
    }

    /// Writes a regular file at `offset`, growing it (holes read as zeros).
    pub fn write(&mut self, ino: Ino, offset: u64, bytes: &[u8]) -> Result<usize> {
        writable()?;
        let now = (self.clock)();
        // Rewriting a program takes its set-id bits away (not for root).
        let unprivileged = self.actor.is_some();
        let inode = self.inode_mut(ino)?;
        if unprivileged {
            drop_set_id(&mut inode.permissions);
        }
        match &mut inode.node {
            Node::File(data) => {
                // Not `as`: on 32-bit targets that would wrap the offset.
                let end = usize::try_from(offset)
                    .ok()
                    .and_then(|at| at.checked_add(bytes.len()))
                    .filter(|&end| end <= FILE_MAX)
                    .ok_or(EFBIG)?;
                if data.len() < end {
                    data.try_reserve(end - data.len()).map_err(|_| ENOSPC)?;
                    data.resize(end, 0);
                }
                data[offset as usize..end].copy_from_slice(bytes);
                inode.modified = now;
                inotify::inode_changed(self, ino, IN_MODIFY);
                Ok(bytes.len())
            }
            Node::Directory(_) => Err(EISDIR),
            _ => Err(EINVAL),
        }
    }

    pub fn truncate(&mut self, ino: Ino, length: u64) -> Result<()> {
        writable()?;
        if length > FILE_MAX as u64 {
            return Err(EFBIG);
        }
        let length = length as usize;
        let now = (self.clock)();
        let inode = self.inode_mut(ino)?;
        match &mut inode.node {
            Node::File(data) => {
                data.try_reserve(length.saturating_sub(data.len()))
                    .map_err(|_| ENOSPC)?;
                data.resize(length, 0);
                inode.modified = now;
                inotify::inode_changed(self, ino, IN_MODIFY);
                Ok(())
            }
            Node::Directory(_) => Err(EISDIR),
            _ => Err(EINVAL),
        }
    }

    pub fn stat(&self, ino: Ino) -> Result<Stat> {
        let inode = self.inode(ino)?;
        let (kind, size, rdev) = match &inode.node {
            Node::Directory(children) => (S_IFDIR, children.len() as u64, 0),
            Node::File(data) => (S_IFREG, data.len() as u64, 0),
            Node::Symlink(target) => (S_IFLNK, target.len() as u64, 0),
            Node::Device(device) => (S_IFCHR, 0, device.rdev()),
            Node::Socket(_) => (0o140000, 0, 0),
        };
        Ok(Stat {
            ino,
            mode: kind | inode.permissions,
            links: inode.links,
            uid: inode.uid,
            gid: inode.gid,
            size,
            rdev,
            modified: inode.modified,
        })
    }

    pub fn chmod(&mut self, ino: Ino, mut permissions: u32) -> Result<()> {
        writable()?;
        self.owns(ino)?;
        // Set-group-id is only for members of the file's group.
        if let Some(cred) = &self.actor
            && !cred.in_group(self.inode(ino)?.gid)
        {
            permissions &= !0o2000;
        }
        let now = (self.clock)();
        let inode = self.inode_mut(ino)?;
        inode.permissions = permissions & 0o7777;
        inode.modified = now;
        inotify::inode_changed(self, ino, IN_ATTRIB);
        Ok(())
    }

    /// Sets the modification time: `time` (owner only), or now if `None`.
    pub fn touch(&mut self, ino: Ino, time: Option<u64>) -> Result<()> {
        match self.owns(ino) {
            Err(error) if time.is_some() => return Err(error),
            Err(_) => self.access(ino, W)?,
            Ok(()) => {}
        }
        let time = time.unwrap_or_else(self.clock);
        self.inode_mut(ino)?.modified = time;
        Ok(())
    }

    /// Entries of a directory, starting with `.` and `..`.
    pub fn entries(&self, ino: Ino) -> Result<Vec<DirEntry>> {
        let children = self.children(ino)?;
        let mut list = Vec::with_capacity(children.len() + 2);
        list.push(DirEntry {
            name: ".".to_string(),
            ino,
            kind: EntryType::Directory,
        });
        list.push(DirEntry {
            name: "..".to_string(),
            ino: self.inode(ino)?.parent,
            kind: EntryType::Directory,
        });
        for (name, &child) in children {
            let kind = match &self.inode(child)?.node {
                Node::Directory(_) => EntryType::Directory,
                Node::File(_) => EntryType::File,
                Node::Symlink(_) => EntryType::Symlink,
                Node::Device(_) => EntryType::CharDevice,
                Node::Socket(_) => EntryType::Socket,
            };
            list.push(DirEntry {
                name: name.clone(),
                ino: child,
                kind,
            });
        }
        Ok(list)
    }

    /// Absolute path of a directory (for `getcwd`).
    pub fn path_of(&self, mut ino: Ino) -> Result<String> {
        if !self.is_directory(ino) {
            return Err(ENOTDIR);
        }
        let mut names: Vec<&str> = Vec::new();
        while ino != ROOT {
            let parent = self.inode(ino)?.parent;
            let name = self
                .children(parent)?
                .iter()
                .find(|&(_, &child)| child == ino)
                .map(|(name, _)| name.as_str())
                .ok_or(ENOENT)?;
            names.push(name);
            ino = parent;
        }
        if names.is_empty() {
            return Ok("/".to_string());
        }
        let mut path = String::new();
        for name in names.iter().rev() {
            path.push('/');
            path.push_str(name);
        }
        Ok(path)
    }

    pub fn inode_count(&self) -> usize {
        self.inodes.len()
    }
}

/// Result of unpacking the built-in initramfs at [`init`].
static INITRAMFS: crate::sync::SpinLock<Option<crate::initramfs::Summary>> =
    crate::sync::SpinLock::new(None);

/// What the built-in initramfs contributed (`None` if it was damaged).
pub fn initramfs_summary() -> Option<crate::initramfs::Summary> {
    *INITRAMFS.lock()
}

/// The system-wide tree.
static FS: crate::sync::SpinLock<Option<FileSystem>> = crate::sync::SpinLock::new(None);

/// Creates the root file system with the standard layout:
/// `/bin /dev /etc /home /root /tmp /usr /var`, the device nodes and
/// the contents of the built-in initramfs. Calling it again keeps the existing tree.
pub fn init(clock: fn() -> u64) {
    let mut guard = FS.lock();
    if guard.is_some() {
        return;
    }
    let mut fs = FileSystem::new(clock);
    for (path, permissions) in [
        ("/bin", 0o755),
        ("/dev", 0o755),
        ("/dev/input", 0o755),
        ("/dev/pts", 0o755),
        ("/etc", 0o755),
        // Contents are synthesised by `files::proc`.
        ("/proc", 0o555),
        ("/home", 0o755),
        ("/root", 0o700),
        ("/tmp", 0o1777),
        ("/usr", 0o755),
        ("/var/log", 0o755),
    ] {
        let _ = fs.mkdir_all(path, permissions);
    }
    // One directory of programs: scripts start with `#!/usr/bin/env`.
    let _ = fs.symlink(ROOT, "/bin", "/usr/bin");
    for (name, device) in [
        ("null", Device::Null),
        ("zero", Device::Zero),
        ("random", Device::Random),
        ("urandom", Device::Random),
        ("console", Device::Console),
        ("tty", Device::Console),
        ("fb0", Device::Framebuffer),
        ("input/mice", Device::Mouse),
        ("ptmx", Device::Ptmx),
    ] {
        let path = alloc::format!("/dev/{name}");
        let permissions = match device {
            Device::Console => 0o620,
            // The screen and raw input are root's.
            Device::Framebuffer | Device::Mouse => 0o660,
            _ => 0o666,
        };
        let _ = fs.create(ROOT, &path, Node::Device(device), permissions);
    }
    // The rest (/etc files...) comes from the built-in initramfs.
    let summary = crate::initramfs::unpack(&mut fs, crate::initramfs::BUILTIN);
    *INITRAMFS.lock() = summary.ok();
    *guard = Some(fs);
}

/// Unpacks an additional compressed cpio archive (such as the architecture's
/// `/bin` programs; format in `tools/user_build.rs`) into the already-initialized file tree and folds its counts into
/// [`initramfs_summary`].
pub fn unpack_initramfs(packed: &[u8]) -> Result<crate::initramfs::Summary> {
    if packed.is_empty() {
        return Ok(crate::initramfs::Summary::default());
    }
    let archive = crate::pack::unpack(packed).ok_or(EINVAL)?;
    let extra = with(|fs| crate::initramfs::unpack(fs, &archive)).ok_or(ENOENT)??;
    let mut summary = INITRAMFS.lock();
    match summary.as_mut() {
        Some(total) => total.add(extra),
        None => *summary = Some(extra),
    }
    Ok(extra)
}

/// Runs `body` with the system tree; `None` before [`init`].
pub fn with<R>(body: impl FnOnce(&mut FileSystem) -> R) -> Option<R> {
    FS.lock().as_mut().map(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clock() -> u64 {
        42
    }

    fn read_all(fs: &FileSystem, ino: Ino) -> Vec<u8> {
        let mut buffer = alloc::vec![0u8; 4096];
        let count = fs.read(ino, 0, &mut buffer).unwrap();
        buffer.truncate(count);
        buffer
    }

    #[test]
    fn create_lookup_read_write() {
        let mut fs = FileSystem::new(clock);
        let etc = fs.mkdir(ROOT, "/etc", 0o755).unwrap();
        let file = fs
            .write_file("/etc/motd", "¡Hola, IRON OS!\n".as_bytes(), 0o644)
            .unwrap();
        assert_eq!(fs.lookup(ROOT, "/etc/motd", true), Ok(file));
        assert_eq!(fs.lookup(etc, "motd", true), Ok(file));
        assert_eq!(fs.lookup(etc, "./../etc//motd", true), Ok(file));
        assert_eq!(read_all(&fs, file), "¡Hola, IRON OS!\n".as_bytes());
        // Write past the end leaves a zero-filled hole.
        fs.write(file, 20, b"x").unwrap();
        let data = read_all(&fs, file);
        assert_eq!(data.len(), 21);
        assert_eq!(data[18..20], [0, 0]);
        let stat = fs.stat(file).unwrap();
        assert_eq!((stat.mode, stat.size, stat.links), (S_IFREG | 0o644, 21, 1));
        assert_eq!(fs.stat(etc).unwrap().mode, S_IFDIR | 0o755);
        fs.truncate(file, 4).unwrap();
        assert_eq!(read_all(&fs, file), b"\xc2\xa1Ho");
    }

    #[test]
    fn errors_match_linux() {
        let mut fs = FileSystem::new(clock);
        fs.write_file("/a/file", b"x", 0o644).unwrap();
        assert_eq!(fs.lookup(ROOT, "/missing", true), Err(ENOENT));
        assert_eq!(fs.lookup(ROOT, "/a/file/x", true), Err(ENOTDIR));
        assert_eq!(fs.lookup(ROOT, "/a/file/", true), Err(ENOTDIR));
        assert_eq!(fs.lookup(ROOT, "", true), Err(ENOENT));
        assert_eq!(fs.mkdir(ROOT, "/a", 0o755), Err(EEXIST));
        assert_eq!(fs.mkdir(ROOT, "/missing/dir", 0o755), Err(ENOENT));
        let long = "x".repeat(256);
        assert_eq!(fs.lookup(ROOT, &long, true), Err(ENAMETOOLONG));
        assert_eq!(fs.rmdir(ROOT, "/a"), Err(ENOTEMPTY));
        assert_eq!(fs.unlink(ROOT, "/a"), Err(EISDIR));
        assert_eq!(fs.rmdir(ROOT, "/a/file"), Err(ENOTDIR));
        let directory = fs.lookup(ROOT, "/a", true).unwrap();
        assert_eq!(fs.read(directory, 0, &mut [0; 4]), Err(EISDIR));
    }

    #[test]
    fn symbolic_links() {
        let mut fs = FileSystem::new(clock);
        let target = fs.write_file("/usr/bin/tool", b"#!", 0o755).unwrap();
        fs.mkdir(ROOT, "/bin", 0o755).unwrap();
        let link = fs.symlink(ROOT, "../usr/bin/tool", "/bin/tool").unwrap();
        assert_eq!(fs.lookup(ROOT, "/bin/tool", true), Ok(target));
        assert_eq!(fs.lookup(ROOT, "/bin/tool", false), Ok(link));
        assert_eq!(fs.readlink(link), Ok("../usr/bin/tool"));
        assert_eq!(fs.stat(link).unwrap().mode & S_IFMT, S_IFLNK);
        // Directory links in the middle of a path.
        fs.symlink(ROOT, "/usr", "/u").unwrap();
        assert_eq!(fs.lookup(ROOT, "/u/bin/tool", false), Ok(target));
        // Loops end with ELOOP.
        fs.symlink(ROOT, "/loop2", "/loop1").unwrap();
        fs.symlink(ROOT, "/loop1", "/loop2").unwrap();
        assert_eq!(fs.lookup(ROOT, "/loop1", true), Err(ELOOP));
        // Dangling link.
        fs.symlink(ROOT, "/nowhere", "/dangling").unwrap();
        assert_eq!(fs.lookup(ROOT, "/dangling", true), Err(ENOENT));
        assert!(fs.lookup(ROOT, "/dangling", false).is_ok());
    }

    #[test]
    fn hard_links_share_the_file_and_are_protected() {
        let mut fs = FileSystem::new(clock);
        fs.mkdir(ROOT, "/tmp", 0o1777).unwrap();
        let ino = fs.write_file("/tmp/a", b"data", 0o644).unwrap();
        fs.link(ino, ROOT, "/tmp/b").unwrap();
        assert_eq!(fs.lookup(ROOT, "/tmp/b", false), Ok(ino));
        assert_eq!(fs.stat(ino).unwrap().links, 2);
        assert_eq!(fs.link(ino, ROOT, "/tmp/b"), Err(EEXIST));
        let tmp = fs.lookup(ROOT, "/tmp", true).unwrap();
        assert_eq!(fs.link(tmp, ROOT, "/tmp/c"), Err(EPERM));
        // Another user cannot name a file they could not write.
        fs.actor = Some(alloc::sync::Arc::new(Cred {
            fsuid: 1000,
            fsgid: 1000,
            ..Cred::default()
        }));
        assert_eq!(fs.link(ino, ROOT, "/tmp/mine"), Err(EPERM));
        fs.actor = None;
        fs.unlink(ROOT, "/tmp/a").unwrap();
        let mut data = [0u8; 4];
        assert_eq!(fs.read(ino, 0, &mut data), Ok(4));
        assert_eq!(fs.stat(ino).unwrap().links, 1);
        fs.unlink(ROOT, "/tmp/b").unwrap();
        assert!(fs.stat(ino).is_err());
    }

    #[test]
    fn sizes_past_the_file_limit_are_refused() {
        let mut fs = FileSystem::new(clock);
        let ino = fs.write_file("/big", b"data", 0o644).unwrap();
        assert_eq!(fs.truncate(ino, FILE_MAX as u64 + 1), Err(EFBIG));
        assert_eq!(fs.truncate(ino, (1 << 32) + 5), Err(EFBIG));
        assert_eq!(fs.write(ino, u64::MAX, b"x"), Err(EFBIG));
        assert_eq!(fs.read(ino, u64::MAX, &mut [0]), Ok(0));
        assert_eq!(fs.stat(ino).unwrap().size, 4);
    }

    #[test]
    fn unlink_rmdir_and_counts() {
        let mut fs = FileSystem::new(clock);
        let base = fs.inode_count();
        fs.mkdir(ROOT, "/tmp", 0o1777).unwrap();
        assert_eq!(fs.stat(ROOT).unwrap().links, 3);
        fs.write_file("/tmp/x", b"data", 0o600).unwrap();
        fs.unlink(ROOT, "/tmp/x").unwrap();
        assert_eq!(fs.lookup(ROOT, "/tmp/x", true), Err(ENOENT));
        fs.rmdir(ROOT, "/tmp").unwrap();
        assert_eq!(fs.stat(ROOT).unwrap().links, 2);
        assert_eq!(fs.inode_count(), base);
        assert_eq!(fs.rmdir(ROOT, "/"), Err(EBUSY));
    }

    #[test]
    fn rename_rules() {
        let mut fs = FileSystem::new(clock);
        fs.write_file("/a/one", b"1", 0o644).unwrap();
        fs.write_file("/a/two", b"2", 0o644).unwrap();
        fs.mkdir_all("/b/c", 0o755).unwrap();
        // File over file replaces it.
        fs.rename(ROOT, "/a/one", "/a/two").unwrap();
        let two = fs.lookup(ROOT, "/a/two", true).unwrap();
        assert_eq!(read_all(&fs, two), b"1");
        assert_eq!(fs.lookup(ROOT, "/a/one", true), Err(ENOENT));
        // Directory moves keep their contents and fix "..".
        fs.rename(ROOT, "/a", "/b/c/a").unwrap();
        let moved = fs.lookup(ROOT, "/b/c/a", true).unwrap();
        assert_eq!(fs.lookup(moved, "../../..", true), Ok(ROOT));
        assert_eq!(fs.path_of(moved).unwrap(), "/b/c/a");
        // Never into itself; never a directory over a file or vice versa.
        assert_eq!(fs.rename(ROOT, "/b", "/b/c/a/b"), Err(EINVAL));
        fs.write_file("/file", b"", 0o644).unwrap();
        assert_eq!(fs.rename(ROOT, "/b", "/file"), Err(ENOTDIR));
        assert_eq!(fs.rename(ROOT, "/file", "/b"), Err(EISDIR));
        assert_eq!(fs.rename(ROOT, "/b", "/b"), Ok(()));
    }

    #[test]
    fn directory_listing_and_paths() {
        let mut fs = FileSystem::new(clock);
        fs.mkdir_all("/home/user", 0o755).unwrap();
        fs.write_file("/home/user/año.txt", "ñ".as_bytes(), 0o644)
            .unwrap();
        fs.create(ROOT, "/null", Node::Device(Device::Null), 0o666)
            .unwrap();
        let home = fs.lookup(ROOT, "/home/user", true).unwrap();
        let names: Vec<String> = fs
            .entries(home)
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert_eq!(names, [".", "..", "año.txt"]);
        let root: Vec<(String, EntryType)> = fs
            .entries(ROOT)
            .unwrap()
            .into_iter()
            .map(|e| (e.name, e.kind))
            .collect();
        assert!(root.contains(&("null".to_string(), EntryType::CharDevice)));
        assert_eq!(fs.path_of(ROOT).unwrap(), "/");
        assert_eq!(fs.path_of(home).unwrap(), "/home/user");
        let null = fs.lookup(ROOT, "/null", true).unwrap();
        assert_eq!(fs.stat(null).unwrap().rdev, (1 << 8) | 3);
    }
}
