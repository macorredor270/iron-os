//! Process credentials and the one permission rule they are checked with.

extern crate alloc;

use alloc::sync::Arc;
use alloc::vec::Vec;

use crate::errno::{EFAULT, EINVAL, EPERM};
use crate::linux::{Sys, UserSpace};

pub const R: u32 = 4;
pub const W: u32 = 2;
pub const X: u32 = 1;

/// Linux's "leave unchanged" id.
pub const KEEP: u32 = u32::MAX;
const NGROUPS_MAX: u64 = 65536;

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct Cred {
    pub ruid: u32,
    pub euid: u32,
    pub suid: u32,
    pub fsuid: u32,
    pub rgid: u32,
    pub egid: u32,
    pub sgid: u32,
    pub fsgid: u32,
    pub groups: Vec<u32>,
    pub no_new_privs: bool,
}

impl Cred {
    /// Effective root holds every privilege (there are no capabilities).
    pub fn is_root(&self) -> bool {
        self.euid == 0
    }

    pub fn in_group(&self, gid: u32) -> bool {
        self.fsgid == gid || self.groups.contains(&gid)
    }

    /// Unix mode bits: only the first matching class (owner, group, other) counts.
    pub fn permits(&self, mode: u32, uid: u32, gid: u32, mask: u32) -> bool {
        let shift = if self.fsuid == uid {
            6
        } else if self.in_group(gid) {
            3
        } else {
            0
        };
        self.fsuid == 0 || (mode >> shift) & mask == mask
    }

    /// The identity `access()` asks about: the real ids instead of the effective ones.
    pub fn real(&self) -> Self {
        Self {
            fsuid: self.ruid,
            fsgid: self.rgid,
            ..self.clone()
        }
    }

    /// The credentials a program starts with. Set-id bits of the file count
    /// only when `trusted` (not sandboxed) and without `no_new_privs`.
    /// ptrace does not exist, so there is no tracer to consider.
    pub fn exec(&self, mode: u32, uid: u32, gid: u32, trusted: bool) -> Self {
        let mut new = self.clone();
        if trusted && !self.no_new_privs {
            if mode & 0o4000 != 0 {
                new.euid = uid;
            }
            // Without group execute the bit means mandatory locking.
            if mode & 0o2010 == 0o2010 {
                new.egid = gid;
            }
        }
        (new.suid, new.fsuid) = (new.euid, new.euid);
        (new.sgid, new.fsgid) = (new.egid, new.egid);
        new
    }

    /// `AT_SECURE`: the program holds ids its caller does not.
    pub fn secure(&self) -> bool {
        self.euid != self.ruid || self.egid != self.rgid
    }

    /// Whether another process's private data (`/proc/<pid>/exe`) is visible.
    pub fn may_inspect(&self, target: &Self) -> bool {
        self.is_root()
            || [target.ruid, target.euid, target.suid]
                .iter()
                .all(|&id| id == self.fsuid)
                && [target.rgid, target.egid, target.sgid]
                    .iter()
                    .all(|&id| id == self.fsgid)
    }

    /// Whether a sender with these ids may signal a target (`kill(2)`).
    pub fn may_signal(&self, ruid: u32, suid: u32) -> bool {
        self.is_root()
            || [self.ruid, self.euid]
                .iter()
                .any(|&id| id == ruid || id == suid)
    }
}

/// `set*uid`, `set*gid`, on one `[real, effective, saved, fs]` set. `root` is
/// the privilege to pick any id.
fn set_ids(ids: [u32; 4], root: bool, sys: Sys, args: [u64; 6]) -> Result<[u32; 4], i64> {
    let [mut r, mut e, mut s, _] = ids;
    let [a, b, c] = [args[0] as u32, args[1] as u32, args[2] as u32];
    let among = |id: u32, set: &[u32]| id == KEEP || root || set.contains(&id);
    match sys {
        Sys::Setuid | Sys::Setgid => {
            if a == KEEP {
                return Err(EINVAL);
            }
            if root {
                (r, e, s) = (a, a, a);
            } else if a == r || a == s {
                e = a;
            } else {
                return Err(EPERM);
            }
        }
        Sys::Setreuid | Sys::Setregid => {
            if !among(a, &ids[..2]) || !among(b, &ids[..3]) {
                return Err(EPERM);
            }
            let old = r;
            if a != KEEP {
                r = a;
            }
            if b != KEEP {
                e = b;
            }
            if a != KEEP || (b != KEEP && b != old) {
                s = e;
            }
        }
        _ => {
            if ![a, b, c].iter().all(|&id| among(id, &ids[..3])) {
                return Err(EPERM);
            }
            for (slot, id) in [(&mut r, a), (&mut e, b), (&mut s, c)] {
                if id != KEEP {
                    *slot = id;
                }
            }
        }
    }
    Ok([r, e, s, e])
}

/// The i386 calls with 16-bit ids, as their 32-bit forms: 0xffff means "keep".
pub fn widen16(number: u16, args: [u64; 6]) -> (Sys, [u64; 6]) {
    let id = |value: u64| {
        if value as u16 == u16::MAX {
            KEEP.into()
        } else {
            u64::from(value as u16)
        }
    };
    let [a, b, c, ..] = args;
    let ids = [id(a), id(b), id(c), 0, 0, 0];
    let owner = [a, id(b), id(c), 0, 0, 0];
    match number {
        23 => (Sys::Setuid, ids),
        46 => (Sys::Setgid, ids),
        70 => (Sys::Setreuid, ids),
        71 => (Sys::Setregid, ids),
        164 => (Sys::Setresuid, ids),
        170 => (Sys::Setresgid, ids),
        138 => (Sys::Setfsuid, ids),
        139 => (Sys::Setfsgid, ids),
        165 => (Sys::Getresuid, args),
        171 => (Sys::Getresgid, args),
        80 => (Sys::Getgroups, args),
        81 => (Sys::Setgroups, args),
        182 => (Sys::Chown, owner),
        16 => (Sys::Lchown, owner),
        95 => (Sys::Fchown, owner),
        _ => (Sys::Unknown(number.into()), args),
    }
}

/// The credential system calls. `size` is the width in bytes of an id in user
/// memory. Returns the syscall result.
pub fn syscall(
    cred: &mut Arc<Cred>,
    user: &mut dyn UserSpace,
    sys: Sys,
    args: [u64; 6],
    size: usize,
) -> i64 {
    let root = cred.is_root();
    let uids = [cred.ruid, cred.euid, cred.suid, cred.fsuid];
    let gids = [cred.rgid, cred.egid, cred.sgid, cred.fsgid];
    let result = (|| {
        Ok(match sys {
            Sys::Getuid => cred.ruid.into(),
            Sys::Geteuid => cred.euid.into(),
            Sys::Getgid => cred.rgid.into(),
            Sys::Getegid => cred.egid.into(),
            Sys::Getresuid | Sys::Getresgid => {
                let ids = if sys == Sys::Getresuid { uids } else { gids };
                for (&address, id) in args.iter().zip(&ids[..3]) {
                    if !user.copy_to_user(address, &id.to_le_bytes()[..size]) {
                        return Err(EFAULT);
                    }
                }
                0
            }
            Sys::Setuid | Sys::Setreuid | Sys::Setresuid => {
                let [r, e, s, f] = set_ids(uids, root, sys, args)?;
                let new = Arc::make_mut(cred);
                (new.ruid, new.euid, new.suid, new.fsuid) = (r, e, s, f);
                0
            }
            Sys::Setgid | Sys::Setregid | Sys::Setresgid => {
                let [r, e, s, f] = set_ids(gids, root, sys, args)?;
                let new = Arc::make_mut(cred);
                (new.rgid, new.egid, new.sgid, new.fsgid) = (r, e, s, f);
                0
            }
            // Both return the previous value whether or not they change it.
            Sys::Setfsuid => {
                let id = args[0] as u32;
                if id != KEEP && (root || uids.contains(&id)) {
                    Arc::make_mut(cred).fsuid = id;
                }
                uids[3].into()
            }
            Sys::Setfsgid => {
                let id = args[0] as u32;
                if id != KEEP && (root || gids.contains(&id)) {
                    Arc::make_mut(cred).fsgid = id;
                }
                gids[3].into()
            }
            Sys::Getgroups => {
                let count = i32::try_from(args[0] as i64).map_err(|_| EINVAL)?;
                if count != 0 {
                    if (count as usize) < cred.groups.len() {
                        return Err(EINVAL);
                    }
                    for (index, gid) in cred.groups.iter().enumerate() {
                        if !user.copy_to_user(
                            args[1] + (size * index) as u64,
                            &gid.to_le_bytes()[..size],
                        ) {
                            return Err(EFAULT);
                        }
                    }
                }
                cred.groups.len() as i64
            }
            Sys::Setgroups => {
                if !root {
                    return Err(EPERM);
                }
                if args[0] > NGROUPS_MAX {
                    return Err(EINVAL);
                }
                let mut groups = Vec::new();
                for index in 0..args[0] {
                    let mut bytes = [0; 4];
                    if !user.copy_from_user(args[1] + size as u64 * index, &mut bytes[..size]) {
                        return Err(EFAULT);
                    }
                    groups.push(u32::from_le_bytes(bytes));
                }
                Arc::make_mut(cred).groups = groups;
                0
            }
            _ => 0,
        })
    })();
    result.unwrap_or_else(|error: i64| -error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropping_root_is_permanent_and_saved_ids_allow_return() {
        let drop = set_ids([0; 4], true, Sys::Setuid, [1000, 0, 0, 0, 0, 0]).unwrap();
        assert_eq!(drop, [1000; 4]);
        assert_eq!(set_ids(drop, false, Sys::Setuid, [0; 6]), Err(EPERM));
        let kept = set_ids([0; 4], true, Sys::Setresuid, [1000, 1000, 0, 0, 0, 0]).unwrap();
        let back = set_ids(
            kept,
            false,
            Sys::Setresuid,
            [u64::MAX, 0, u64::MAX, 0, 0, 0],
        );
        assert_eq!(back, Ok([1000, 0, 0, 0]));
    }

    #[test]
    fn set_id_on_exec_is_ignored_when_untrusted() {
        let user = set_ids([0; 4], true, Sys::Setuid, [1000, 0, 0, 0, 0, 0]).unwrap();
        let mut cred = Cred::default();
        (cred.ruid, cred.euid, cred.suid, cred.fsuid) = (user[0], user[1], user[2], user[3]);
        let raised = cred.exec(0o4755, 0, 0, true);
        assert!(raised.is_root() && raised.secure() && raised.ruid == 1000);
        assert!(!cred.exec(0o4755, 0, 0, false).is_root());
        cred.no_new_privs = true;
        assert!(!cred.exec(0o4755, 0, 0, true).is_root());
    }

    #[test]
    fn the_tree_enforces_permissions_for_its_actor() {
        use crate::vfs::{FileSystem, Node, ROOT};
        let mut fs = FileSystem::new(|| 0);
        fs.create(ROOT, "/tmp", Node::Directory(Default::default()), 0o1777)
            .unwrap();
        fs.create(ROOT, "/tmp/root", Node::File(Vec::new()), 0o600)
            .unwrap();
        fs.actor = Some(Arc::new(Cred {
            fsuid: 1000,
            fsgid: 1000,
            ..Cred::default()
        }));
        let other = fs.lookup(ROOT, "/tmp/root", true).unwrap();
        assert!(fs.access(other, R).is_err());
        assert!(fs.chmod(other, 0o777).is_err());
        assert!(fs.chown(other, 1000, KEEP).is_err());
        assert!(fs.unlink(ROOT, "/tmp/root").is_err()); // sticky
        let own = fs
            .create(ROOT, "/tmp/own", Node::File(Vec::new()), 0o4755)
            .unwrap();
        assert_eq!(fs.stat(own).unwrap().uid, 1000);
        fs.write(own, 0, b"x").unwrap();
        assert_eq!(fs.stat(own).unwrap().mode & 0o4000, 0);
        assert!(fs.unlink(ROOT, "/tmp/own").is_ok());
    }

    #[test]
    fn only_the_first_matching_class_counts() {
        let user = Cred {
            fsuid: 1000,
            fsgid: 100,
            ..Cred::default()
        };
        assert!(!user.permits(0o077, 1000, 100, R));
        assert!(user.permits(0o040, 0, 100, R));
        assert!(!user.permits(0o640, 0, 0, R));
    }
}
