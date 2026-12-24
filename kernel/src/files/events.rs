//! Event descriptors: eventfd, timerfd and epoll.

use super::*;

pub struct EventCounter {
    pub(super) value: SpinLock<u64>,
    pub(super) semaphore: bool,
}

impl EventCounter {
    pub(super) fn channel(&self) -> usize {
        &self.value as *const SpinLock<u64> as usize
    }
}

pub(super) const EPOLLIN: u32 = 0x001;
pub(super) const EPOLLPRI: u32 = 0x002;
pub(super) const EPOLLOUT: u32 = 0x004;
pub(super) const EPOLLERR: u32 = 0x008;
pub(super) const EPOLLHUP: u32 = 0x010;
pub(super) const EPOLLRDHUP: u32 = 0x2000;
pub(super) const EPOLLONESHOT: u32 = 1 << 30;
pub(super) const EPOLLET: u32 = 1 << 31;
pub(super) const EPOLL_EVENT_MASK: u32 =
    EPOLLIN | EPOLLPRI | EPOLLOUT | EPOLLERR | EPOLLHUP | EPOLLRDHUP | EPOLLONESHOT | EPOLLET;

struct EpollInterest {
    fd: i32,
    file: Weak<OpenFile>,
    events: u32,
    data: u64,
    last_ready: bool,
    last_epoch: u64,
    disabled: bool,
}

/// An epoll instance. Target files are weakly held: registrations do not keep
/// a closed pipe end or other descriptor alive.
pub struct Epoll {
    interests: SpinLock<Vec<EpollInterest>>,
}

/// A `timerfd` instance: an expiration on a clock timeline, an optional
/// interval and the expirations already due.
pub struct TimerFd {
    pub(super) clock: u64,
    expire_ns: SpinLock<Option<u64>>,
    interval_ns: SpinLock<u64>,
    expirations: SpinLock<u64>,
}

impl TimerFd {
    pub(super) fn channel(&self) -> usize {
        &self.expirations as *const SpinLock<u64> as usize
    }

    /// Expirations that became due, advancing the next deadline.
    pub(super) fn take_due(&self, now: u64) -> Option<u64> {
        {
            let mut expirations = self.expirations.lock();
            if *expirations != 0 {
                let count = *expirations;
                *expirations = 0;
                return Some(count);
            }
        }
        let mut expire = self.expire_ns.lock();
        let at = (*expire)?;
        if now < at {
            return None;
        }
        let interval = *self.interval_ns.lock();
        let ticks = match (now - at).checked_div(interval) {
            // One-shot timer: a single expiration, then disarmed.
            None => {
                *expire = None;
                1
            }
            Some(periods) => {
                let ticks = periods + 1;
                *expire = Some(at.saturating_add(ticks.saturating_mul(interval)));
                ticks
            }
        };
        Some(ticks)
    }

    pub(super) fn readable(&self, now: u64) -> bool {
        if *self.expirations.lock() != 0 {
            return true;
        }
        self.expire_ns.lock().is_some_and(|at| now >= at)
    }

    /// Milliseconds until the next expiration, if any.
    pub(super) fn wait_ms(&self, now: u64) -> Option<u64> {
        let at = (*self.expire_ns.lock())?;
        Some(at.saturating_sub(now).div_ceil(1_000_000))
    }
}

pub(super) fn timer_now_ns(clock: u64, uptime: u64) -> Option<u64> {
    match clock {
        // CLOCK_REALTIME needs the RTC; CLOCK_MONOTONIC and CLOCK_BOOTTIME are
        // both the boot clock here.
        0 => crate::rtc::now_ns(uptime),
        1 | 7 => Some(uptime),
        _ => None,
    }
}

/// Creates a Linux eventfd counter. `flags` contains only NONBLOCK/CLOEXEC;
/// the semaphore mode is supplied separately.
pub fn eventfd(process: &mut Process, initial: u32, flags: u32, semaphore: bool) -> i64 {
    result((|| {
        if flags & !(O_NONBLOCK | O_CLOEXEC) != 0 {
            return Err(EINVAL);
        }
        let file = Arc::new(OpenFile {
            owner: (process.cred.fsuid, process.cred.fsgid),
            ino: 0,
            device: None,
            pipe: None,
            pty: None,
            pty_master: false,
            duplex: None,
            unix: None,
            snapshot: None,
            socket: None,
            fb: None,
            eventfd: Some(Arc::new(EventCounter {
                value: SpinLock::new(initial as u64),
                semaphore,
            })),
            timerfd: None,
            epoll: None,
            inotify: None,
            netlink: None,
            directory: false,
            offset: SpinLock::new(0),
            flags: SpinLock::new(O_RDWR | (flags & O_NONBLOCK)),
        });
        process.files.lock().insert(file, flags & O_CLOEXEC != 0, 0)
    })())
}

/// Bytes of one `timespec` in user memory: 16 for 64-bit ABIs and for the
/// i386 `*_time64` syscalls, 8 for the classic i386 layout.
pub(super) fn timespec_size(user: &dyn UserSpace, force_64: bool) -> u64 {
    if user.word() == 8 || force_64 { 16 } else { 8 }
}

pub(crate) fn read_timespec_ns(
    user: &mut dyn UserSpace,
    address: u64,
    force_64: bool,
) -> Result<i64, i64> {
    if address == 0 {
        return Err(EFAULT);
    }
    let (seconds, nanoseconds) = if user.word() == 8 || force_64 {
        let mut raw = [0u8; 16];
        if !user.copy_from_user(address, &mut raw) {
            return Err(EFAULT);
        }
        (
            i64::from_le_bytes(raw[..8].try_into().unwrap()),
            i64::from_le_bytes(raw[8..16].try_into().unwrap()),
        )
    } else {
        let mut raw = [0u8; 8];
        if !user.copy_from_user(address, &mut raw) {
            return Err(EFAULT);
        }
        (
            i32::from_le_bytes(raw[..4].try_into().unwrap()) as i64,
            i32::from_le_bytes(raw[4..8].try_into().unwrap()) as i64,
        )
    };
    if seconds < 0 || !(0..1_000_000_000).contains(&nanoseconds) {
        return Err(EINVAL);
    }
    Ok(seconds
        .saturating_mul(1_000_000_000)
        .saturating_add(nanoseconds))
}

pub(crate) fn write_timespec_ns(
    user: &mut dyn UserSpace,
    address: u64,
    ns: u64,
    force_64: bool,
) -> bool {
    let seconds = ns / 1_000_000_000;
    let nanoseconds = ns % 1_000_000_000;
    let mut bytes = Vec::new();
    if user.word() == 8 || force_64 {
        bytes.extend_from_slice(&(seconds as i64).to_le_bytes());
        bytes.extend_from_slice(&(nanoseconds as i64).to_le_bytes());
    } else {
        if seconds > i32::MAX as u64 {
            return false;
        }
        bytes.extend_from_slice(&(seconds as i32).to_le_bytes());
        bytes.extend_from_slice(&(nanoseconds as i32).to_le_bytes());
    }
    user.copy_to_user(address, &bytes)
}

pub(super) fn timer_of(process: &Process, fd: u64) -> Result<Arc<TimerFd>, i64> {
    process.files.lock().get(fd)?.timerfd.clone().ok_or(EINVAL)
}

/// `timerfd_settime`: the new itimerspec is (interval, value), in that order.
pub fn timerfd_settime(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fd: u64,
    flags: u64,
    new_address: u64,
    old_address: u64,
    force_64: bool,
) -> i64 {
    result((|| {
        const ABSTIME: u64 = 1;
        const CANCEL_ON_SET: u64 = 2;
        if flags & !(ABSTIME | CANCEL_ON_SET) != 0 {
            return Err(EINVAL);
        }
        let timer = timer_of(process, fd)?;
        let stride = timespec_size(user, force_64);
        let interval = read_timespec_ns(user, new_address, force_64)?;
        let value = read_timespec_ns(user, new_address + stride, force_64)?;
        let now = timer_now_ns(timer.clock, user.uptime_ns()).ok_or(EINVAL)?;
        let old_interval = *timer.interval_ns.lock();
        let old_remaining = timer
            .expire_ns
            .lock()
            .map_or(0, |at| at.saturating_sub(now));
        *timer.expire_ns.lock() = if value == 0 {
            None
        } else if flags & ABSTIME != 0 {
            Some(value as u64)
        } else {
            Some(now.saturating_add(value as u64))
        };
        *timer.interval_ns.lock() = interval as u64;
        *timer.expirations.lock() = 0;
        if old_address != 0
            && (!write_timespec_ns(user, old_address, old_interval, force_64)
                || !write_timespec_ns(user, old_address + stride, old_remaining, force_64))
        {
            return Err(EFAULT);
        }
        sched::wake(timer.channel());
        wake_poll();
        Ok(0)
    })())
}

/// `timerfd_gettime`: current interval and time remaining.
pub fn timerfd_gettime(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fd: u64,
    address: u64,
    force_64: bool,
) -> i64 {
    result((|| {
        let timer = timer_of(process, fd)?;
        let now = timer_now_ns(timer.clock, user.uptime_ns()).ok_or(EINVAL)?;
        let interval = *timer.interval_ns.lock();
        let remaining = timer
            .expire_ns
            .lock()
            .map_or(0, |at| at.saturating_sub(now));
        let stride = timespec_size(user, force_64);
        if !write_timespec_ns(user, address, interval, force_64)
            || !write_timespec_ns(user, address + stride, remaining, force_64)
        {
            return Err(EFAULT);
        }
        Ok(0)
    })())
}

/// Creates a `timerfd`. Supported clocks: `CLOCK_REALTIME`, `CLOCK_MONOTONIC`
/// and `CLOCK_BOOTTIME`; flags: `TFD_NONBLOCK`/`TFD_CLOEXEC`.
pub fn timerfd_create(process: &mut Process, clock: u64, flags: u64) -> i64 {
    result((|| {
        if flags & !((O_CLOEXEC | O_NONBLOCK) as u64) != 0 {
            return Err(EINVAL);
        }
        if clock != 0 && clock != 1 && clock != 7 {
            return Err(EINVAL);
        }
        let file = Arc::new(OpenFile {
            owner: (process.cred.fsuid, process.cred.fsgid),
            ino: 0,
            device: None,
            pipe: None,
            pty: None,
            pty_master: false,
            duplex: None,
            unix: None,
            snapshot: None,
            socket: None,
            fb: None,
            eventfd: None,
            timerfd: Some(Arc::new(TimerFd {
                clock,
                expire_ns: SpinLock::new(None),
                interval_ns: SpinLock::new(0),
                expirations: SpinLock::new(0),
            })),
            epoll: None,
            inotify: None,
            netlink: None,
            directory: false,
            offset: SpinLock::new(0),
            flags: SpinLock::new(O_RDWR | (flags & O_NONBLOCK as u64) as u32),
        });
        process
            .files
            .lock()
            .insert(file, flags & O_CLOEXEC as u64 != 0, 0)
    })())
}

/// Creates an epoll instance. Linux currently defines only EPOLL_CLOEXEC.
pub fn epoll_create1(process: &mut Process, flags: u64) -> i64 {
    result((|| {
        if flags & !(O_CLOEXEC as u64) != 0 {
            return Err(EINVAL);
        }
        let file = Arc::new(OpenFile {
            owner: (process.cred.fsuid, process.cred.fsgid),
            ino: 0,
            device: None,
            pipe: None,
            pty: None,
            pty_master: false,
            duplex: None,
            unix: None,
            snapshot: None,
            socket: None,
            fb: None,
            eventfd: None,
            timerfd: None,
            epoll: Some(Arc::new(Epoll {
                interests: SpinLock::new(Vec::new()),
            })),
            inotify: None,
            netlink: None,
            directory: false,
            offset: SpinLock::new(0),
            flags: SpinLock::new(O_RDWR),
        });
        process
            .files
            .lock()
            .insert(file, flags & O_CLOEXEC as u64 != 0, 0)
    })())
}

/// Adds, modifies or removes an epoll interest.
pub fn epoll_ctl(
    process: &mut Process,
    user: &mut dyn UserSpace,
    epfd: u64,
    operation: u64,
    fd: u64,
    event_address: u64,
) -> i64 {
    result((|| {
        const EPOLL_CTL_ADD: u64 = 1;
        const EPOLL_CTL_DEL: u64 = 2;
        const EPOLL_CTL_MOD: u64 = 3;

        if !matches!(operation, EPOLL_CTL_ADD | EPOLL_CTL_DEL | EPOLL_CTL_MOD) {
            return Err(EINVAL);
        }
        if epfd > i32::MAX as u64 || fd > i32::MAX as u64 {
            return Err(EBADF);
        }
        let epoll_file = process.files.lock().get(epfd)?;
        let epoll = epoll_file.epoll.as_ref().ok_or(EINVAL)?.clone();
        if epfd == fd {
            return Err(EINVAL);
        }
        let target = process.files.lock().get(fd)?;
        // Nested epoll graphs are deliberately not supported in this first
        // implementation; rejecting them prevents cycles in readiness walks.
        if target.epoll.is_some() {
            return Err(ELOOP);
        }

        let (events, data) = if operation == EPOLL_CTL_DEL {
            (0, 0)
        } else {
            let mut raw = [0u8; 12];
            if !user.copy_from_user(event_address, &mut raw) {
                return Err(EFAULT);
            }
            let events = u32::from_le_bytes(raw[..4].try_into().unwrap());
            if events & !EPOLL_EVENT_MASK != 0 {
                return Err(EINVAL);
            }
            (events, u64::from_le_bytes(raw[4..12].try_into().unwrap()))
        };

        let mut interests = epoll.interests.lock();
        let index = interests.iter().position(|interest| {
            interest.fd == fd as i32
                && interest
                    .file
                    .upgrade()
                    .is_some_and(|registered| Arc::ptr_eq(&registered, &target))
        });
        match operation {
            EPOLL_CTL_ADD => {
                if index.is_some() {
                    return Err(EEXIST);
                }
                interests.push(EpollInterest {
                    fd: fd as i32,
                    file: Arc::downgrade(&target),
                    events,
                    data,
                    last_ready: false,
                    last_epoch: poll_epoch(),
                    disabled: false,
                });
            }
            EPOLL_CTL_DEL => {
                let Some(index) = index else {
                    return Err(ENOENT);
                };
                interests.remove(index);
            }
            EPOLL_CTL_MOD => {
                let Some(index) = index else {
                    return Err(ENOENT);
                };
                let interest = &mut interests[index];
                interest.events = events;
                interest.data = data;
                interest.last_ready = false;
                interest.last_epoch = poll_epoch();
                interest.disabled = false;
            }
            _ => return Err(EINVAL),
        }
        wake_poll();
        Ok(0)
    })())
}

pub(super) fn epoll_event_mask(revents: u16, requested: u32) -> u32 {
    let mut events = (revents as u32) & (requested & (EPOLLIN | EPOLLPRI | EPOLLOUT));
    // Linux reports ERR/HUP even when the caller did not request them.
    events |= (revents as u32) & (EPOLLERR | EPOLLHUP);
    if revents & POLLHUP != 0 && requested & EPOLLRDHUP != 0 {
        events |= EPOLLRDHUP;
    }
    events
}

pub(super) fn epoll_ready_events(epoll: &Epoll, maximum: usize) -> Vec<[u8; 12]> {
    let mut output = Vec::with_capacity(maximum);
    let mut interests = epoll.interests.lock();
    interests.retain(|interest| interest.file.strong_count() != 0);
    for interest in interests.iter_mut() {
        let Some(file) = interest.file.upgrade() else {
            continue;
        };
        let revents = file_poll_events(Some(&file), u16::MAX);
        let events = epoll_event_mask(revents, interest.events);
        let ready = events != 0;
        let epoch = poll_epoch();
        if !ready {
            interest.last_ready = false;
            interest.last_epoch = epoch;
            continue;
        }
        let edge_triggered = interest.events & EPOLLET != 0;
        // POLL_EPOCH is global, so an unrelated descriptor may cause a
        // harmless spurious edge. This avoids losing a real false->true
        // transition that occurs between two epoll_wait calls.
        let new_edge = !interest.last_ready || interest.last_epoch != epoch;
        if interest.disabled || (edge_triggered && !new_edge) {
            continue;
        }
        if output.len() >= maximum {
            // Do not consume an edge when the caller's result array is full.
            continue;
        }
        let mut raw = [0u8; 12];
        raw[..4].copy_from_slice(&events.to_le_bytes());
        raw[4..12].copy_from_slice(&interest.data.to_le_bytes());
        output.push(raw);
        interest.last_ready = true;
        interest.last_epoch = epoch;
        if interest.events & EPOLLONESHOT != 0 {
            interest.disabled = true;
        }
    }
    output
}

pub(super) fn epoll_has_ready(epoll: &Epoll) -> bool {
    let interests = epoll.interests.lock();
    interests.iter().any(|interest| {
        if interest.disabled {
            return false;
        }
        interest.file.upgrade().is_some_and(|file| {
            let revents = file_poll_events(Some(&file), u16::MAX);
            let ready = epoll_event_mask(revents, interest.events) != 0;
            let new_edge = !interest.last_ready || interest.last_epoch != poll_epoch();
            ready && (interest.events & EPOLLET == 0 || new_edge)
        })
    })
}

/// Waits for ready interests. A negative timeout waits indefinitely; zero polls.
pub fn epoll_wait(
    process: &mut Process,
    user: &mut dyn UserSpace,
    epfd: u64,
    events_address: u64,
    maximum: u64,
    timeout_ms: i64,
) -> i64 {
    if epfd > i32::MAX as u64 || maximum == 0 || maximum > MAX_FILES as u64 || timeout_ms < -1 {
        return -EINVAL;
    }
    let Some(output_length) = maximum.checked_mul(12) else {
        return -EINVAL;
    };
    if events_address.checked_add(output_length).is_none() {
        return -EFAULT;
    }
    let epoll_file = match process.files.lock().get(epfd) {
        Ok(file) => file,
        Err(error) => return -error,
    };
    let Some(epoll) = epoll_file.epoll.as_ref().cloned() else {
        return -EINVAL;
    };
    let timeout = if timeout_ms < 0 {
        None
    } else {
        Some(timeout_ms as u64)
    };
    let deadline_ns = timeout.map(|ms| {
        user.uptime_ns()
            .saturating_add(ms.saturating_mul(1_000_000))
    });

    loop {
        let epoch = poll_epoch();
        let events = epoll_ready_events(&epoll, maximum as usize);
        if !events.is_empty() {
            for (index, event) in events.iter().enumerate() {
                if !user.copy_to_user(events_address + (index * 12) as u64, event) {
                    return -EFAULT;
                }
            }
            return events.len() as i64;
        }
        if timeout == Some(0) || !sched::is_initialized() {
            return 0;
        }
        let remaining_ms = match deadline_ns {
            None => None,
            Some(deadline) => {
                let now = user.uptime_ns();
                if now >= deadline {
                    return 0;
                }
                Some((deadline - now).div_ceil(1_000_000).max(1))
            }
        };
        if user.signal_pending() {
            return -EINTR;
        }
        let _ = sched::wait_until_timeout(poll_channel(), remaining_ms, || {
            poll_epoch() != epoch || user.signal_pending()
        });
    }
}

/// `inotify_init1`.
pub fn inotify_init(process: &mut Process, flags: u64) -> i64 {
    result((|| {
        let flags = flags as u32;
        if flags & !(O_NONBLOCK | O_CLOEXEC) != 0 {
            return Err(EINVAL);
        }
        let file = Arc::new(OpenFile {
            owner: (process.cred.fsuid, process.cred.fsgid),
            ino: 0,
            device: None,
            pipe: None,
            pty: None,
            pty_master: false,
            duplex: None,
            unix: None,
            snapshot: None,
            socket: None,
            fb: None,
            eventfd: None,
            timerfd: None,
            epoll: None,
            inotify: Some(crate::inotify::Inotify::new()),
            netlink: None,
            directory: false,
            offset: SpinLock::new(0),
            flags: SpinLock::new(flags & O_NONBLOCK),
        });
        process.files.lock().insert(file, flags & O_CLOEXEC != 0, 0)
    })())
}

fn inotify_of(process: &Process, fd: u64) -> Result<Arc<crate::inotify::Inotify>, i64> {
    let file = process.files.lock().get(fd)?;
    file.inotify.clone().ok_or(EINVAL)
}

pub fn inotify_add_watch(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fd: u64,
    path: u64,
    mask: u64,
) -> i64 {
    use crate::inotify::{ALL_EVENTS, IN_DONT_FOLLOW, IN_ONLYDIR};
    result((|| {
        let watcher = inotify_of(process, fd)?;
        let mask = mask as u32;
        if mask & ALL_EVENTS == 0 {
            return Err(EINVAL);
        }
        let path = read_path(user, path)?;
        let start = cwd(process);
        let ino = with_fs(&process.cred, |fs| {
            let ino = fs.lookup(start, &path, mask & IN_DONT_FOLLOW == 0)?;
            if mask & IN_ONLYDIR != 0 && !fs.is_directory(ino) {
                return Err(ENOTDIR);
            }
            fs.access(ino, crate::cred::R)?;
            Ok(ino)
        })?;
        watcher.add_watch(ino, mask).map(i64::from)
    })())
}

pub fn inotify_rm_watch(process: &mut Process, fd: u64, wd: u64) -> i64 {
    result((|| {
        inotify_of(process, fd)?.remove_watch(wd as i32).map(|()| 0)
    })())
}
