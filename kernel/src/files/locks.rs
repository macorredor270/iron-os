//! Advisory file locks: `fcntl` record locks, owned by a descriptor table or
//! (`F_OFD_*`) by an open file, and `flock`, which is independent of both.

use super::*;

const MAX_LOCKS: usize = 4096;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Owner {
    /// A descriptor table, so the threads of a process share their locks.
    Table(u64),
    /// Address of an open file description.
    File(usize),
    Flock(usize),
}

impl Owner {
    fn is_flock(self) -> bool {
        matches!(self, Owner::Flock(_))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Lock {
    ino: Ino,
    owner: Owner,
    pid: u32,
    start: u64,
    /// Exclusive; `u64::MAX` reaches the end of the file, however it grows.
    end: u64,
    exclusive: bool,
}

static LOCKS: SpinLock<Vec<Lock>> = SpinLock::new(Vec::new());

fn channel() -> usize {
    &raw const LOCKS as usize
}

fn conflict(locks: &[Lock], wanted: &Lock) -> Option<Lock> {
    locks
        .iter()
        .find(|held| {
            held.ino == wanted.ino
                && held.owner != wanted.owner
                && held.owner.is_flock() == wanted.owner.is_flock()
                && held.start < wanted.end
                && wanted.start < held.end
                && (held.exclusive || wanted.exclusive)
        })
        .copied()
}

/// Replaces what `wanted.owner` holds in the range by `wanted`, or by nothing.
fn replace(locks: &mut Vec<Lock>, mut wanted: Lock, unlock: bool) {
    let mut kept = Vec::new();
    locks.retain(|held| {
        if held.ino != wanted.ino || held.owner != wanted.owner {
            return true;
        }
        let same = !unlock && held.exclusive == wanted.exclusive;
        if same && held.start <= wanted.end && wanted.start <= held.end {
            wanted.start = wanted.start.min(held.start);
            wanted.end = wanted.end.max(held.end);
            return false;
        }
        if held.start >= wanted.end || wanted.start >= held.end {
            return true;
        }
        if held.start < wanted.start {
            kept.push(Lock {
                end: wanted.start,
                ..*held
            });
        }
        if held.end > wanted.end {
            kept.push(Lock {
                start: wanted.end,
                ..*held
            });
        }
        false
    });
    locks.append(&mut kept);
    if !unlock {
        locks.push(wanted);
    }
}

fn try_lock(wanted: Lock) -> Result<(), i64> {
    let mut locks = LOCKS.lock();
    if conflict(&locks, &wanted).is_some() {
        return Err(EAGAIN);
    }
    if locks.len() >= MAX_LOCKS {
        return Err(ENOLCK);
    }
    replace(&mut locks, wanted, false);
    drop(locks);
    // A write lock turned into a read lock lets others in.
    sched::wake(channel());
    Ok(())
}

/// Takes the lock, waiting for its holders if `wait`.
/// shortcut: two processes waiting for each other are not detected (EDEADLK);
/// a signal ends the wait. Upgrade when a program relies on the error.
fn lock(wanted: Lock, wait: bool) -> Result<(), i64> {
    loop {
        match try_lock(wanted) {
            Err(EAGAIN) if wait => {}
            other => return other,
        }
        if !sched::wait_until_interruptible(
            channel(),
            || conflict(&LOCKS.lock(), &wanted).is_none(),
            crate::process::current_has_unblocked_signal,
        ) {
            return Err(EINTR);
        }
    }
}

fn unlock(range: Lock) {
    replace(&mut LOCKS.lock(), range, true);
    sched::wake(channel());
}

fn release(matches: impl Fn(&Lock) -> bool) {
    let mut locks = LOCKS.lock();
    let before = locks.len();
    locks.retain(|lock| !matches(lock));
    let released = locks.len() != before;
    drop(locks);
    if released {
        sched::wake(channel());
    }
}

/// The last descriptor of an open file is gone, and its own locks with it.
pub(super) fn release_file(file: &OpenFile) {
    let id = file as *const OpenFile as usize;
    release(|lock| lock.owner == Owner::File(id) || lock.owner == Owner::Flock(id));
}

/// Identity of a descriptor table as lock owner: a copy (`fork`) is a new
/// owner without locks, and dropping the table (`exit`) releases them.
pub(super) struct Table(u64);

impl Default for Table {
    fn default() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Table(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

impl Clone for Table {
    fn clone(&self) -> Self {
        Table::default()
    }
}

impl Drop for Table {
    fn drop(&mut self) {
        release(|lock| lock.owner == Owner::Table(self.0));
    }
}

impl Table {
    /// POSIX: closing any descriptor of a file drops all the locks on it.
    pub(super) fn closed(&self, file: &OpenFile) {
        if file.is_regular() {
            release(|lock| lock.owner == Owner::Table(self.0) && lock.ino == file.ino);
        }
    }
}

/// Offsets of `struct flock`: l_start, l_len, l_pid, and whether they are 64 bits.
fn layout(word: usize, command: u64) -> (usize, usize, usize, bool) {
    match (word, command) {
        (4, 5..=7) => (4, 8, 12, false),
        (4, _) => (4, 12, 20, true),
        _ => (8, 16, 24, true),
    }
}

fn record_lock(
    process: &Process,
    user: &mut dyn UserSpace,
    file: &Arc<OpenFile>,
    command: u64,
    address: u64,
) -> Result<i64, i64> {
    const F_WRLCK: i16 = 1;
    const F_UNLCK: i16 = 2;
    if !file.is_regular() {
        return Err(EINVAL);
    }
    let (start_at, len_at, pid_at, wide) = layout(user.word(), command);
    let mut raw = [0u8; 32];
    let raw = &mut raw[..pid_at + 4];
    if !user.copy_from_user(address, raw) {
        return Err(EFAULT);
    }
    let field = |raw: &[u8], at: usize| {
        if wide {
            i64::from_le_bytes(raw[at..at + 8].try_into().unwrap())
        } else {
            i32::from_le_bytes(raw[at..at + 4].try_into().unwrap()) as i64
        }
    };
    let kind = i16::from_le_bytes([raw[0], raw[1]]);
    let base = match i16::from_le_bytes([raw[2], raw[3]]) {
        0 => 0,
        1 => *file.offset.lock() as i64,
        2 => with_fs(&process.cred, |fs| Ok(fs.stat(file.ino)?.size))? as i64,
        _ => return Err(EINVAL),
    };
    let (start, len) = (field(raw, start_at), field(raw, len_at));
    let start = base.checked_add(start).ok_or(EOVERFLOW)?;
    let end = start.checked_add(len).ok_or(EOVERFLOW)?;
    let (start, end) = if len < 0 { (end, start) } else { (start, end) };
    if start < 0 || !(0..=F_UNLCK).contains(&kind) {
        return Err(EINVAL);
    }
    let ofd = command >= 36;
    let wanted = Lock {
        ino: file.ino,
        owner: if ofd {
            Owner::File(Arc::as_ptr(file) as usize)
        } else {
            Owner::Table(process.files.lock().locks.0)
        },
        pid: process.pid as u32,
        start: start as u64,
        end: if len == 0 { u64::MAX } else { end as u64 },
        exclusive: kind == F_WRLCK,
    };
    if matches!(command, 5 | 12 | 36) {
        let held = conflict(&LOCKS.lock(), &wanted);
        let Some(held) = held else {
            raw[..2].copy_from_slice(&F_UNLCK.to_le_bytes());
            return if user.copy_to_user(address, raw) {
                Ok(0)
            } else {
                Err(EFAULT)
            };
        };
        let len = if held.end == u64::MAX {
            0
        } else {
            held.end - held.start
        };
        let size = if wide { 8 } else { 4 };
        raw[..2].copy_from_slice(&(held.exclusive as i16).to_le_bytes());
        raw[2..4].fill(0);
        raw[start_at..start_at + size].copy_from_slice(&held.start.to_le_bytes()[..size]);
        raw[len_at..len_at + size].copy_from_slice(&len.to_le_bytes()[..size]);
        let pid = match held.owner {
            Owner::Table(_) => held.pid,
            _ => u32::MAX,
        };
        raw[pid_at..pid_at + 4].copy_from_slice(&pid.to_le_bytes());
        return if user.copy_to_user(address, raw) {
            Ok(0)
        } else {
            Err(EFAULT)
        };
    }
    if kind == F_UNLCK {
        unlock(wanted);
        return Ok(0);
    }
    if !(if wanted.exclusive {
        file.writable()
    } else {
        file.readable()
    }) {
        return Err(EBADF);
    }
    lock(wanted, matches!(command, 7 | 14 | 38)).map(|()| 0)
}

pub fn flock(process: &mut Process, fd: u64, operation: u64) -> i64 {
    const LOCK_SH: u64 = 1;
    const LOCK_EX: u64 = 2;
    const LOCK_NB: u64 = 4;
    const LOCK_UN: u64 = 8;
    result((|| {
        let file = process.files.lock().get(fd)?;
        let wanted = Lock {
            ino: file.ino,
            owner: Owner::Flock(Arc::as_ptr(&file) as usize),
            pid: process.pid as u32,
            start: 0,
            end: u64::MAX,
            exclusive: operation & !LOCK_NB == LOCK_EX,
        };
        match operation & !LOCK_NB {
            LOCK_SH | LOCK_EX => lock(wanted, operation & LOCK_NB == 0)?,
            LOCK_UN => unlock(wanted),
            _ => return Err(EINVAL),
        }
        Ok(0)
    })())
}

pub fn fcntl(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fd: u64,
    command: u64,
    argument: u64,
) -> i64 {
    const F_DUPFD: u64 = 0;
    const F_GETFD: u64 = 1;
    const F_SETFD: u64 = 2;
    const F_GETFL: u64 = 3;
    const F_SETFL: u64 = 4;
    const F_DUPFD_CLOEXEC: u64 = 1030;
    const FD_CLOEXEC: u64 = 1;
    result((|| {
        let file = process.files.lock().get(fd)?;
        let index = fd as usize;
        match command {
            F_DUPFD | F_DUPFD_CLOEXEC => {
                process
                    .files
                    .lock()
                    .insert(file, command == F_DUPFD_CLOEXEC, argument as usize)
            }
            F_GETFD => Ok(process.files.lock().slots[index]
                .as_ref()
                .is_some_and(|slot| slot.close_on_exec) as i64),
            F_SETFD => {
                if let Some(slot) = process.files.lock().slots[index].as_mut() {
                    slot.close_on_exec = argument & FD_CLOEXEC != 0;
                }
                Ok(0)
            }
            F_GETFL => Ok(*file.flags.lock() as i64),
            F_SETFL => {
                let mut flags = file.flags.lock();
                *flags = (*flags & O_ACCMODE) | (argument as u32 & (O_APPEND | O_NONBLOCK));
                Ok(0)
            }
            // F_GETLK, F_SETLK, F_SETLKW; their 64-bit forms on x86-32; F_OFD_*.
            5..=7 | 36..=38 => record_lock(process, user, &file, command, argument),
            12..=14 if user.word() == 4 => record_lock(process, user, &file, command, argument),
            _ => Err(EINVAL),
        }
    })())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(owner: u64, start: u64, end: u64, exclusive: bool) -> Lock {
        Lock {
            ino: 1,
            owner: Owner::Table(owner),
            pid: owner as u32,
            start,
            end,
            exclusive,
        }
    }

    #[test]
    fn record_locks_split_merge_and_conflict() {
        let mut locks = Vec::new();
        replace(&mut locks, range(1, 0, 100, true), false);
        assert!(conflict(&locks, &range(2, 50, 60, false)).is_some());
        assert!(conflict(&locks, &range(1, 50, 60, true)).is_none());
        // A hole in the middle leaves both ends locked.
        replace(&mut locks, range(1, 40, 60, false), true);
        assert!(conflict(&locks, &range(2, 40, 60, true)).is_none());
        assert!(conflict(&locks, &range(2, 39, 40, true)).is_some());
        assert!(conflict(&locks, &range(2, 60, u64::MAX, true)).is_some());
        // Filling it again gives one lock back.
        replace(&mut locks, range(1, 40, 60, true), false);
        assert_eq!(locks, [range(1, 0, 100, true)]);
        // Readers share; `flock` does not see record locks.
        replace(&mut locks, range(1, 0, 100, false), false);
        assert!(conflict(&locks, &range(2, 0, 10, false)).is_none());
        let whole = Lock {
            owner: Owner::Flock(9),
            ..range(2, 0, u64::MAX, true)
        };
        assert!(conflict(&locks, &whole).is_none());
    }
}
