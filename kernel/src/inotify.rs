//! `inotify` over the RAM file tree: bounded event queues fed by the VFS.
// shortcut: only changes made through `vfs::FileSystem` are seen (not the
// disk mounts), and there is no access/open/close event; libuv asks for none.

extern crate alloc;

use crate::errno::*;
use crate::sched;
use crate::sync::SpinLock;
use crate::vfs::{FileSystem, Ino};
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;

pub const IN_MODIFY: u32 = 0x2;
pub const IN_ATTRIB: u32 = 0x4;
pub const IN_MOVED_FROM: u32 = 0x40;
pub const IN_MOVED_TO: u32 = 0x80;
pub const IN_CREATE: u32 = 0x100;
pub const IN_DELETE: u32 = 0x200;
pub const IN_DELETE_SELF: u32 = 0x400;
pub const IN_MOVE_SELF: u32 = 0x800;
pub const IN_Q_OVERFLOW: u32 = 0x4000;
pub const IN_IGNORED: u32 = 0x8000;
pub const IN_ISDIR: u32 = 0x4000_0000;
pub const IN_ONLYDIR: u32 = 0x0100_0000;
pub const IN_DONT_FOLLOW: u32 = 0x0200_0000;
pub const IN_MASK_ADD: u32 = 0x2000_0000;
pub const IN_ONESHOT: u32 = 0x8000_0000;
/// The event bits a watch can ask for.
pub const ALL_EVENTS: u32 = 0xfff;

/// Events a queue holds before it reports an overflow.
const MAX_EVENTS: usize = 256;
const MAX_WATCHES: usize = 1024;

#[derive(Clone, PartialEq, Eq)]
struct Event {
    wd: i32,
    mask: u32,
    cookie: u32,
    name: String,
}

struct Watch {
    wd: i32,
    ino: Ino,
    mask: u32,
}

#[derive(Default)]
struct State {
    watches: Vec<Watch>,
    queue: VecDeque<Event>,
    last_wd: i32,
}

#[derive(Default)]
pub struct Inotify {
    state: SpinLock<State>,
}

/// Instances that are still open; closing the descriptor frees the watches.
static INSTANCES: SpinLock<Vec<Weak<Inotify>>> = SpinLock::new(Vec::new());

fn instances() -> Vec<Arc<Inotify>> {
    let mut list = INSTANCES.lock();
    list.retain(|weak| weak.strong_count() > 0);
    list.iter().filter_map(Weak::upgrade).collect()
}

impl State {
    fn push(&mut self, event: Event) {
        // Identical consecutive events are merged, as in Linux.
        if self.queue.back() == Some(&event) {
            return;
        }
        if self.queue.len() < MAX_EVENTS {
            self.queue.push_back(event);
        } else if self
            .queue
            .back()
            .is_some_and(|last| last.mask != IN_Q_OVERFLOW)
        {
            self.queue.push_back(Event {
                wd: -1,
                mask: IN_Q_OVERFLOW,
                cookie: 0,
                name: String::new(),
            });
        }
    }

    /// Queues `mask` on every watch of `ino` that asked for it.
    fn deliver(&mut self, ino: Ino, mask: u32, cookie: u32, name: &str) -> bool {
        let found: Vec<(i32, u32)> = self
            .watches
            .iter()
            .filter(|watch| watch.ino == ino && watch.mask & mask != 0)
            .map(|watch| (watch.wd, watch.mask))
            .collect();
        for &(wd, asked) in &found {
            self.push(Event {
                wd,
                mask,
                cookie,
                name: String::from(name),
            });
            if asked & IN_ONESHOT != 0 {
                self.remove(wd);
            }
        }
        !found.is_empty()
    }

    fn remove(&mut self, wd: i32) -> bool {
        let Some(index) = self.watches.iter().position(|watch| watch.wd == wd) else {
            return false;
        };
        self.watches.remove(index);
        self.push(Event {
            wd,
            mask: IN_IGNORED,
            cookie: 0,
            name: String::new(),
        });
        true
    }
}

impl Inotify {
    pub fn new() -> Arc<Self> {
        let instance = Arc::new(Self::default());
        INSTANCES.lock().push(Arc::downgrade(&instance));
        instance
    }

    pub fn channel(&self) -> usize {
        self as *const Self as usize
    }

    fn notify_waiters(&self) {
        if sched::is_initialized() {
            sched::wake(self.channel());
            crate::files::wake_poll();
        }
    }

    pub fn add_watch(&self, ino: Ino, mask: u32) -> Result<i32, i64> {
        let mut state = self.state.lock();
        if let Some(watch) = state.watches.iter_mut().find(|watch| watch.ino == ino) {
            watch.mask = if mask & IN_MASK_ADD != 0 {
                watch.mask | mask
            } else {
                mask
            };
            return Ok(watch.wd);
        }
        if state.watches.len() >= MAX_WATCHES {
            return Err(ENOSPC);
        }
        state.last_wd += 1;
        let wd = state.last_wd;
        state.watches.push(Watch { wd, ino, mask });
        Ok(wd)
    }

    pub fn remove_watch(&self, wd: i32) -> Result<(), i64> {
        if !self.state.lock().remove(wd) {
            return Err(EINVAL);
        }
        self.notify_waiters();
        Ok(())
    }

    pub fn readable(&self) -> bool {
        !self.state.lock().queue.is_empty()
    }

    /// Whole `struct inotify_event` records that fit in `length` bytes; empty
    /// when nothing is queued, `EINVAL` when the next one does not fit.
    pub fn take(&self, length: usize) -> Result<Vec<u8>, i64> {
        let mut state = self.state.lock();
        let mut out = Vec::new();
        while let Some(event) = state.queue.front() {
            // NUL-terminated name, padded to the header size.
            let padded = if event.name.is_empty() {
                0
            } else {
                (event.name.len() + 1).next_multiple_of(16)
            };
            if out.len() + 16 + padded > length {
                if out.is_empty() {
                    return Err(EINVAL);
                }
                break;
            }
            out.extend_from_slice(&event.wd.to_le_bytes());
            out.extend_from_slice(&event.mask.to_le_bytes());
            out.extend_from_slice(&event.cookie.to_le_bytes());
            out.extend_from_slice(&(padded as u32).to_le_bytes());
            out.extend_from_slice(event.name.as_bytes());
            out.resize(out.len() + padded - event.name.len(), 0);
            state.queue.pop_front();
        }
        Ok(out)
    }
}

/// A directory entry appeared, disappeared or moved.
pub fn entry_changed(directory: Ino, name: &str, mask: u32, cookie: u32) {
    for instance in instances() {
        if instance.state.lock().deliver(directory, mask, cookie, name) {
            instance.notify_waiters();
        }
    }
}

/// An inode changed: watches on it, and on directories that contain it.
pub fn inode_changed(fs: &FileSystem, ino: Ino, mask: u32) {
    for instance in instances() {
        let watched: Vec<Ino> = instance
            .state
            .lock()
            .watches
            .iter()
            .map(|watch| watch.ino)
            .collect();
        let mut queued = false;
        for target in watched {
            if target == ino {
                queued |= instance.state.lock().deliver(target, mask, 0, "");
            } else if let Some(name) = fs.name_in(target, ino) {
                queued |= instance.state.lock().deliver(target, mask, 0, &name);
            }
        }
        if queued {
            instance.notify_waiters();
        }
    }
}

/// The inode is gone: report it and drop its watches.
pub fn inode_removed(ino: Ino) {
    for instance in instances() {
        let mut state = instance.state.lock();
        let gone: Vec<i32> = state
            .watches
            .iter()
            .filter(|watch| watch.ino == ino)
            .map(|watch| watch.wd)
            .collect();
        state.deliver(ino, IN_DELETE_SELF, 0, "");
        for wd in &gone {
            state.remove(*wd);
        }
        drop(state);
        if !gone.is_empty() {
            instance.notify_waiters();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_are_delivered_bounded_and_released() {
        let instance = Inotify::new();
        let wd = instance.add_watch(7, IN_CREATE).unwrap();
        entry_changed(7, "a", IN_CREATE, 0);
        entry_changed(7, "b", IN_DELETE, 0); // not asked for
        assert_eq!(instance.take(8), Err(EINVAL));
        assert_eq!(instance.take(64).unwrap().len(), 32);
        for index in 0..MAX_EVENTS + 10 {
            entry_changed(7, &alloc::format!("{index}"), IN_CREATE, 0);
        }
        assert_eq!(instance.state.lock().queue.len(), MAX_EVENTS + 1);
        assert_eq!(instance.remove_watch(wd), Ok(()));
        assert_eq!(instance.remove_watch(wd), Err(EINVAL));
    }
}
