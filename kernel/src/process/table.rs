//! The process table: per-process state, wait events and resource usage.

use super::*;
use crate::cred::Cred;
use alloc::sync::Arc;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ProcState {
    Running,
    Stopped {
        signal: u32,
        reported: bool,
    },
    Zombie {
        exit_code: i32,
        wait_status: i32,
        rusage: RUsage,
    },
}

/// Resource usage captured when a process exits. Scheduler accounting is
/// tick based; ticks are currently charged to user CPU (system time is not
/// split out by the architecture timer yet).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct RUsage {
    pub(super) user_ticks: u64,
    pub(super) system_ticks: u64,
    /// Peak resident set in KiB, and page faults charged while running.
    pub(super) max_rss_kb: u64,
    pub(super) minflt: u64,
    pub(super) majflt: u64,
}

/// Internal wait option: `waitid` without `WEXITED` ignores dead children.
pub(super) const SKIP_EXITED: u64 = 1 << 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WaitEvent {
    Exited {
        pid: u32,
        status: i32,
        tid: ThreadId,
        rusage: RUsage,
    },
    Stopped {
        pid: u32,
        signal: u32,
    },
    Continued {
        pid: u32,
    },
}

impl WaitEvent {
    pub(super) fn pid(self) -> u32 {
        match self {
            Self::Exited { pid, .. } | Self::Stopped { pid, .. } | Self::Continued { pid } => pid,
        }
    }

    pub(super) fn status(self) -> i32 {
        match self {
            Self::Exited { status, .. } => status,
            Self::Stopped { signal, .. } => ((signal as i32) << 8) | 0x7f,
            Self::Continued { .. } => 0xffff,
        }
    }

    /// `si_code` and `si_status` of the event, as `waitid` reports them.
    pub(super) fn child_info(self) -> (i32, i32) {
        match self {
            Self::Exited { status, .. } if status & 0x7f == 0 => (1, status >> 8 & 0xff),
            Self::Exited { status, .. } if status & 0x80 != 0 => (3, status & 0x7f),
            Self::Exited { status, .. } => (2, status & 0x7f),
            Self::Stopped { signal, .. } => (5, signal as i32),
            Self::Continued { .. } => (6, 18),
        }
    }
}

pub(super) struct ProcEntry {
    cred: Arc<Cred>,
    pid: u32,
    /// Thread group ID; `pid == tgid` marks the group leader, which is the
    /// only waitable entry and the target of `kill(pid)`.
    tgid: u32,
    ppid: u32,
    pgid: u32,
    sid: u32,
    thread_id: ThreadId,
    pub(super) state: ProcState,
    auto_reap: bool,
    /// A parent may move a child into a process group only before the child execs.
    execed: bool,
    /// A vfork parent may resume only after the child execs or exits.
    vfork_done: bool,
    pending_signals: u64,
    /// `siginfo` for each pending signal bit (sender and code).
    pending_info: [linux::SignalInfo; 64],
    continued: bool,
    exe: alloc::string::String,
    /// Arguments, NUL-terminated as in `/proc/<pid>/cmdline`.
    cmdline: alloc::string::String,
    /// (user, system) ticks of exited threads and of waited-for children.
    dead: (u64, u64),
    children: (u64, u64),
}

pub(super) struct ProcTable {
    pub(super) entries: Vec<ProcEntry>,
}

impl ProcTable {
    pub(super) const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub(super) fn register(
        &mut self,
        pid: u32,
        ppid: u32,
        pgid: u32,
        sid: u32,
        thread_id: ThreadId,
        execed: bool,
        vfork_done: bool,
    ) {
        // A forked child runs its parent's image until it calls `execve`.
        let (exe, cmdline) = self
            .entries
            .iter()
            .find(|entry| entry.pid == ppid)
            .map(|entry| (entry.exe.clone(), entry.cmdline.clone()))
            .unwrap_or_default();
        let cred = self.cred_of(ppid);
        self.entries.push(ProcEntry {
            cred,
            pid,
            tgid: pid,
            ppid,
            pgid,
            sid,
            thread_id,
            state: ProcState::Running,
            auto_reap: false,
            execed,
            vfork_done,
            pending_signals: 0,
            pending_info: [linux::SignalInfo::default(); 64],
            continued: false,
            exe,
            cmdline,
            dead: (0, 0),
            children: (0, 0),
        });
    }

    /// Registers a non-leader thread of an existing group. Threads share the
    /// group's parent, process group and session, are never waitable and do
    /// not appear as children.
    pub(super) fn register_thread(
        &mut self,
        pid: u32,
        tgid: u32,
        ppid: u32,
        pgid: u32,
        sid: u32,
        thread_id: ThreadId,
    ) {
        let cred = self.cred_of(tgid);
        self.entries.push(ProcEntry {
            cred,
            pid,
            tgid,
            ppid,
            pgid,
            sid,
            thread_id,
            state: ProcState::Running,
            auto_reap: false,
            execed: true,
            vfork_done: true,
            pending_signals: 0,
            pending_info: [linux::SignalInfo::default(); 64],
            continued: false,
            exe: Default::default(),
            cmdline: Default::default(),
            dead: (0, 0),
            children: (0, 0),
        });
    }

    #[cfg(test)]
    pub(super) fn tgid_of(&self, pid: u32) -> Option<u32> {
        self.entries
            .iter()
            .find(|entry| entry.pid == pid)
            .map(|entry| entry.tgid)
    }

    /// Removes a thread that called `exit`. Returns true when it was the group
    /// leader (whose zombie entry must be kept for `wait4`).
    pub(super) fn exit_thread(&mut self, pid: u32) -> bool {
        let Some(index) = self.entries.iter().position(|entry| entry.pid == pid) else {
            return false;
        };
        let entry = self.entries.remove(index);
        entry.pid == entry.tgid
    }

    /// A thread still running although its entry says it exited: the leader,
    /// after `exit_group` from another thread recorded the group's status (the
    /// parent may even have reaped it already). It must die.
    fn outlived_exit(&self, pid: u32) -> bool {
        !self
            .entries
            .iter()
            .any(|entry| entry.pid == pid && !matches!(entry.state, ProcState::Zombie { .. }))
    }

    /// Queues SIGKILL to every live thread of `tgid`, as `exit_group` and a
    /// fatal signal do. Returns their scheduler thread IDs to wake.
    pub(super) fn terminate_group(&mut self, tgid: u32, sender_pid: u32) -> Vec<ThreadId> {
        let info = linux::SignalInfo {
            signal: 9,
            code: -6, // SI_TKILL
            pid: sender_pid,
            uid: 0,
        };
        let mut tids = Vec::new();
        for entry in &mut self.entries {
            if entry.tgid != tgid || !matches!(entry.state, ProcState::Running) {
                continue;
            }
            entry.pending_signals |= 1u64 << (9 - 1);
            entry.pending_info[8] = info;
            tids.push(entry.thread_id);
        }
        tids
    }

    /// Queues a signal at one specific thread (`tkill`/`tgkill`).
    pub(super) fn signal_thread(
        &mut self,
        tid: u32,
        tgid: Option<u32>,
        signal: u32,
        info: linux::SignalInfo,
    ) -> Result<ThreadId, i64> {
        if !(1..=64).contains(&signal) {
            return Err(EINVAL);
        }
        let sender = info.pid;
        let caller = self.cred_of(sender);
        let caller_tgid = self
            .entries
            .iter()
            .find(|entry| entry.pid == sender)
            .map(|entry| entry.tgid);
        let Some(entry) = self.entries.iter_mut().find(|entry| {
            entry.pid == tid
                && matches!(entry.state, ProcState::Running)
                && tgid.is_none_or(|group| entry.tgid == group)
        }) else {
            return Err(ESRCH);
        };
        if caller_tgid != Some(entry.tgid) && !caller.may_signal(entry.cred.ruid, entry.cred.suid) {
            return Err(EPERM);
        }
        entry.pending_signals |= 1u64 << (signal - 1);
        entry.pending_info[signal as usize - 1] = linux::SignalInfo {
            uid: caller.ruid,
            ..info
        };
        Ok(entry.thread_id)
    }

    pub(super) fn set_thread_id(&mut self, pid: u32, thread_id: ThreadId) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.pid == pid) {
            entry.thread_id = thread_id;
        }
    }

    pub(super) fn ids(&self, pid: u32) -> (u32, u32, u32) {
        self.entries
            .iter()
            .find(|e| e.pid == pid)
            .map_or((0, pid, pid), |e| (e.ppid, e.pgid, e.sid))
    }

    fn resolve_pid(caller_pid: u32, pid: i32) -> Result<u32, i64> {
        if pid < 0 {
            Err(EINVAL)
        } else if pid == 0 {
            Ok(caller_pid)
        } else {
            Ok(pid as u32)
        }
    }

    pub(super) fn getpgid(&self, caller_pid: u32, pid: i32) -> Result<u32, i64> {
        let pid = Self::resolve_pid(caller_pid, pid)?;
        let caller_sid = self
            .entries
            .iter()
            .find(|entry| entry.pid == caller_pid)
            .map(|entry| entry.sid)
            .ok_or(ESRCH)?;
        let target = self
            .entries
            .iter()
            .find(|entry| entry.pid == pid)
            .ok_or(ESRCH)?;
        if target.sid != caller_sid {
            return Err(EPERM);
        }
        Ok(target.pgid)
    }

    pub(super) fn getsid(&self, caller_pid: u32, pid: i32) -> Result<u32, i64> {
        let pid = Self::resolve_pid(caller_pid, pid)?;
        let caller_sid = self
            .entries
            .iter()
            .find(|entry| entry.pid == caller_pid)
            .map(|entry| entry.sid)
            .ok_or(ESRCH)?;
        let target = self
            .entries
            .iter()
            .find(|entry| entry.pid == pid)
            .ok_or(ESRCH)?;
        if target.sid != caller_sid {
            return Err(EPERM);
        }
        Ok(target.sid)
    }

    /// Implements the process/session restrictions from setpgid(2).
    pub(super) fn setpgid(
        &mut self,
        caller_pid: u32,
        target: i32,
        requested_group: i32,
    ) -> Result<(), i64> {
        if requested_group < 0 {
            return Err(EINVAL);
        }
        let target_pid = Self::resolve_pid(caller_pid, target)?;
        let caller = self
            .entries
            .iter()
            .find(|entry| entry.pid == caller_pid)
            .ok_or(ESRCH)?;
        let caller_sid = caller.sid;
        let target_index = self
            .entries
            .iter()
            .position(|entry| entry.pid == target_pid)
            .ok_or(ESRCH)?;
        let target_entry = &self.entries[target_index];
        if !matches!(target_entry.state, ProcState::Running) {
            return Err(ESRCH);
        }
        if target_pid != caller_pid && target_entry.ppid != caller_pid {
            return Err(ESRCH);
        }
        if target_pid != caller_pid && target_entry.execed {
            return Err(EACCES);
        }
        if target_entry.sid != caller_sid || target_entry.sid == target_pid {
            return Err(EPERM);
        }

        let pgid = if requested_group == 0 {
            target_pid
        } else {
            requested_group as u32
        };
        if pgid != target_pid
            && !self
                .entries
                .iter()
                .any(|entry| entry.sid == caller_sid && entry.pgid == pgid)
        {
            return Err(EPERM);
        }
        self.entries[target_index].pgid = pgid;
        Ok(())
    }

    /// Creates a new session and process group, as `setsid(2)` does.
    pub(super) fn setsid(&mut self, pid: u32) -> Result<u32, i64> {
        let index = self
            .entries
            .iter()
            .position(|entry| entry.pid == pid && matches!(entry.state, ProcState::Running))
            .ok_or(ESRCH)?;
        if self.entries[index].pgid == pid {
            return Err(EPERM);
        }
        self.entries[index].pgid = pid;
        self.entries[index].sid = pid;
        Ok(pid)
    }

    pub(super) fn signal_targets(
        &mut self,
        caller_pid: u32,
        target: i32,
        signal: u32,
        info: linux::SignalInfo,
    ) -> Result<Vec<ThreadId>, i64> {
        if signal > 64 {
            return Err(EINVAL);
        }
        if signal == 0 && target == 0 {
            let (_, pgid, _) = self.ids(caller_pid);
            let tids = self
                .entries
                .iter()
                .filter(|entry| entry.pgid == pgid && matches!(entry.state, ProcState::Running))
                .map(|entry| entry.thread_id)
                .collect::<Vec<_>>();
            return if tids.is_empty() {
                Err(ESRCH)
            } else {
                Ok(tids)
            };
        }
        let caller_pgid = self
            .entries
            .iter()
            .find(|entry| entry.pid == caller_pid && matches!(entry.state, ProcState::Running))
            .map(|entry| entry.pgid)
            .ok_or(ESRCH)?;
        // Process-directed signals go to the group leader; its threads share
        // pending signals when they deliver them. Threads are not separate
        // `kill` targets.
        let caller = self.cred_of(caller_pid);
        let (_, _, caller_sid) = self.ids(caller_pid);
        let caller_tgid = self
            .entries
            .iter()
            .find(|entry| entry.pid == caller_pid)
            .map(|entry| entry.tgid);
        let info = linux::SignalInfo {
            uid: caller.ruid,
            ..info
        };
        let mut refused = false;
        let matches_target = |entry: &ProcEntry| match target {
            p if p > 0 => entry.pid == entry.tgid && entry.tgid == p as u32,
            0 => entry.pid == entry.tgid && entry.pgid == caller_pgid,
            -1 => entry.pid == entry.tgid && entry.pid != caller_pid && entry.pid != 1,
            p => entry.pid == entry.tgid && entry.pgid == (-(p as i64)) as u32,
        };
        let mut tids = Vec::new();
        for entry in &mut self.entries {
            if matches!(entry.state, ProcState::Zombie { .. }) || !matches_target(entry) {
                continue;
            }
            // SIGCONT may cross users inside one session.
            if caller_tgid != Some(entry.tgid)
                && !caller.may_signal(entry.cred.ruid, entry.cred.suid)
                && !(signal == 18 && entry.sid == caller_sid)
            {
                refused = true;
                continue;
            }
            if signal == 18 {
                // SIGCONT resumes a stopped process even if SIGCONT itself is
                // blocked or ignored. It also discards pending stop signals.
                if matches!(entry.state, ProcState::Stopped { .. }) {
                    entry.state = ProcState::Running;
                    entry.continued = true;
                    entry.pending_signals &=
                        !((1u64 << 18) | (1u64 << 19) | (1u64 << 20) | (1u64 << 21));
                }
                entry.pending_signals |= 1u64 << 17;
                entry.pending_info[17] = linux::SignalInfo { signal: 18, ..info };
                tids.push(entry.thread_id);
            } else {
                // A stopped process keeps the signal pending until SIGCONT.
                if signal != 0 {
                    if signal == 9 {
                        entry.state = ProcState::Running;
                    }
                    entry.pending_signals |= 1u64 << (signal - 1);
                    entry.pending_info[signal as usize - 1] = linux::SignalInfo { signal, ..info };
                    // A pending stop signal supersedes a not-yet-delivered CONT.
                    if matches!(signal, 19..=22) {
                        entry.pending_signals &= !(1u64 << 17);
                    }
                }
                tids.push(entry.thread_id);
            }
        }
        if tids.is_empty() {
            Err(if refused { EPERM } else { ESRCH })
        } else {
            Ok(tids)
        }
    }

    /// The session of a process group that still has a live member.
    pub(super) fn group_session(&self, pgid: u32) -> Option<u32> {
        self.entries
            .iter()
            .find(|entry| entry.pgid == pgid && !matches!(entry.state, ProcState::Zombie { .. }))
            .map(|entry| entry.sid)
    }

    pub(super) fn foreground_group_allowed(&self, caller_pid: u32, pgid: u32) -> Result<(), i64> {
        if pgid == 0 {
            return Err(EINVAL);
        }
        let caller_sid = self
            .entries
            .iter()
            .find(|entry| entry.pid == caller_pid && matches!(entry.state, ProcState::Running))
            .map(|entry| entry.sid)
            .ok_or(ESRCH)?;
        if self.entries.iter().any(|entry| {
            entry.pgid == pgid
                && entry.sid == caller_sid
                && !matches!(entry.state, ProcState::Zombie { .. })
        }) {
            Ok(())
        } else {
            Err(EPERM)
        }
    }

    pub(super) fn signal_group(
        &mut self,
        pgid: u32,
        signal: u32,
        info: linux::SignalInfo,
    ) -> Result<Vec<ThreadId>, i64> {
        if !(1..=64).contains(&signal) {
            return Err(EINVAL);
        }
        let mut tids = Vec::new();
        for entry in &mut self.entries {
            if entry.pgid != pgid
                || entry.pid != entry.tgid
                || matches!(entry.state, ProcState::Zombie { .. })
            {
                continue;
            }
            if signal == 18 {
                if matches!(entry.state, ProcState::Stopped { .. }) {
                    entry.state = ProcState::Running;
                    entry.continued = true;
                    entry.pending_signals &=
                        !((1u64 << 18) | (1u64 << 19) | (1u64 << 20) | (1u64 << 21));
                }
                entry.pending_signals |= 1u64 << 17;
                entry.pending_info[17] = linux::SignalInfo { signal: 18, ..info };
                tids.push(entry.thread_id);
            } else {
                // A stopped process keeps the signal pending until SIGCONT.
                if signal == 9 {
                    entry.state = ProcState::Running;
                }
                entry.pending_signals |= 1u64 << (signal - 1);
                entry.pending_info[signal as usize - 1] = linux::SignalInfo { signal, ..info };
                if matches!(signal, 19..=22) {
                    entry.pending_signals &= !(1u64 << 17);
                }
                tids.push(entry.thread_id);
            }
        }
        if tids.is_empty() {
            Err(ESRCH)
        } else {
            Ok(tids)
        }
    }

    pub(super) fn take_unblocked_signals(
        &mut self,
        pid: u32,
        blocked: u64,
    ) -> Vec<(u32, linux::SignalInfo)> {
        if self.outlived_exit(pid) {
            let kill = linux::SignalInfo {
                signal: 9,
                code: -6, // SI_TKILL
                pid,
                uid: 0,
            };
            return alloc::vec![(9, kill)];
        }
        let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.pid == pid && matches!(entry.state, ProcState::Running))
        else {
            return Vec::new();
        };
        const UNBLOCKABLE: u64 = (1 << (9 - 1)) | (1 << (19 - 1));
        let ready = entry.pending_signals & (!blocked | UNBLOCKABLE);
        entry.pending_signals &= !ready;
        let mut pending = Vec::new();
        for signal in 1..=64u32 {
            if ready & (1u64 << (signal - 1)) != 0 {
                pending.push((signal, entry.pending_info[signal as usize - 1]));
            }
        }
        pending
    }

    pub(super) fn has_unblocked_signals(&self, pid: u32, blocked: u64, ignored: u64) -> bool {
        const UNBLOCKABLE: u64 = (1 << (9 - 1)) | (1 << (19 - 1));
        if self.outlived_exit(pid) {
            return true;
        }
        self.entries
            .iter()
            .find(|entry| entry.pid == pid && matches!(entry.state, ProcState::Running))
            .is_some_and(|entry| entry.pending_signals & (!blocked | UNBLOCKABLE) & !ignored != 0)
    }

    pub(super) fn stop(&mut self, pid: u32, signal: u32) -> bool {
        let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.pid == pid && matches!(entry.state, ProcState::Running))
        else {
            return false;
        };
        entry.state = ProcState::Stopped {
            signal,
            reported: false,
        };
        entry.continued = false;
        true
    }

    pub(super) fn is_stopped(&self, pid: u32) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.pid == pid && matches!(entry.state, ProcState::Stopped { .. }))
    }

    pub(super) fn find_wait_event(
        &self,
        ppid: u32,
        pgid: u32,
        target: i32,
        options: u64,
    ) -> Result<Option<WaitEvent>, i64> {
        const WUNTRACED: u64 = 2;
        const WCONTINUED: u64 = 8;
        let mut any_child = false;
        for entry in &self.entries {
            if !Self::matches(entry, ppid, pgid, target) {
                continue;
            }
            any_child = true;
            match entry.state {
                ProcState::Zombie {
                    wait_status,
                    rusage,
                    ..
                } if options & SKIP_EXITED == 0 => {
                    return Ok(Some(WaitEvent::Exited {
                        pid: entry.pid,
                        status: wait_status,
                        tid: entry.thread_id,
                        rusage,
                    }));
                }
                ProcState::Stopped { signal, reported }
                    if options & WUNTRACED != 0 && !reported =>
                {
                    return Ok(Some(WaitEvent::Stopped {
                        pid: entry.pid,
                        signal,
                    }));
                }
                ProcState::Running if options & WCONTINUED != 0 && entry.continued => {
                    return Ok(Some(WaitEvent::Continued { pid: entry.pid }));
                }
                _ => {}
            }
        }
        if any_child { Ok(None) } else { Err(ECHILD) }
    }

    pub(super) fn has_wait_event(&self, ppid: u32, pgid: u32, target: i32, options: u64) -> bool {
        matches!(
            self.find_wait_event(ppid, pgid, target, options),
            Ok(Some(_)) | Err(_)
        )
    }

    /// Commits a wait event only after the parent has received its status.
    /// Returns a thread ID only for exited children, which must then be joined.
    pub(super) fn consume_wait_event(&mut self, ppid: u32, event: WaitEvent) -> Option<ThreadId> {
        match event {
            WaitEvent::Exited { pid, rusage, .. } => {
                let inherited = self.info(pid).map_or((0, 0), |child| child.children);
                let tid = self.reap(ppid, pid)?;
                if let Some(parent) = self.entries.iter_mut().find(|entry| entry.pid == ppid) {
                    parent.children.0 += rusage.user_ticks + inherited.0;
                    parent.children.1 += rusage.system_ticks + inherited.1;
                }
                Some(tid)
            }
            WaitEvent::Stopped { pid, .. } => {
                let entry = self.entries.iter_mut().find(|entry| entry.pid == pid)?;
                match &mut entry.state {
                    ProcState::Stopped { reported, .. } => {
                        *reported = true;
                        Some(0)
                    }
                    _ => None,
                }
            }
            WaitEvent::Continued { pid } => {
                let entry = self.entries.iter_mut().find(|entry| entry.pid == pid)?;
                if entry.continued {
                    entry.continued = false;
                    Some(0)
                } else {
                    None
                }
            }
        }
    }

    pub(super) fn mark_exec(&mut self, pid: u32) {
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.pid == pid) {
            entry.execed = true;
            entry.vfork_done = true;
        }
    }

    pub(super) fn vfork_done(&self, pid: u32) -> bool {
        self.entries
            .iter()
            .find(|entry| entry.pid == pid)
            .is_none_or(|entry| entry.vfork_done)
    }

    pub(super) fn leaders(&self) -> Vec<u32> {
        self.entries
            .iter()
            .filter(|entry| entry.pid == entry.tgid)
            .map(|entry| entry.pid)
            .collect()
    }

    pub(super) fn set_image(&mut self, pid: u32, exe: &str, args: &[&str]) {
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.pid == pid) {
            entry.exe = exe.into();
            entry.cmdline = args.iter().flat_map(|arg| [*arg, "\0"]).collect();
        }
    }

    pub(super) fn add_dead_time(&mut self, tgid: u32, user: u64, system: u64) {
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.pid == tgid) {
            entry.dead.0 += user;
            entry.dead.1 += system;
        }
    }

    pub(super) fn set_cred(&mut self, pid: u32, cred: &Arc<Cred>) {
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.pid == pid) {
            entry.cred = cred.clone();
        }
    }

    pub(super) fn cred_of(&self, pid: u32) -> Arc<Cred> {
        self.entries
            .iter()
            .find(|entry| entry.pid == pid)
            .map(|entry| entry.cred.clone())
            .unwrap_or_default()
    }

    pub(super) fn info(&self, pid: u32) -> Option<super::ProcInfo> {
        let entry = self
            .entries
            .iter()
            .find(|entry| entry.pid == pid && entry.pid == entry.tgid)?;
        Some(super::ProcInfo {
            cred: entry.cred.clone(),
            ppid: entry.ppid,
            pgid: entry.pgid,
            sid: entry.sid,
            zombie: matches!(entry.state, ProcState::Zombie { .. }),
            thread_id: entry.thread_id,
            exe: entry.exe.clone(),
            cmdline: entry.cmdline.clone(),
            dead: entry.dead,
            children: entry.children,
        })
    }

    /// Queues SIGCHLD at the parent of `pid` and returns its thread to wake.
    /// shortcut: SA_NOCLDSTOP is not consulted and si_status is not reported,
    /// until a program needs them.
    pub(super) fn notify_parent(&mut self, pid: u32, code: i32) -> Option<ThreadId> {
        let child = self.entries.iter().find(|entry| entry.pid == pid)?;
        let (ppid, uid) = (child.ppid, child.cred.ruid);
        let parent = self.entries.iter_mut().find(|entry| {
            ppid != 0 && entry.pid == ppid && !matches!(entry.state, ProcState::Zombie { .. })
        })?;
        parent.pending_signals |= 1u64 << (17 - 1);
        parent.pending_info[17 - 1] = linux::SignalInfo {
            signal: 17,
            code,
            pid,
            uid,
        };
        Some(parent.thread_id)
    }

    /// Records an exit. Returns the parent thread to wake for its SIGCHLD.
    pub(super) fn mark_exit(
        &mut self,
        pid: u32,
        exit_code: i32,
        wait_status: i32,
        rusage: RUsage,
    ) -> Option<ThreadId> {
        for child in self.entries.iter_mut() {
            if child.ppid == pid {
                child.ppid = 0;
                child.auto_reap = true;
            }
        }
        self.entries
            .retain(|e| !(e.auto_reap && matches!(e.state, ProcState::Zombie { .. })));
        if let Some(pos) = self.entries.iter().position(|e| e.pid == pid) {
            self.entries[pos].vfork_done = true;
            if self.entries[pos].auto_reap {
                self.entries.swap_remove(pos);
            } else if !matches!(self.entries[pos].state, ProcState::Zombie { .. }) {
                // The first exit wins: companion threads killed by
                // `exit_group` must not overwrite the leader's status with
                // their SIGKILL (128 + 9).
                let mut rusage = rusage;
                rusage.user_ticks += self.entries[pos].dead.0;
                rusage.system_ticks += self.entries[pos].dead.1;
                self.entries[pos].state = ProcState::Zombie {
                    exit_code,
                    wait_status,
                    rusage,
                };
                // CLD_EXITED or CLD_KILLED.
                let code = if wait_status & 0x7f == 0 { 1 } else { 2 };
                return self.notify_parent(pid, code);
            }
        }
        None
    }

    fn matches(entry: &ProcEntry, ppid: u32, pgid: u32, target: i32) -> bool {
        // Only a group leader is a child: `wait4` never reports sibling
        // threads.
        if entry.ppid != ppid || entry.pid != entry.tgid {
            return false;
        }
        match target {
            p if p > 0 => entry.pid == p as u32,
            -1 => true,
            0 => entry.pgid == pgid,
            p => entry.pgid == (-(p as i64)) as u32,
        }
    }

    /// Finds a completed child without consuming it. `wait4` must first copy
    /// status/rusage into user memory; an EFAULT must leave the zombie waitable.
    #[cfg(test)]
    pub(super) fn find_waitable(
        &self,
        ppid: u32,
        pgid: u32,
        target: i32,
    ) -> Result<Option<(u32, i32, ThreadId)>, i64> {
        let mut any_child = false;
        for entry in &self.entries {
            if !Self::matches(entry, ppid, pgid, target) {
                continue;
            }
            any_child = true;
            if let ProcState::Zombie { wait_status, .. } = entry.state {
                return Ok(Some((entry.pid, wait_status, entry.thread_id)));
            }
        }
        if any_child { Ok(None) } else { Err(ECHILD) }
    }

    /// Removes a zombie only after the parent has successfully received its
    /// wait status. Non-null `rusage` is rejected until accounting exists.
    pub(super) fn reap(&mut self, ppid: u32, pid: u32) -> Option<ThreadId> {
        let index = self.entries.iter().position(|entry| {
            entry.pid == pid
                && entry.ppid == ppid
                && matches!(entry.state, ProcState::Zombie { .. })
        })?;
        Some(self.entries.swap_remove(index).thread_id)
    }

    pub(super) fn wait_status(&self, pid: u32) -> Option<i32> {
        self.entries.iter().find_map(|entry| match entry.state {
            ProcState::Zombie { wait_status, .. } if entry.pid == pid => Some(wait_status),
            _ => None,
        })
    }

    pub(super) fn take_run_exit(&mut self, pid: u32) -> Option<(i32, ThreadId)> {
        let pos = self
            .entries
            .iter()
            .position(|e| e.pid == pid && matches!(e.state, ProcState::Zombie { .. }))?;
        let removed = self.entries.swap_remove(pos);
        match removed.state {
            ProcState::Zombie { exit_code, .. } => Some((exit_code, removed.thread_id)),
            ProcState::Running | ProcState::Stopped { .. } => None,
        }
    }
}
