//! User processes, architecture independent: ELF loading, the initial Linux
//! stack, validated user-memory access, exit and fault handling, and execution
//! of ELF binaries from the file system (`/bin` or explicit paths). Each
//! architecture implements [`Platform`] (page tables, entering user mode,
//! console, arch initramfs) and maps its own syscall numbers to [`linux::Sys`].

extern crate alloc;

use crate::elf;
use crate::errno::*;
use crate::exec;
use crate::linux::{self, Outcome, Process, StatLayout, Sys, UserSpace};
use crate::sched::{self, ThreadId};
use crate::sync::SpinLock;
use crate::vfs::{self, Ino, Node, ROOT};
use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

const PAGE: u64 = 4096;
const MAX_EXEC_ARGS: usize = 256;
const MAX_EXEC_STR: usize = 4096;
const MAX_SHEBANG_DEPTH: usize = 4;

/// Architecture-opaque snapshot of user-mode registers captured on syscall entry
/// and restored on child entry or after `execve`.
#[derive(Clone, Copy)]
pub struct UserRegs {
    pub words: [u64; 38],
}

impl Default for UserRegs {
    fn default() -> Self {
        Self { words: [0; 38] }
    }
}

/// Outcome returned by [`syscall`] to architecture syscall wrappers.
#[derive(Clone, Copy, Debug)]
pub struct SyscallResult {
    pub value: i64,
    /// True when the saved register set changed (for example after `execve`,
    /// signal-handler entry or `rt_sigreturn`); the arch wrapper must restore it.
    pub exec: bool,
}

/// Fixed facts about the user ABI of an architecture.
#[derive(Clone, Copy, Debug)]
pub struct Abi {
    /// `uname -m`.
    pub machine: &'static str,
    /// AT_PLATFORM string.
    pub platform: &'static str,
    pub word: usize,
    pub elf_machine: u16,
    pub elf_64: bool,
    pub stat: StatLayout,
    pub user_start: u64,
    pub user_end: u64,
    pub stack_top: u64,
    pub stack_size: u64,
    pub mmap_top: u64,
    pub pie_base: u64,
    pub hwcap: u64,
}

/// What each architecture provides for user processes.
pub trait Platform: Sync {
    fn abi(&self) -> Abi;
    /// Architecture-specific cpio archive unpacked over the common initramfs (`/bin`).
    fn initramfs(&self) -> &'static [u8] {
        &[]
    }
    fn create_address_space(&self) -> Option<u64>;
    /// Deep-copies mapped user pages into a fresh address space (`fork`).
    fn clone_address_space(&self, root: u64) -> Option<u64>;
    /// Installs `root` and `tls` immediately on the current CPU (`execve`).
    fn switch_address_space(&self, root: u64, tls: u64);
    /// Frees every user page and table. The space must not be active.
    fn destroy_address_space(&self, root: u64);
    fn map_user(
        &self,
        root: u64,
        address: u64,
        frame: u64,
        writable: bool,
        executable: bool,
    ) -> bool;
    /// Updates page protection flags on an already mapped user page.
    fn protect_user(&self, root: u64, address: u64, writable: bool, executable: bool);
    /// Unmaps a page and frees its frame.
    fn unmap_user(&self, root: u64, address: u64);
    /// Physical address behind a user address, checking user (and write) access.
    fn user_translate(&self, root: u64, address: u64, write: bool) -> Option<u64>;
    fn phys_to_virt(&self, physical: u64) -> *mut u8;
    fn allocate_frame(&self) -> Option<u64>;
    fn free_frame(&self, physical: u64);
    fn console_write(&self, bytes: &[u8]);
    fn uptime_ns(&self) -> u64;
    fn clock_resolution_ns(&self) -> u64 {
        1
    }
    /// Builds clean initial user registers for entry at `entry` with user stack `stack`.
    fn fresh_regs(&self, entry: u64, stack: u64) -> UserRegs;
    /// Writes `value` to the syscall return register in `regs`.
    fn set_syscall_return(&self, regs: &mut UserRegs, value: i64);
    /// Overrides the user stack pointer in `regs` (used when `clone` passes a stack).
    fn set_child_stack(&self, regs: &mut UserRegs, stack: u64);
    /// Applies `CLONE_SETTLS` (`tls_arg`) to `regs` and returns the resolved TLS base.
    fn apply_clone_tls(&self, root: u64, regs: &mut UserRegs, tls_arg: u64) -> Option<u64>;
    /// Builds the ABI-specific return frame and returns its new stack pointer.
    /// AArch64 uses LR as the restorer and therefore returns an empty stack frame.
    fn signal_frame(&self, regs: &UserRegs, signal: u64, restorer: u64) -> Option<(u64, Vec<u8>)>;
    /// Rewrites the saved user registers to enter a one-argument signal handler.
    fn setup_signal_handler(
        &self,
        regs: &mut UserRegs,
        signal: u64,
        handler: u64,
        restorer: u64,
        stack: u64,
    );
    /// Rewinds a restartable syscall and restores its ABI syscall-number register.
    fn restart_syscall(&self, regs: &mut UserRegs, sys: Sys, args: [u64; 6]) -> bool;
    /// Drops to user mode with the register state in `regs`; traps come back on
    /// `kernel_stack_top`.
    ///
    /// # Safety
    /// The current thread's address space and TLS must already be active.
    unsafe fn enter_user_regs(&self, regs: &UserRegs, kernel_stack_top: usize) -> !;
}

static PLATFORM: SpinLock<Option<&'static dyn Platform>> = SpinLock::new(None);

pub fn is_initialized() -> bool {
    PLATFORM.lock().is_some()
}

/// Monotonic boot clock, for code that has no `UserSpace` at hand.
pub fn now_ns() -> u64 {
    platform().uptime_ns()
}

fn platform() -> &'static dyn Platform {
    PLATFORM.lock().expect("process layer not initialized")
}

pub fn init(arch: &'static dyn Platform) {
    *PLATFORM.lock() = Some(arch);
    vfs::init(clock);
    let extra = arch.initramfs();
    let extra_ok = vfs::unpack_initramfs(extra).is_ok();
    if let Some(count) = vfs::with(|fs| fs.inode_count()) {
        let mut line = String::new();
        let _ = core::fmt::write(
            &mut line,
            format_args!("[OK] File tree ready: tmpfs at /, {count} entries\n"),
        );
        match vfs::initramfs_summary().filter(|_| extra_ok) {
            Some(summary) => {
                let _ = core::fmt::write(
                    &mut line,
                    format_args!(
                        "[OK] initramfs: {} directories, {} files ({} bytes), {} links\n",
                        summary.directories, summary.files, summary.bytes, summary.links
                    ),
                );
            }
            None => line.push_str("[WARN] initramfs damaged: only the base tree is available\n"),
        }
        log(&line);
    }
}

/// Installs an ELF binary (e.g. a Multiboot2 boot module) at `/bin/<name>`.
pub fn install_program(name: &str, image: &[u8]) {
    let base = name.rsplit('/').next().unwrap_or(name);
    if base.is_empty() {
        return;
    }
    let path = alloc::format!("/bin/{base}");
    let _ = vfs::with(|fs| fs.write_file(&path, image, 0o755));
}

/// Clock for file times: nanoseconds since boot.
fn clock() -> u64 {
    let arch = *PLATFORM.lock();
    arch.map_or(0, |arch| arch.uptime_ns())
}

/// Counted owner of a page-table root. A vfork child temporarily shares its
/// parent's address space; the last owner frees the tables and user frames.
struct SharedAddressSpace {
    root: u64,
}

impl Drop for SharedAddressSpace {
    fn drop(&mut self) {
        platform().destroy_address_space(self.root);
    }
}

/// Per-process state, owned by the process' kernel thread.
struct SavedSignalFrame {
    regs: UserRegs,
    blocked_mask: u64,
}

pub struct Context {
    pub root: u64,
    address_space: Arc<SharedAddressSpace>,
    /// Thread pointer (x86-64 FS base, AArch64 TPIDR_EL0, i386 TLS base).
    pub tls: u64,
    pub name: String,
    process: Process,
    random: u64,
    signal_frames: Vec<SavedSignalFrame>,
}

static CURRENT: AtomicPtr<Context> = AtomicPtr::new(core::ptr::null_mut());
static NEXT_PID: AtomicU64 = AtomicU64::new(1);
static WAIT_EVENT: AtomicU64 = AtomicU64::new(0);
static PROCESS_STATE_EVENT: AtomicU64 = AtomicU64::new(0);
static VFORK_EVENT: AtomicU64 = AtomicU64::new(0);
static PROC_TABLE: SpinLock<ProcTable> = SpinLock::new(ProcTable::new());

fn wait_channel() -> usize {
    &WAIT_EVENT as *const AtomicU64 as usize
}

fn process_state_channel() -> usize {
    &PROCESS_STATE_EVENT as *const AtomicU64 as usize
}

fn vfork_channel() -> usize {
    &VFORK_EVENT as *const AtomicU64 as usize
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ProcState {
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
struct RUsage {
    user_ticks: u64,
    system_ticks: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WaitEvent {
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
    fn pid(self) -> u32 {
        match self {
            Self::Exited { pid, .. } | Self::Stopped { pid, .. } | Self::Continued { pid } => pid,
        }
    }

    fn status(self) -> i32 {
        match self {
            Self::Exited { status, .. } => status,
            Self::Stopped { signal, .. } => ((signal as i32) << 8) | 0x7f,
            Self::Continued { .. } => 0xffff,
        }
    }
}

struct ProcEntry {
    pid: u32,
    ppid: u32,
    pgid: u32,
    sid: u32,
    thread_id: ThreadId,
    state: ProcState,
    auto_reap: bool,
    /// A parent may move a child into a process group only before the child execs.
    execed: bool,
    /// A vfork parent may resume only after the child execs or exits.
    vfork_done: bool,
    pending_signals: u64,
    continued: bool,
}

struct ProcTable {
    entries: Vec<ProcEntry>,
}

impl ProcTable {
    const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    fn register(
        &mut self,
        pid: u32,
        ppid: u32,
        pgid: u32,
        sid: u32,
        thread_id: ThreadId,
        execed: bool,
        vfork_done: bool,
    ) {
        self.entries.push(ProcEntry {
            pid,
            ppid,
            pgid,
            sid,
            thread_id,
            state: ProcState::Running,
            auto_reap: false,
            execed,
            vfork_done,
            pending_signals: 0,
            continued: false,
        });
    }

    fn set_thread_id(&mut self, pid: u32, thread_id: ThreadId) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.pid == pid) {
            entry.thread_id = thread_id;
        }
    }

    fn ids(&self, pid: u32) -> (u32, u32, u32) {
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

    fn getpgid(&self, caller_pid: u32, pid: i32) -> Result<u32, i64> {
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

    fn getsid(&self, caller_pid: u32, pid: i32) -> Result<u32, i64> {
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
    fn setpgid(&mut self, caller_pid: u32, target: i32, requested_group: i32) -> Result<(), i64> {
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
    fn setsid(&mut self, pid: u32) -> Result<u32, i64> {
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

    fn signal_targets(
        &mut self,
        caller_pid: u32,
        target: i32,
        signal: u32,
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
        let matches_target = |entry: &ProcEntry| match target {
            p if p > 0 => entry.pid == p as u32,
            0 => entry.pgid == caller_pgid,
            -1 => entry.pid != caller_pid && entry.pid != 1,
            p => entry.pgid == (-(p as i64)) as u32,
        };
        let mut tids = Vec::new();
        for entry in &mut self.entries {
            if matches!(entry.state, ProcState::Zombie { .. }) || !matches_target(entry) {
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
                tids.push(entry.thread_id);
            } else if matches!(entry.state, ProcState::Running)
                || (signal == 9 && matches!(entry.state, ProcState::Stopped { .. }))
            {
                if signal != 0 {
                    if signal == 9 {
                        entry.state = ProcState::Running;
                    }
                    entry.pending_signals |= 1u64 << (signal - 1);
                    // A pending stop signal supersedes a not-yet-delivered CONT.
                    if matches!(signal, 19..=22) {
                        entry.pending_signals &= !(1u64 << 17);
                    }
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

    fn foreground_group_allowed(&self, caller_pid: u32, pgid: u32) -> Result<(), i64> {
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

    fn signal_group(&mut self, pgid: u32, signal: u32) -> Result<Vec<ThreadId>, i64> {
        if !(1..=64).contains(&signal) {
            return Err(EINVAL);
        }
        let mut tids = Vec::new();
        for entry in &mut self.entries {
            if entry.pgid != pgid || matches!(entry.state, ProcState::Zombie { .. }) {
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
                tids.push(entry.thread_id);
            } else if matches!(entry.state, ProcState::Running)
                || (signal == 9 && matches!(entry.state, ProcState::Stopped { .. }))
            {
                if signal == 9 {
                    entry.state = ProcState::Running;
                }
                entry.pending_signals |= 1u64 << (signal - 1);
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

    fn take_unblocked_signals(&mut self, pid: u32, blocked: u64) -> u64 {
        let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.pid == pid && matches!(entry.state, ProcState::Running))
        else {
            return 0;
        };
        const UNBLOCKABLE: u64 = (1 << (9 - 1)) | (1 << (19 - 1));
        let ready = entry.pending_signals & (!blocked | UNBLOCKABLE);
        entry.pending_signals &= !ready;
        ready
    }

    fn has_unblocked_signals(&self, pid: u32, blocked: u64, ignored: u64) -> bool {
        const UNBLOCKABLE: u64 = (1 << (9 - 1)) | (1 << (19 - 1));
        self.entries
            .iter()
            .find(|entry| entry.pid == pid && matches!(entry.state, ProcState::Running))
            .is_some_and(|entry| entry.pending_signals & (!blocked | UNBLOCKABLE) & !ignored != 0)
    }

    fn stop(&mut self, pid: u32, signal: u32) -> bool {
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

    fn is_stopped(&self, pid: u32) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.pid == pid && matches!(entry.state, ProcState::Stopped { .. }))
    }

    fn find_wait_event(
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
                } => {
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

    fn has_wait_event(&self, ppid: u32, pgid: u32, target: i32, options: u64) -> bool {
        matches!(
            self.find_wait_event(ppid, pgid, target, options),
            Ok(Some(_)) | Err(_)
        )
    }

    /// Commits a wait event only after the parent has received its status.
    /// Returns a thread ID only for exited children, which must then be joined.
    fn consume_wait_event(&mut self, ppid: u32, event: WaitEvent) -> Option<ThreadId> {
        match event {
            WaitEvent::Exited { pid, .. } => self.reap(ppid, pid),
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

    fn mark_exec(&mut self, pid: u32) {
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.pid == pid) {
            entry.execed = true;
            entry.vfork_done = true;
        }
    }

    fn vfork_done(&self, pid: u32) -> bool {
        self.entries
            .iter()
            .find(|entry| entry.pid == pid)
            .is_none_or(|entry| entry.vfork_done)
    }

    fn mark_exit(&mut self, pid: u32, exit_code: i32, wait_status: i32, rusage: RUsage) {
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
            } else {
                self.entries[pos].state = ProcState::Zombie {
                    exit_code,
                    wait_status,
                    rusage,
                };
            }
        }
    }

    fn matches(entry: &ProcEntry, ppid: u32, pgid: u32, target: i32) -> bool {
        if entry.ppid != ppid {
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
    fn find_waitable(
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
    fn reap(&mut self, ppid: u32, pid: u32) -> Option<ThreadId> {
        let index = self.entries.iter().position(|entry| {
            entry.pid == pid
                && entry.ppid == ppid
                && matches!(entry.state, ProcState::Zombie { .. })
        })?;
        Some(self.entries.swap_remove(index).thread_id)
    }

    fn take_run_exit(&mut self, pid: u32) -> Option<(i32, ThreadId)> {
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

/// Scheduler `activate` helper: records the running process (address space
/// value `space`, 0 for kernel threads) and returns it.
pub fn set_current(space: usize) -> Option<&'static mut Context> {
    let context = space as *mut Context;
    CURRENT.store(context, Ordering::Release);
    // SAFETY: the context lives as long as its thread.
    unsafe { context.as_mut() }
}

/// The running process, if the current thread is one.
pub fn current() -> Option<&'static mut Context> {
    // SAFETY: the context belongs to the running thread.
    unsafe { CURRENT.load(Ordering::Acquire).as_mut() }
}

fn map_zeroed_in(root: u64, address: u64, length: u64, writable: bool, executable: bool) -> bool {
    let arch = platform();
    let mut page = address & !(PAGE - 1);
    let Some(end) = address.checked_add(length) else {
        return false;
    };
    while page < end {
        if arch.user_translate(root, page, false).is_none() {
            let Some(frame) = arch.allocate_frame() else {
                return false;
            };
            // SAFETY: fresh frame reached through the direct map.
            unsafe { core::ptr::write_bytes(arch.phys_to_virt(frame), 0, PAGE as usize) };
            if !arch.map_user(root, page, frame, writable, executable) {
                arch.free_frame(frame);
                return false;
            }
        }
        page += PAGE;
    }
    true
}

/// Copies between kernel and user memory, page by page. `write` checks
/// user write permission; initial ELF loading bypasses it.
fn transfer_in(
    root: u64,
    address: u64,
    length: usize,
    write: bool,
    mut chunk: impl FnMut(*mut u8, usize, usize),
) -> bool {
    let arch = platform();
    let mut done = 0usize;
    while done < length {
        let Some(at) = address.checked_add(done as u64) else {
            return false;
        };
        let Some(physical) = arch.user_translate(root, at, write) else {
            return false;
        };
        let size = ((PAGE - (at & (PAGE - 1))) as usize).min(length - done);
        chunk(arch.phys_to_virt(physical), done, size);
        done += size;
    }
    true
}

fn fill_in(root: u64, address: u64, data: &[u8]) -> bool {
    transfer_in(root, address, data.len(), false, |target, offset, size| {
        // SAFETY: mapped user frame reached through the direct map.
        unsafe { core::ptr::copy_nonoverlapping(data[offset..].as_ptr(), target, size) }
    })
}

impl Context {
    fn map_zeroed(&mut self, address: u64, length: u64, writable: bool, executable: bool) -> bool {
        map_zeroed_in(self.root, address, length, writable, executable)
    }

    fn transfer(
        &mut self,
        address: u64,
        length: usize,
        write: bool,
        chunk: impl FnMut(*mut u8, usize, usize),
    ) -> bool {
        transfer_in(self.root, address, length, write, chunk)
    }
}

impl UserSpace for Context {
    fn copy_from_user(&mut self, address: u64, buffer: &mut [u8]) -> bool {
        let length = buffer.len();
        let destination = buffer.as_mut_ptr();
        self.transfer(address, length, false, |source, offset, size| {
            // SAFETY: validated user frame; `destination` has `length` bytes.
            unsafe { core::ptr::copy_nonoverlapping(source, destination.add(offset), size) }
        })
    }

    fn copy_to_user(&mut self, address: u64, data: &[u8]) -> bool {
        self.transfer(address, data.len(), true, |target, offset, size| {
            // SAFETY: validated, writable user frame.
            unsafe { core::ptr::copy_nonoverlapping(data[offset..].as_ptr(), target, size) }
        })
    }

    fn map_anonymous(
        &mut self,
        address: u64,
        length: u64,
        writable: bool,
        executable: bool,
    ) -> bool {
        self.map_zeroed(address, length, writable, executable)
    }

    fn unmap(&mut self, address: u64, length: u64) {
        let arch = platform();
        let mut page = address & !(PAGE - 1);
        while page < address.saturating_add(length) {
            arch.unmap_user(self.root, page);
            page += PAGE;
        }
    }

    fn protect(&mut self, address: u64, length: u64, writable: bool, executable: bool) -> bool {
        let arch = platform();
        let start = address & !(PAGE - 1);
        let Some(end) = address.checked_add(length) else {
            return false;
        };
        let mut page = start;
        while page < end {
            if arch.user_translate(self.root, page, false).is_none() {
                return false;
            }
            page += PAGE;
        }
        let mut page = start;
        while page < end {
            arch.protect_user(self.root, page, writable, executable);
            page += PAGE;
        }
        true
    }

    fn user_mapped(&self, address: u64) -> bool {
        platform()
            .user_translate(self.root, address, false)
            .is_some()
    }

    fn console_write(&mut self, bytes: &[u8]) {
        platform().console_write(bytes);
    }

    fn console_read(
        &mut self,
        process: &Process,
        buffer: &mut [u8],
        nonblocking: bool,
    ) -> Result<usize, i64> {
        if buffer.is_empty() {
            return Ok(0);
        }
        if nonblocking {
            crate::tty::try_read(buffer)?.ok_or(EAGAIN)
        } else {
            crate::process::check_tty_read_foreground(
                process.pid,
                process.signals.blocked,
                process.signals.ignored_mask(),
            )?;
            crate::tty::read(buffer)
        }
    }

    fn uptime_ns(&self) -> u64 {
        platform().uptime_ns()
    }

    fn clock_resolution_ns(&self) -> u64 {
        platform().clock_resolution_ns()
    }

    /// xorshift64*: NOT cryptographically secure (hardware RNG pending).
    fn random(&mut self) -> u64 {
        let mut x = self.random;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.random = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn machine(&self) -> &'static str {
        platform().abi().machine
    }

    fn word(&self) -> usize {
        platform().abi().word
    }

    fn user_range(&self) -> (u64, u64) {
        let abi = platform().abi();
        (abi.user_start, abi.user_end)
    }

    fn stat_layout(&self) -> StatLayout {
        platform().abi().stat
    }
}

fn log(text: &str) {
    platform().console_write(text.as_bytes());
}

fn log_number(value: u64, hex: bool) {
    let mut digits = [0u8; 20];
    let mut used = 0;
    let base = if hex { 16 } else { 10 };
    let mut value = value;
    loop {
        let digit = (value % base) as u8;
        digits[used] = if digit < 10 {
            b'0' + digit
        } else {
            b'A' + digit - 10
        };
        used += 1;
        value /= base;
        if value == 0 {
            break;
        }
    }
    if hex {
        log("0x");
    }
    digits[..used].reverse();
    platform().console_write(&digits[..used]);
}

fn next_random(state: &mut u64) -> u64 {
    if *state == 0 {
        *state = 0x9e37_79b9_7f4a_7c15;
    }
    let mut x = *state;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    *state = x;
    x.wrapping_mul(0x2545_f491_4f6c_dd1d)
}

fn read_user_cstr(user: &mut dyn UserSpace, mut address: u64, limit: usize) -> Result<String, i64> {
    if address == 0 {
        return Err(EFAULT);
    }
    let mut bytes = Vec::new();
    loop {
        let chunk = (PAGE - address % PAGE).min(64) as usize;
        let mut buffer = [0u8; 64];
        if !user.copy_from_user(address, &mut buffer[..chunk]) {
            return Err(EFAULT);
        }
        if let Some(end) = buffer[..chunk].iter().position(|&b| b == 0) {
            if bytes.len() + end > limit {
                return Err(E2BIG);
            }
            bytes.extend_from_slice(&buffer[..end]);
            break;
        }
        if bytes.len() + chunk > limit {
            return Err(E2BIG);
        }
        bytes.extend_from_slice(&buffer[..chunk]);
        address += chunk as u64;
    }
    String::from_utf8(bytes).map_err(|_| EINVAL)
}

fn read_user_str_array(
    user: &mut dyn UserSpace,
    array_ptr: u64,
    max_items: usize,
) -> Result<Vec<String>, i64> {
    if array_ptr == 0 {
        return Ok(Vec::new());
    }
    let word = user.word();
    let mut items = Vec::new();
    let mut raw = [0u8; 8];
    let mut total_bytes = 0usize;
    loop {
        let slot = array_ptr
            .checked_add((items.len() * word) as u64)
            .ok_or(EFAULT)?;
        if !user.copy_from_user(slot, &mut raw[..word]) {
            return Err(EFAULT);
        }
        let ptr = if word == 8 {
            u64::from_le_bytes(raw)
        } else {
            u32::from_le_bytes(raw[..4].try_into().unwrap()) as u64
        };
        if ptr == 0 {
            break;
        }
        if items.len() >= max_items {
            return Err(E2BIG);
        }
        let text = read_user_cstr(user, ptr, MAX_EXEC_STR)?;
        total_bytes += text.len() + 1;
        if total_bytes > 32 * 1024 {
            return Err(E2BIG);
        }
        items.push(text);
    }
    Ok(items)
}

struct LoadedImage {
    root: u64,
    entry: u64,
    stack_pointer: u64,
    brk: u64,
    mmap_top: u64,
}

fn map_elf_image(root: u64, image: &[u8], executable: &elf::Executable) -> bool {
    for segment in executable.segments() {
        let Some(start) = usize::try_from(segment.file_offset).ok() else {
            return false;
        };
        let Some(length) = usize::try_from(segment.file_size).ok() else {
            return false;
        };
        let Some(end) = start.checked_add(length) else {
            return false;
        };
        let Some(file) = image.get(start..end) else {
            return false;
        };
        if !map_zeroed_in(
            root,
            segment.virtual_address,
            segment.memory_size,
            segment.writable(),
            segment.executable(),
        ) || !fill_in(root, segment.virtual_address, file)
        {
            return false;
        }
    }
    true
}

fn elf_images_overlap(left: &elf::Executable, right: &elf::Executable) -> bool {
    left.segments().iter().any(|a| {
        let a_start = a.virtual_address / PAGE * PAGE;
        let a_end = a
            .virtual_address
            .saturating_add(a.memory_size)
            .div_ceil(PAGE)
            .saturating_mul(PAGE);
        right.segments().iter().any(|b| {
            let b_start = b.virtual_address / PAGE * PAGE;
            let b_end = b
                .virtual_address
                .saturating_add(b.memory_size)
                .div_ceil(PAGE)
                .saturating_mul(PAGE);
            a_start < b_end && b_start < a_end
        })
    })
}

fn elf_image_overlaps_range(image: &elf::Executable, range_start: u64, range_end: u64) -> bool {
    image.segments().iter().any(|segment| {
        let start = segment.virtual_address / PAGE * PAGE;
        let end = segment
            .virtual_address
            .saturating_add(segment.memory_size)
            .div_ceil(PAGE)
            .saturating_mul(PAGE);
        start < range_end && range_start < end
    })
}

fn load_elf_into_space(
    abi: &Abi,
    image: &[u8],
    args: &[&str],
    envs: &[&str],
    seed: &mut u64,
    cwd: Ino,
) -> Result<LoadedImage, i64> {
    const INTERPRETER_RESERVATION: u64 = 256 * 1024 * 1024;

    let arch = platform();
    let executable = elf::parse(
        image,
        abi.elf_machine,
        abi.elf_64,
        abi.pie_base,
        abi.user_end,
    )
    .map_err(|_| ENOEXEC)?;
    let stack_start = abi.stack_top.checked_sub(abi.stack_size).ok_or(ENOEXEC)?;
    if elf_image_overlaps_range(&executable, stack_start, abi.stack_top) {
        return Err(ENOEXEC);
    }

    // Linux starts a PT_INTERP executable at the interpreter entry point.
    // Keep the main executable's AT_ENTRY/PHDR metadata in the initial stack
    // so the dynamic linker can relocate it and transfer control afterwards.
    let interpreter = if let Some(path) = executable.interpreter() {
        let (_, interpreter_image) = load_executable(path, cwd)?;
        let interpreter_base = abi
            .mmap_top
            .checked_sub(INTERPRETER_RESERVATION)
            .ok_or(ENOEXEC)?;
        let parsed = elf::parse(
            &interpreter_image,
            abi.elf_machine,
            abi.elf_64,
            interpreter_base,
            abi.user_end,
        )
        .map_err(|_| ENOEXEC)?;
        if parsed.interpreter().is_some()
            || parsed.image_end() > abi.mmap_top
            || elf_images_overlap(&executable, &parsed)
            || elf_image_overlaps_range(&parsed, stack_start, abi.stack_top)
        {
            return Err(ENOEXEC);
        }
        let mmap_top = interpreter_base
            .checked_sub(INTERPRETER_RESERVATION)
            .filter(|top| *top > abi.user_start)
            .ok_or(ENOEXEC)?;
        Some((interpreter_image, parsed, mmap_top))
    } else {
        None
    };

    let root = arch.create_address_space().ok_or(ENOMEM)?;
    let mut loaded = map_elf_image(root, image, &executable);
    if let Some((ref interpreter_image, ref parsed, _)) = interpreter {
        loaded = loaded && map_elf_image(root, &interpreter_image, parsed);
    }
    loaded = loaded
        && map_zeroed_in(
            root,
            abi.stack_top - abi.stack_size,
            abi.stack_size,
            true,
            false,
        );

    let mut random = [0u8; 16];
    random[..8].copy_from_slice(&next_random(seed).to_le_bytes());
    random[8..].copy_from_slice(&next_random(seed).to_le_bytes());
    let interpreter_base = interpreter.as_ref().map_or(0, |(_, parsed, _)| parsed.bias);
    let initial_entry = interpreter
        .as_ref()
        .map_or(executable.entry, |(_, parsed, _)| parsed.entry);
    let mmap_top = interpreter
        .as_ref()
        .map_or(abi.mmap_top, |(_, _, mmap_top)| *mmap_top);
    let stack = exec::build(
        abi.stack_top,
        abi.word,
        args,
        envs,
        &[
            (exec::AT_PHDR, executable.program_headers),
            (exec::AT_PHENT, executable.program_header_size as u64),
            (exec::AT_PHNUM, executable.program_header_count as u64),
            (exec::AT_PAGESZ, PAGE),
            (exec::AT_BASE, interpreter_base),
            (exec::AT_FLAGS, 0),
            (exec::AT_ENTRY, executable.entry),
            (exec::AT_UID, 0),
            (exec::AT_EUID, 0),
            (exec::AT_GID, 0),
            (exec::AT_EGID, 0),
            (exec::AT_HWCAP, abi.hwcap),
            (exec::AT_CLKTCK, 100),
            (exec::AT_SECURE, 0),
        ],
        abi.platform,
        random,
    );
    loaded = loaded && fill_in(root, stack.base, &stack.bytes);
    if !loaded {
        arch.destroy_address_space(root);
        return Err(ENOMEM);
    }
    Ok(LoadedImage {
        root,
        entry: initial_entry,
        stack_pointer: stack.stack_pointer,
        brk: executable.image_end().next_multiple_of(PAGE),
        mmap_top,
    })
}

/// Parses `#!interpreter [optional-arg]` from the first line of a script.
fn parse_shebang(image: &[u8]) -> Option<(&str, Option<&str>)> {
    let rest = image.strip_prefix(b"#!")?;
    let line_end = rest.iter().position(|&b| b == b'\n').unwrap_or(rest.len());
    let raw = core::str::from_utf8(&rest[..line_end.min(256)]).ok()?;
    let trimmed = raw.trim_matches(|c: char| c == ' ' || c == '\t' || c == '\r');
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.find(|c: char| c == ' ' || c == '\t') {
        Some(split) => {
            let interp = &trimmed[..split];
            let arg = trimmed[split..].trim_matches(|c: char| c == ' ' || c == '\t');
            Some((interp, if arg.is_empty() { None } else { Some(arg) }))
        }
        None => Some((trimmed, None)),
    }
}

fn resolve_program(
    cwd: Ino,
    path: &str,
    initial_args: &[String],
) -> Result<(String, Vec<String>, Vec<u8>), i64> {
    let (mut resolved, mut image) = load_executable(path, cwd)?;
    let mut args = initial_args.to_vec();
    for _ in 0..MAX_SHEBANG_DEPTH {
        if !image.starts_with(b"#!") {
            return Ok((resolved, args, image));
        }
        let Some((interp, opt_arg)) = parse_shebang(&image) else {
            return Err(ENOEXEC);
        };
        let interp_owned = String::from(interp);
        let opt_owned = opt_arg.map(String::from);
        let script_path = resolved;
        let (next_resolved, next_image) = load_executable(&interp_owned, cwd)?;
        let mut rebuilt = Vec::with_capacity(args.len() + 3);
        rebuilt.push(interp_owned);
        if let Some(arg) = opt_owned {
            rebuilt.push(arg);
        }
        rebuilt.push(script_path);
        if args.len() > 1 {
            rebuilt.extend(args.into_iter().skip(1));
        }
        resolved = next_resolved;
        image = next_image;
        args = rebuilt;
    }
    Err(ELOOP)
}

struct ForkLaunch {
    context: Box<Context>,
    regs: UserRegs,
}

fn start_fork(argument: usize) {
    // SAFETY: `sys_fork_clone` allocated this Box for this child thread.
    let launch = unsafe { Box::from_raw(argument as *mut ForkLaunch) };
    let regs = launch.regs;
    let kernel_stack_top = sched::set_address_space(Box::into_raw(launch.context) as usize);
    // SAFETY: cloned address space and TLS are active for this thread.
    unsafe { platform().enter_user_regs(&regs, kernel_stack_top) }
}

/// `fork` / `vfork` / `clone` (canonical arg order: `[flags, stack, ptid, ctid, tls]`).
fn sys_fork_clone(context: &mut Context, regs: &UserRegs, args: [u64; 6]) -> i64 {
    const SIGCHLD: u64 = 17;
    const CLONE_VM: u64 = 0x0000_0100;
    const CLONE_FILES: u64 = 0x0000_0400;
    const CLONE_SIGHAND: u64 = 0x0000_0800;
    const CLONE_VFORK: u64 = 0x0000_4000;
    const CLONE_THREAD: u64 = 0x0001_0000;
    const CLONE_SETTLS: u64 = 0x0008_0000;
    const CLONE_PARENT_SETTID: u64 = 0x0010_0000;
    const CLONE_CHILD_CLEARTID: u64 = 0x0020_0000;
    const CLONE_CHILD_SETTID: u64 = 0x0100_0000;
    // glibc's fork() passes CHILD_SETTID | CHILD_CLEARTID | SIGCHLD.
    const SUPPORTED: u64 =
        SIGCHLD | CLONE_SETTLS | CLONE_PARENT_SETTID | CLONE_CHILD_SETTID | CLONE_CHILD_CLEARTID;
    const VFORK_FLAGS: u64 = CLONE_VM | CLONE_VFORK;

    let [flags, stack, ptid, ctid, tls, _] = args;
    let is_vfork = flags & VFORK_FLAGS == VFORK_FLAGS;
    if is_vfork {
        // Linux vfork: share memory and block the parent until execve or exit.
        // Descriptor tables remain private; other clone flags are not accepted.
        if flags & !(VFORK_FLAGS | SIGCHLD) != 0 || (flags & 0xff != 0 && flags & 0xff != SIGCHLD) {
            return -ENOSYS;
        }
    } else if flags & !SUPPORTED != 0
        || flags & (CLONE_VM | CLONE_FILES | CLONE_SIGHAND | CLONE_VFORK | CLONE_THREAD) != 0
        || (flags & 0xff != 0 && flags & 0xff != SIGCHLD)
    {
        // Other shared-VM/thread flags need the full clone/futex ABI.
        return -ENOSYS;
    }
    let arch = platform();
    let child_root = if is_vfork {
        context.root
    } else {
        let Some(root) = arch.clone_address_space(context.root) else {
            return -ENOMEM;
        };
        root
    };
    let mut child_regs = *regs;
    arch.set_syscall_return(&mut child_regs, 0);
    if stack != 0 {
        if arch.user_translate(child_root, stack - 1, true).is_none() {
            if !is_vfork {
                arch.destroy_address_space(child_root);
            }
            return -EFAULT;
        }
        arch.set_child_stack(&mut child_regs, stack);
    }
    let child_tls = if flags & CLONE_SETTLS != 0 {
        let Some(base) = arch.apply_clone_tls(child_root, &mut child_regs, tls) else {
            if !is_vfork {
                arch.destroy_address_space(child_root);
            }
            return -EINVAL;
        };
        base
    } else {
        context.tls
    };

    let child_pid = NEXT_PID.fetch_add(1, Ordering::Relaxed) as u32;
    let tid_bytes = (child_pid as i32).to_le_bytes();
    if flags & CLONE_PARENT_SETTID != 0 && !context.copy_to_user(ptid, &tid_bytes) {
        if !is_vfork {
            arch.destroy_address_space(child_root);
        }
        return -EFAULT;
    }
    if flags & (CLONE_CHILD_SETTID | CLONE_CHILD_CLEARTID) != 0 {
        if ctid == 0 || arch.user_translate(child_root, ctid, true).is_none() {
            if !is_vfork {
                arch.destroy_address_space(child_root);
            }
            return -EFAULT;
        }
    }
    if flags & CLONE_CHILD_SETTID != 0
        && !transfer_in(child_root, ctid, 4, true, |target, offset, size| {
            // SAFETY: validated writable user frame in child space.
            unsafe { core::ptr::copy_nonoverlapping(tid_bytes[offset..].as_ptr(), target, size) }
        })
    {
        arch.destroy_address_space(child_root);
        return -EFAULT;
    }

    let parent_pid = context.process.pid;
    let (_, pgid, sid) = PROC_TABLE.lock().ids(parent_pid);
    let child_process = Process {
        pid: child_pid,
        brk_start: context.process.brk_start,
        brk_end: context.process.brk_end,
        mmap_top: context.process.mmap_top,
        exit_code: None,
        files: context.process.files.clone(),
        cwd: context.process.cwd,
        umask: context.process.umask,
        executable: context.process.executable.clone(),
        controlling_tty: context.process.controlling_tty,
        signals: context.process.signals.clone(),
        sandbox: context.process.sandbox.clone(),
        clear_child_tid: if flags & CLONE_CHILD_CLEARTID != 0 {
            ctid
        } else {
            0
        },
    };
    let child_name = context.name.clone();
    let child_address_space = if is_vfork {
        context.address_space.clone()
    } else {
        Arc::new(SharedAddressSpace { root: child_root })
    };
    let child_context = Box::new(Context {
        root: child_root,
        address_space: child_address_space,
        tls: child_tls,
        name: child_name.clone(),
        process: child_process,
        random: (arch.uptime_ns() ^ 0x9e37_79b9_7f4a_7c15 ^ ((child_pid as u64) << 32)) | 1,
        signal_frames: Vec::new(),
    });
    let launch = Box::into_raw(Box::new(ForkLaunch {
        context: child_context,
        regs: child_regs,
    }));
    sched::without_interrupts(|| {
        PROC_TABLE
            .lock()
            .register(child_pid, parent_pid, pgid, sid, 0, false, !is_vfork);
        let tid = sched::spawn(&child_name, start_fork, launch as usize);
        PROC_TABLE.lock().set_thread_id(child_pid, tid);
    });
    if is_vfork {
        sched::wait_until(vfork_channel(), || PROC_TABLE.lock().vfork_done(child_pid));
    }
    child_pid as i64
}

fn sys_execve(context: &mut Context, regs: &mut UserRegs, args: [u64; 6]) -> SyscallResult {
    let fail_exec = |errno: i64| SyscallResult {
        value: -errno,
        exec: false,
    };
    let path = match read_user_cstr(context, args[0], vfs::PATH_MAX) {
        Ok(p) => p,
        Err(e) => return fail_exec(e),
    };
    let raw_args = match read_user_str_array(context, args[1], MAX_EXEC_ARGS) {
        Ok(mut a) => {
            if a.is_empty() {
                a.push(path.clone());
            }
            a
        }
        Err(e) => return fail_exec(e),
    };
    let envs = match read_user_str_array(context, args[2], MAX_EXEC_ARGS) {
        Ok(e) => e,
        Err(e) => return fail_exec(e),
    };
    let (resolved, final_args, image) = match resolve_program(context.process.cwd, &path, &raw_args)
    {
        Ok(res) => res,
        Err(e) => return fail_exec(e),
    };
    let arch = platform();
    let abi = arch.abi();
    let arg_refs: Vec<&str> = final_args.iter().map(String::as_str).collect();
    let env_refs: Vec<&str> = envs.iter().map(String::as_str).collect();
    let loaded = match load_elf_into_space(
        &abi,
        &image,
        &arg_refs,
        &env_refs,
        &mut context.random,
        context.process.cwd,
    ) {
        Ok(l) => l,
        Err(e) => return fail_exec(e),
    };

    let new_space = Arc::new(SharedAddressSpace { root: loaded.root });
    let old_space = sched::without_interrupts(|| {
        // Keep the process metadata and hardware page-table switch atomic with
        // respect to timer preemption. Otherwise a scheduler switch could see
        // a new Arc owner paired with the old `context.root` value.
        let old = core::mem::replace(&mut context.address_space, new_space);
        context.root = loaded.root;
        context.tls = 0;
        arch.switch_address_space(loaded.root, 0);
        old
    });
    // Dropping the old reference frees its page tables only if this was the
    // last vfork participant; otherwise the parent still owns the old space.
    drop(old_space);

    context.process.files.close_on_exec();
    context.process.signals.reset_caught_on_exec();
    context.process.clear_child_tid = 0;
    context.signal_frames.clear();
    context.process.brk_start = loaded.brk;
    context.process.brk_end = loaded.brk;
    context.process.mmap_top = loaded.mmap_top;
    context.process.executable = resolved.clone();
    // H7.6: the policy follows the executable, not the parent process.
    context.process.sandbox = crate::sandbox::Sandbox::for_program(&resolved);
    PROC_TABLE.lock().mark_exec(context.process.pid);
    sched::wake(vfork_channel());
    let short = resolved.rsplit('/').next().unwrap_or(&resolved);
    context.name = String::from(short);
    sched::rename_current(short);
    *regs = arch.fresh_regs(loaded.entry, loaded.stack_pointer);
    SyscallResult {
        value: 0,
        exec: true,
    }
}

/// Validates the wait4 option subset implemented by the process table.
fn validate_wait_options(options: u64) -> Result<(), i64> {
    const WNOHANG: u64 = 1;
    const WUNTRACED: u64 = 2;
    const WCONTINUED: u64 = 8;
    const WALL: u64 = 0x4000_0000;
    const KNOWN: u64 = WNOHANG | WUNTRACED | WCONTINUED | WALL;
    if options & !KNOWN != 0 {
        Err(EINVAL)
    } else if options & WALL != 0 {
        Err(ENOSYS)
    } else {
        Ok(())
    }
}

fn encode_rusage(usage: RUsage, word: usize, hz: u64) -> alloc::vec::Vec<u8> {
    let word = if word == 4 { 4 } else { 8 };
    let mut bytes = alloc::vec![0u8; 18 * word];
    let write_long = |bytes: &mut [u8], index: usize, value: u64| {
        let offset = index * word;
        if word == 8 {
            bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
        } else {
            bytes[offset..offset + 4].copy_from_slice(&(value as u32).to_le_bytes());
        }
    };
    let hz = hz.max(1);
    let write_timeval = |bytes: &mut [u8], index: usize, ticks: u64| {
        let seconds = ticks / hz;
        let micros = (ticks % hz).saturating_mul(1_000_000) / hz;
        write_long(bytes, index, seconds);
        write_long(bytes, index + 1, micros);
    };
    write_timeval(&mut bytes, 0, usage.user_ticks);
    write_timeval(&mut bytes, 2, usage.system_ticks);
    bytes
}

fn sys_wait(
    context: &mut Context,
    target_pid: i32,
    wstatus_ptr: u64,
    options: u64,
    rusage: u64,
) -> i64 {
    const WNOHANG: u64 = 1;
    if let Err(error) = validate_wait_options(options) {
        return -error;
    }
    let parent_pid = context.process.pid;
    let (_, pgid, _) = PROC_TABLE.lock().ids(parent_pid);
    let event = loop {
        let status = PROC_TABLE
            .lock()
            .find_wait_event(parent_pid, pgid, target_pid, options);
        match status {
            Err(error) => return -error,
            Ok(Some(event)) => break event,
            Ok(None) if options & WNOHANG != 0 => return 0,
            Ok(None) => {
                let ready = sched::wait_until_interruptible(
                    wait_channel(),
                    || {
                        PROC_TABLE
                            .lock()
                            .has_wait_event(parent_pid, pgid, target_pid, options)
                    },
                    || {
                        PROC_TABLE.lock().has_unblocked_signals(
                            parent_pid,
                            context.process.signals.blocked,
                            context.process.signals.ignored_mask(),
                        )
                    },
                );
                if !ready {
                    return -EINTR;
                }
            }
        }
    };
    let wait_status = event.status();
    // A bad status or rusage pointer must leave an exited child waitable.
    if wstatus_ptr != 0 && !context.copy_to_user(wstatus_ptr, &wait_status.to_le_bytes()) {
        return -EFAULT;
    }
    if rusage != 0 {
        if let WaitEvent::Exited { rusage: usage, .. } = event {
            let bytes = encode_rusage(usage, context.word(), sched::ticks_per_second());
            if !context.copy_to_user(rusage, &bytes) {
                return -EFAULT;
            }
        } else {
            // Linux reports no child resource usage for stop/continue events.
            let bytes = alloc::vec![0u8; 18 * context.word()];
            if !context.copy_to_user(rusage, &bytes) {
                return -EFAULT;
            }
        }
    }
    let Some(child_tid) = PROC_TABLE.lock().consume_wait_event(parent_pid, event) else {
        return -ECHILD;
    };
    if child_tid != 0 {
        sched::join(child_tid);
    }
    event.pid() as i64
}

/// Changes the console's foreground process group. The requested group must
/// exist in the caller's session, matching the important `tcsetpgrp` rule.
pub fn set_terminal_foreground_group(caller_pid: u32, pgid: u32) -> Result<(), i64> {
    PROC_TABLE
        .lock()
        .foreground_group_allowed(caller_pid, pgid)?;
    crate::tty::set_foreground_group(pgid);
    Ok(())
}

/// Sends a terminal-generated signal to every live process in its foreground
/// process group. The scheduler wakeups happen after dropping the process lock.
pub fn signal_terminal_foreground_group(signal: u32) -> Result<(), i64> {
    let pgid = crate::tty::foreground_group();
    let targets = PROC_TABLE.lock().signal_group(pgid, signal)?;
    for tid in targets {
        if tid != 0 {
            sched::wake_thread(tid);
        }
    }
    if signal == 18 {
        sched::wake(wait_channel());
        sched::wake(process_state_channel());
    }
    Ok(())
}

/// Sends a terminal-generated signal to a specific process group.
pub fn signal_process_group(pgid: u32, signal: u32) -> Result<(), i64> {
    let targets = PROC_TABLE.lock().signal_group(pgid, signal)?;
    for tid in targets {
        if tid != 0 {
            sched::wake_thread(tid);
        }
    }
    if signal == 18 {
        sched::wake(wait_channel());
        sched::wake(process_state_channel());
    }
    Ok(())
}

/// Sets the foreground group of a PTY slave, enforcing the caller's session.
pub fn set_pty_foreground_group(
    caller_pid: u32,
    pty: &crate::pty::Pty,
    pgid: u32,
    blocked: u64,
    ignored: u64,
) -> Result<(), i64> {
    let (_, caller_group, sid) = PROC_TABLE.lock().ids(caller_pid);
    if pty.session_id() == 0 {
        return Err(ENOTTY);
    }
    if pty.session_id() != sid {
        return Err(EPERM);
    }
    if caller_group != pty.foreground_group() {
        let bit = 1u64 << (22 - 1);
        if blocked & bit != 0 || ignored & bit != 0 {
            return Err(EIO);
        }
        let targets = PROC_TABLE.lock().signal_group(caller_group, 22)?; // SIGTTOU
        for tid in targets {
            if tid != 0 {
                sched::wake_thread(tid);
            }
        }
        return Err(EINTR);
    }
    PROC_TABLE
        .lock()
        .foreground_group_allowed(caller_pid, pgid)?;
    pty.set_foreground_group(pgid)
}

/// Enforces SIGTTIN for reads from a background PTY process group.
pub fn check_pty_read_foreground(
    pid: u32,
    foreground: u32,
    blocked: u64,
    ignored: u64,
) -> Result<(), i64> {
    let (_, pgid, _) = PROC_TABLE.lock().ids(pid);
    if foreground == 0 || pgid == foreground {
        return Ok(());
    }
    let bit = 1u64 << (21 - 1);
    if blocked & bit != 0 || ignored & bit != 0 {
        return Err(EIO);
    }
    let targets = PROC_TABLE.lock().signal_group(pgid, 21)?;
    for tid in targets {
        if tid != 0 {
            sched::wake_thread(tid);
        }
    }
    Err(EINTR)
}

/// Enforces TOSTOP/SIGTTOU for writes from a background PTY process group.
pub fn check_pty_write_foreground(
    pid: u32,
    foreground: u32,
    blocked: u64,
    ignored: u64,
    tostop: bool,
) -> Result<(), i64> {
    let (_, pgid, _) = PROC_TABLE.lock().ids(pid);
    if !tostop || foreground == 0 || pgid == foreground {
        return Ok(());
    }
    let bit = 1u64 << (22 - 1);
    if blocked & bit != 0 || ignored & bit != 0 {
        return Err(EIO);
    }
    let targets = PROC_TABLE.lock().signal_group(pgid, 22)?;
    for tid in targets {
        if tid != 0 {
            sched::wake_thread(tid);
        }
    }
    Err(EINTR)
}

/// Acquires a PTY slave as the caller's controlling terminal (`TIOCSCTTY`).
pub fn attach_controlling_tty(
    process: &mut linux::Process,
    pty: &crate::pty::Pty,
) -> Result<(), i64> {
    let (_, _, sid) = PROC_TABLE.lock().ids(process.pid);
    if sid != process.pid {
        return Err(EPERM);
    }
    if process.controlling_tty.is_some() {
        return Err(EPERM);
    }
    let owner = pty.session_id();
    if owner != 0 && owner != sid {
        return Err(EPERM);
    }
    pty.set_session_id(sid);
    let (_, pgid, _) = PROC_TABLE.lock().ids(process.pid);
    pty.set_foreground_group(pgid)?;
    process.controlling_tty = Some(pty.id());
    Ok(())
}

/// True when a generated signal is neither blocked nor ignored by this task.
/// TTY reads use this to distinguish EINTR from an ignored/blocked VINTR byte.
/// True when a blocking user syscall must return to the syscall boundary so
/// `deliver_pending` can process a queued unblocked signal.
pub fn current_has_unblocked_signal() -> bool {
    let Some(context) = current() else {
        return false;
    };
    PROC_TABLE.lock().has_unblocked_signals(
        context.process.pid,
        context.process.signals.blocked,
        context.process.signals.ignored_mask(),
    )
}

pub fn current_signal_interrupts(signal: u32) -> bool {
    if !(1..=64).contains(&signal) {
        return false;
    }
    let Some(context) = current() else {
        return false;
    };
    let bit = 1u64 << (signal - 1);
    context.process.signals.blocked & bit == 0 && context.process.signals.ignored_mask() & bit == 0
}

/// Enforces the terminal job-control rule for a blocking read from the
/// controlling console. A background process group receives SIGTTIN; if that
/// signal is blocked or ignored, Linux reports EIO instead.
pub fn check_tty_read_foreground(
    pid: u32,
    blocked_signals: u64,
    ignored_signals: u64,
) -> Result<(), i64> {
    const SIGTTIN: u32 = 21;
    let (_, pgid, _) = PROC_TABLE.lock().ids(pid);
    if pgid == crate::tty::foreground_group() {
        return Ok(());
    }
    let bit = 1u64 << (SIGTTIN - 1);
    if blocked_signals & bit != 0 || ignored_signals & bit != 0 {
        return Err(EIO);
    }
    let targets = PROC_TABLE.lock().signal_group(pgid, SIGTTIN)?;
    for tid in targets {
        if tid != 0 {
            sched::wake_thread(tid);
        }
    }
    Err(EINTR)
}

fn queue_signal(context: &Context, target: i32, signal: u32) -> i64 {
    if signal > 64 {
        return -EINVAL;
    }
    let targets = match PROC_TABLE
        .lock()
        .signal_targets(context.process.pid, target, signal)
    {
        Ok(targets) => targets,
        Err(error) => return -error,
    };
    if signal != 0 {
        for tid in targets {
            if tid != 0 {
                sched::wake_thread(tid);
            }
        }
        if signal == 18 {
            sched::wake(wait_channel());
            sched::wake(process_state_channel());
        }
    }
    0
}

fn queue_thread_signal(context: &Context, pid: u32, signal: u32) -> i64 {
    if pid == 0 {
        return -EINVAL;
    }
    queue_signal(context, pid as i32, signal)
}

/// Delivers one pending signal before returning to user mode. Caught handlers
/// use a kernel-owned register frame plus an ABI return trampoline; SA_SIGINFO
/// and alternate stacks remain unsupported.
fn deliver_pending(
    context: &mut Context,
    regs: &mut UserRegs,
    syscall_result: i64,
    sys: Sys,
    args: [u64; 6],
) -> bool {
    const SA_NODEFER: u64 = 0x4000_0000;
    const SA_RESETHAND: u64 = 0x8000_0000;
    const UNBLOCKABLE: u64 = (1 << (9 - 1)) | (1 << (19 - 1));
    let blocked = context.process.signals.blocked;
    let pending = PROC_TABLE
        .lock()
        .take_unblocked_signals(context.process.pid, blocked);
    for signal in 1..=64u32 {
        if pending & (1u64 << (signal - 1)) == 0 {
            continue;
        }
        let action = context.process.signals.actions[signal as usize - 1];
        if action.handler == 1 {
            continue; // SIG_IGN
        }
        if action.handler == 0 {
            // Linux's default-ignored signals.
            if matches!(signal, 17 | 18 | 23 | 28 | 29) {
                continue;
            }
            if matches!(signal, 19..=22) {
                // A background TTY read is stopped by SIGTTIN. Once the shell
                // foregrounds the job and sends SIGCONT, restart that read so
                // it can consume input instead of surfacing a spurious EINTR.
                // A stop signal interrupts a blocking syscall. If the ABI can
                // restart it, the saved register frame must be applied after
                // SIGCONT; otherwise the wrapper would overwrite the rewound
                // PC/syscall number with EINTR and the child would exit early.
                let restart =
                    syscall_result == -EINTR && platform().restart_syscall(regs, sys, args);
                let pid = context.process.pid;
                if PROC_TABLE.lock().stop(pid, signal) {
                    // Notify wait4(WUNTRACED), then sleep until SIGCONT or
                    // SIGKILL changes the process state and wakes this task.
                    sched::wake(wait_channel());
                    sched::wait_until(process_state_channel(), || {
                        !PROC_TABLE.lock().is_stopped(pid)
                    });
                }
                if restart {
                    // `SyscallResult.exec` tells the architecture entry stub
                    // to apply this modified register frame rather than write
                    // the original EINTR result back into the syscall-number
                    // register. The rewound instruction then retries read().
                    return true;
                }
                continue;
            }
            finish(128 + signal as i32, signal as i32);
        }

        let arch = platform();
        if arch
            .user_translate(context.root, action.handler, false)
            .is_none()
            || arch
                .user_translate(context.root, action.restorer, false)
                .is_none()
        {
            finish(128 + 11, 11); // SIGSEGV: invalid handler or restorer address.
        }
        // SA_RESTART is meaningful only for syscalls which report EINTR.
        // Rewind the actual syscall instruction and restore its number before
        // saving the interrupted register set for rt_sigreturn.
        if syscall_result == -EINTR && action.flags & 0x1000_0000 != 0 {
            // Architectures may opt into restart for an individual syscall.
            // Otherwise retain EINTR; never turn an unsupported restart into
            // a fabricated fault.
            let _ = arch.restart_syscall(regs, sys, args);
        }
        let Some((stack, frame)) = arch.signal_frame(regs, signal as u64, action.restorer) else {
            finish(128 + 11, 11);
        };
        if !frame.is_empty() && !context.copy_to_user(stack, &frame) {
            finish(128 + 11, 11);
        }
        context.signal_frames.push(SavedSignalFrame {
            regs: *regs,
            blocked_mask: context.process.signals.blocked,
        });
        context.process.signals.blocked |= action.mask;
        if action.flags & SA_NODEFER == 0 {
            context.process.signals.blocked |= 1u64 << (signal - 1);
        }
        context.process.signals.blocked &= !UNBLOCKABLE;
        if action.flags & SA_RESETHAND != 0 {
            context.process.signals.actions[signal as usize - 1] = linux::SignalAction::default();
        }
        arch.setup_signal_handler(regs, signal as u64, action.handler, action.restorer, stack);
        return true; // Linux delivers one handler per return-to-user boundary.
    }
    false
}

fn complete_syscall(
    context: &mut Context,
    regs: &mut UserRegs,
    sys: Sys,
    args: [u64; 6],
    value: i64,
) -> SyscallResult {
    platform().set_syscall_return(regs, value);
    let delivered = deliver_pending(context, regs, value, sys, args);
    SyscallResult {
        value,
        exec: delivered,
    }
}

/// Runs a generic syscall for the current process. Never returns on exit.
pub fn syscall(sys: Sys, args: [u64; 6], regs: &mut UserRegs) -> SyscallResult {
    let Some(context) = current() else {
        return SyscallResult {
            value: -linux::ENOSYS,
            exec: false,
        };
    };
    match sys {
        Sys::Kill => {
            let value = queue_signal(context, args[0] as i32, args[1] as u32);
            return complete_syscall(context, regs, sys, args, value);
        }
        Sys::Tkill => {
            let value = queue_thread_signal(context, args[0] as u32, args[1] as u32);
            return complete_syscall(context, regs, sys, args, value);
        }
        Sys::Tgkill => {
            let tgid = args[0] as u32;
            let tid = args[1] as u32;
            let value = if tgid != tid {
                -ESRCH
            } else {
                queue_thread_signal(context, tid, args[2] as u32)
            };
            return complete_syscall(context, regs, sys, args, value);
        }
        Sys::RtSigreturn => {
            let Some(frame) = context.signal_frames.pop() else {
                return complete_syscall(context, regs, sys, args, -EINVAL);
            };
            context.process.signals.blocked = frame.blocked_mask;
            *regs = frame.regs;
            let _ = deliver_pending(context, regs, 0, sys, [0; 6]);
            return SyscallResult {
                value: 0,
                exec: true,
            };
        }
        Sys::Fork => {
            let value = sys_fork_clone(context, regs, [0; 6]);
            return complete_syscall(context, regs, sys, args, value);
        }
        Sys::Vfork => {
            const SIGCHLD: u64 = 17;
            const CLONE_VM: u64 = 0x0000_0100;
            const CLONE_VFORK: u64 = 0x0000_4000;
            let value = sys_fork_clone(
                context,
                regs,
                [SIGCHLD | CLONE_VM | CLONE_VFORK, 0, 0, 0, 0, 0],
            );
            return complete_syscall(context, regs, sys, args, value);
        }
        Sys::Clone => {
            let value = sys_fork_clone(context, regs, args);
            return complete_syscall(context, regs, sys, args, value);
        }
        Sys::Execve => {
            let result = sys_execve(context, regs, args);
            if result.exec {
                let _ = deliver_pending(context, regs, result.value, sys, args);
                return SyscallResult {
                    value: result.value,
                    exec: true,
                };
            }
            return complete_syscall(context, regs, sys, args, result.value);
        }
        Sys::Wait4 => {
            let value = sys_wait(context, args[0] as i32, args[1], args[2], args[3]);
            return complete_syscall(context, regs, sys, args, value);
        }
        Sys::Waitpid => {
            let value = sys_wait(context, args[0] as i32, args[1], args[2], 0);
            return complete_syscall(context, regs, sys, args, value);
        }
        Sys::Getppid => {
            let (ppid, _, _) = PROC_TABLE.lock().ids(context.process.pid);
            return complete_syscall(context, regs, sys, args, ppid as i64);
        }
        Sys::Getpgrp => {
            let value = PROC_TABLE
                .lock()
                .getpgid(context.process.pid, 0)
                .map_or_else(|error| -error, |pgid| pgid as i64);
            return complete_syscall(context, regs, sys, args, value);
        }
        Sys::Getpgid => {
            let value = PROC_TABLE
                .lock()
                .getpgid(context.process.pid, args[0] as i32)
                .map_or_else(|error| -error, |pgid| pgid as i64);
            return complete_syscall(context, regs, sys, args, value);
        }
        Sys::Setpgid => {
            let value = PROC_TABLE
                .lock()
                .setpgid(context.process.pid, args[0] as i32, args[1] as i32)
                .map_or_else(|error| -error, |_| 0);
            return complete_syscall(context, regs, sys, args, value);
        }
        Sys::Getsid => {
            let value = PROC_TABLE
                .lock()
                .getsid(context.process.pid, args[0] as i32)
                .map_or_else(|error| -error, |sid| sid as i64);
            return complete_syscall(context, regs, sys, args, value);
        }
        Sys::Setsid => {
            let value = PROC_TABLE
                .lock()
                .setsid(context.process.pid)
                .map_or_else(|error| -error, |sid| sid as i64);
            if value >= 0 {
                context.process.controlling_tty = None;
            }
            return complete_syscall(context, regs, sys, args, value);
        }
        _ => {}
    }
    if let Sys::Unknown(number) = sys {
        log("[syscall] unimplemented Linux ");
        log(platform().abi().machine);
        log(" syscall ");
        log_number(number, false);
        log("\n");
    }
    let mut process = core::mem::take(&mut context.process);
    let outcome = linux::dispatch(&mut process, context, sys, args);
    context.process = process;
    match outcome {
        Outcome::Return(value) => complete_syscall(context, regs, sys, args, value),
        Outcome::Exit(code) => finish(code, (code & 0xff) << 8),
    }
}

/// Ends the current process: frees its address space, records exit status,
/// reparents orphans, wakes waiters, and terminates the kernel thread.
fn finish(code: i32, wait_status: i32) -> ! {
    let ptr = CURRENT.load(Ordering::Acquire);
    let mut pid = 0u32;
    if !ptr.is_null() {
        // SAFETY: `CURRENT` belongs exclusively to this running thread.
        let context = unsafe { &mut *ptr };
        pid = context.process.pid;
        // set_tid_address/CLONE_CHILD_CLEARTID: store 0 and wake one waiter,
        // as pthread_join and glibc expect. Failure is ignored, as in Linux.
        let address = context.process.clear_child_tid;
        if address != 0 && context.copy_to_user(address, &0u32.to_le_bytes()) {
            sched::wake_limit(crate::linux::futex_channel(pid, address), 1);
        }
    }
    sched::set_address_space(0);
    if !ptr.is_null() {
        // SAFETY: context was leaked for this thread only; dropping it releases
        // the address-space reference. A vfork parent may still own the root.
        drop(unsafe { Box::from_raw(ptr) });
    }
    if pid != 0 {
        let (user_ticks, system_ticks) = sched::thread_usage(sched::current_id());
        let usage = RUsage {
            user_ticks,
            system_ticks,
        };
        PROC_TABLE.lock().mark_exit(pid, code, wait_status, usage);
    }
    sched::wake(vfork_channel());
    sched::wake(wait_channel());
    sched::exit_current()
}

/// Kills the current process after a fault in user mode.
pub fn kill_current(reason: &str, pc: u64, address: Option<u64>, code: i32) -> ! {
    log("[process] ");
    log(current().map_or("?", |context| context.name.as_str()));
    log(" killed: ");
    log(reason);
    log(" at PC ");
    log_number(pc, true);
    if let Some(address) = address {
        log(", address ");
        log_number(address, true);
    }
    log("\n");
    let signal = if code >= 128 { (code - 128) & 0x7f } else { 11 };
    finish(code, signal)
}

struct Launch {
    pid: u32,
    name: String,
    executable: String,
    args: Vec<String>,
    cwd: Ino,
    image: Vec<u8>,
}

fn fail_pid(pid: u32, message: &str, code: i32) {
    log("[process] ");
    log(message);
    log("\n");
    PROC_TABLE
        .lock()
        .mark_exit(pid, code, (code & 0xff) << 8, RUsage::default());
    sched::wake(wait_channel());
}

/// Thread body: builds the address space, loads the ELF, enters user mode.
fn start(argument: usize) {
    // SAFETY: `spawn` leaked this box for us.
    let launch = unsafe { Box::from_raw(argument as *mut Launch) };
    let arch = platform();
    let abi = arch.abi();
    let mut seed = (arch.uptime_ns() ^ 0x9e37_79b9_7f4a_7c15 ^ ((launch.pid as u64) << 32)) | 1;
    let arg_refs: Vec<&str> = launch.args.iter().map(String::as_str).collect();
    let loaded = match load_elf_into_space(
        &abi,
        &launch.image,
        &arg_refs,
        &["PATH=/bin", "LANG=C.UTF-8", "TERM=vt100", "HOME=/"],
        &mut seed,
        launch.cwd,
    ) {
        Ok(loaded) => loaded,
        Err(ENOEXEC) => {
            return fail_pid(launch.pid, "malformed or unsupported ELF executable", 126);
        }
        Err(_) => return fail_pid(launch.pid, "out of memory", 127),
    };
    let mut process = Process {
        brk_start: loaded.brk,
        brk_end: loaded.brk,
        mmap_top: loaded.mmap_top,
        ..Process::new(launch.pid, &launch.executable)
    };
    process.cwd = launch.cwd;
    let context = Box::new(Context {
        root: loaded.root,
        address_space: Arc::new(SharedAddressSpace { root: loaded.root }),
        tls: 0,
        name: launch.name.clone(),
        process,
        random: seed,
        signal_frames: Vec::new(),
    });
    let regs = arch.fresh_regs(loaded.entry, loaded.stack_pointer);
    let kernel_stack_top = sched::set_address_space(Box::into_raw(context) as usize);
    // SAFETY: the address space is active and fully loaded.
    unsafe { arch.enter_user_regs(&regs, kernel_stack_top) }
}

fn spawn_process(executable: &str, image: Vec<u8>, args: &[&str], cwd: Ino) -> (ThreadId, u32) {
    let short = executable.rsplit('/').next().unwrap_or(executable);
    let pid = NEXT_PID.fetch_add(1, Ordering::Relaxed) as u32;
    let launch = Box::new(Launch {
        pid,
        name: String::from(short),
        executable: String::from(executable),
        args: args.iter().map(|&s| String::from(s)).collect(),
        cwd,
        image,
    });
    let launch_ptr = Box::into_raw(launch);
    let tid = sched::without_interrupts(|| {
        PROC_TABLE.lock().register(pid, 0, pid, pid, 0, true, true);
        crate::tty::set_foreground_group(pid);
        let tid = sched::spawn(short, start, launch_ptr as usize);
        PROC_TABLE.lock().set_thread_id(pid, tid);
        tid
    });
    (tid, pid)
}

/// Runs a user ELF image with explicit arguments and working directory to completion.
pub fn run_with_args(executable: &str, image: Vec<u8>, args: &[&str], cwd: Ino) -> i32 {
    let (tid, pid) = spawn_process(executable, image, args, cwd);
    sched::join(tid);
    PROC_TABLE
        .lock()
        .take_run_exit(pid)
        .map_or(-1, |(code, _)| code)
}

/// Runs a named image with no extra arguments from `/`.
pub fn run(name: &str, image: &[u8]) -> i32 {
    run_with_args(
        &alloc::format!("/bin/{name}"),
        image.to_vec(),
        &[name],
        ROOT,
    )
}

/// Reads an executable from VFS (resolving symlinks and checking `+x`).
fn load_executable(path: &str, cwd: Ino) -> Result<(String, Vec<u8>), i64> {
    vfs::with(|fs| {
        let ino = fs.lookup(cwd, path, true)?;
        let stat = fs.stat(ino)?;
        match &fs.inode(ino)?.node {
            Node::Directory(_) => return Err(EISDIR),
            Node::File(data) => {
                if stat.mode & 0o111 == 0 {
                    return Err(EACCES);
                }
                let abs = if path.starts_with('/') {
                    String::from(path)
                } else {
                    let base = fs.path_of(cwd)?;
                    if base == "/" {
                        alloc::format!("/{path}")
                    } else {
                        alloc::format!("{base}/{path}")
                    }
                };
                Ok((abs, data.clone()))
            }
            _ => Err(EACCES),
        }
    })
    .unwrap_or(Err(ENOSYS))
}

/// Resolves and runs an executable at `path` (or `/bin/<name>`) with `args`.
pub fn run_path(path: &str, args: &[&str], cwd: Ino) -> Result<i32, i64> {
    let initial: Vec<String> = args.iter().map(|&s| String::from(s)).collect();
    let (resolved, final_args, image) = resolve_program(cwd, path, &initial)?;
    let arg_refs: Vec<&str> = final_args.iter().map(String::as_str).collect();
    Ok(run_with_args(&resolved, image, &arg_refs, cwd))
}

fn split_words(input: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut in_word = false;
    for ch in input.chars() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => current.push(ch),
            None if ch == '\'' || ch == '"' => {
                quote = Some(ch);
                in_word = true;
            }
            None if ch == ' ' || ch == '\t' => {
                if in_word {
                    words.push(core::mem::take(&mut current));
                    in_word = false;
                }
            }
            None => {
                current.push(ch);
                in_word = true;
            }
        }
    }
    if in_word {
        words.push(current);
    }
    words
}

fn resolve_command_path(name: &str) -> String {
    if name.contains('/') {
        String::from(name)
    } else {
        alloc::format!("/bin/{name}")
    }
}

fn list_bin_programs() {
    log("Programs in /bin:");
    let names: Vec<String> = vfs::with(|fs| {
        let Ok(bin) = fs.lookup(ROOT, "/bin", true) else {
            return Vec::new();
        };
        let Ok(entries) = fs.entries(bin) else {
            return Vec::new();
        };
        entries
            .into_iter()
            .filter(|e| e.name != "." && e.name != "..")
            .map(|e| e.name)
            .collect()
    })
    .unwrap_or_default();
    for name in names {
        log(" ");
        log(&name);
    }
    log("\n");
}

/// Tries to run `command` from `/bin/<command>` (or as a path containing `/`)
/// with parsed arguments from `arguments`. Returns `None` if no such file exists.
pub fn try_exec(command: &str, arguments: &str) -> Option<i32> {
    if !is_initialized() {
        return None;
    }
    let cwd = crate::fileshell::cwd();
    let lookup_path = resolve_command_path(command);
    let extra = split_words(arguments);
    let mut args = Vec::with_capacity(1 + extra.len());
    args.push(String::from(command));
    args.extend(extra);
    let (resolved, final_args, image) = match resolve_program(cwd, &lookup_path, &args) {
        Ok(loaded) => loaded,
        Err(ENOENT) => return None,
        Err(EISDIR) => {
            log(command);
            log(": Is a directory\n");
            return Some(126);
        }
        Err(_) => {
            log(command);
            log(": Permission denied\n");
            return Some(126);
        }
    };
    let arg_refs: Vec<&str> = final_args.iter().map(String::as_str).collect();
    Some(run_with_args(&resolved, image, &arg_refs, cwd))
}

/// Terminal command `run <program> [args...]`; returns false for other commands.
pub fn command(command: &str, arguments: &str) -> bool {
    if command != "run" {
        return false;
    }
    let words = split_words(arguments);
    let Some(program) = words.first() else {
        list_bin_programs();
        log("Usage: run <program> [args...]\n");
        return true;
    };
    let cwd = crate::fileshell::cwd();
    let lookup_path = resolve_command_path(program);
    let (resolved, final_args, image) = match resolve_program(cwd, &lookup_path, &words) {
        Ok(loaded) => loaded,
        Err(ENOENT) => {
            log("run: ");
            log(program);
            log(": No such file or directory\n");
            list_bin_programs();
            log("Usage: run <program> [args...]\n");
            return true;
        }
        Err(_) => {
            log("run: ");
            log(program);
            log(": not executable\n");
            return true;
        }
    };
    let arg_refs: Vec<&str> = final_args.iter().map(String::as_str).collect();
    let code = run_with_args(&resolved, image, &arg_refs, cwd);
    log("[exit code ");
    log_number(code as u32 as u64 & 0xff, false);
    log("]\n");
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamic_interpreter_and_main_image_ranges_must_not_overlap() {
        let main_image = crate::elf::tests::tiny(crate::elf::EM_X86_64, true, 2);
        let loader_image = crate::elf::tests::tiny(crate::elf::EM_X86_64, true, 3);
        let main = elf::parse(&main_image, elf::EM_X86_64, true, 0, 1 << 47).unwrap();
        let loader_same = elf::parse(&loader_image, elf::EM_X86_64, true, 0, 1 << 47).unwrap();
        let loader_separate =
            elf::parse(&loader_image, elf::EM_X86_64, true, 0x20_0000, 1 << 47).unwrap();

        assert!(elf_images_overlap(&main, &loader_same));
        assert!(!elf_images_overlap(&main, &loader_separate));
        assert!(elf_image_overlaps_range(&main, 0x40_0000, 0x40_3000));
        assert!(!elf_image_overlaps_range(&main, 0x50_0000, 0x51_0000));
    }

    #[test]
    fn splits_words_and_quotes() {
        assert_eq!(split_words(""), Vec::<String>::new());
        assert_eq!(split_words("  -l   /etc "), ["-l", "/etc"]);
        assert_eq!(
            split_words(r#"echo "hola mundo" 'ñ €'"#),
            ["echo", "hola mundo", "ñ €"]
        );
    }

    #[test]
    fn loads_executables_from_vfs() {
        vfs::init(|| 0);
        vfs::with(|fs| {
            fs.write_file("/bin/real", b"\x7fELF", 0o755).unwrap();
            fs.write_file("/bin/plain", b"txt", 0o644).unwrap();
            fs.symlink(ROOT, "real", "/bin/alias").unwrap();
        });
        assert_eq!(load_executable("/bin/alias", ROOT).unwrap().0, "/bin/alias");
        assert_eq!(load_executable("/bin/plain", ROOT).err(), Some(EACCES));
        assert_eq!(load_executable("/bin", ROOT).err(), Some(EISDIR));
        assert_eq!(load_executable("/bin/nope", ROOT).err(), Some(ENOENT));
    }

    #[test]
    fn parses_shebangs_and_resolves_scripts() {
        assert_eq!(
            parse_shebang(b"#!/bin/sh\necho hi"),
            Some(("/bin/sh", None))
        );
        assert_eq!(
            parse_shebang(b"#! /bin/ironbox echo \r\n"),
            Some(("/bin/ironbox", Some("echo")))
        );
        assert_eq!(parse_shebang(b"#!   \n"), None);
        assert_eq!(parse_shebang(b"\x7fELF"), None);

        vfs::init(|| 0);
        vfs::with(|fs| {
            fs.write_file("/bin/interp", b"\x7fELF", 0o755).unwrap();
            fs.write_file("/tmp/run.sh", b"#!/bin/interp -x\n", 0o755)
                .unwrap();
        });
        let (path, argv, bin) = resolve_program(
            ROOT,
            "/tmp/run.sh",
            &[String::from("s"), String::from("a1")],
        )
        .unwrap();
        assert_eq!(path, "/bin/interp");
        assert_eq!(argv, ["/bin/interp", "-x", "/tmp/run.sh", "a1"]);
        assert_eq!(bin, b"\x7fELF");
    }

    #[test]
    fn wait_options_accept_exit_stop_continue_and_nohang_events() {
        assert_eq!(validate_wait_options(0), Ok(()));
        assert_eq!(validate_wait_options(1), Ok(()));
        assert_eq!(validate_wait_options(2), Ok(()));
        assert_eq!(validate_wait_options(8), Ok(()));
        assert_eq!(validate_wait_options(1 | 2 | 8), Ok(()));
        assert_eq!(validate_wait_options(0x4000_0000), Err(ENOSYS));
        assert_eq!(validate_wait_options(4), Err(EINVAL));
    }

    #[test]
    fn process_table_reports_stopped_and_continued_wait_events_once() {
        let mut table = ProcTable::new();
        table.register(10, 0, 10, 10, 1, true, true);
        table.register(11, 10, 10, 10, 2, false, true);

        assert!(table.stop(11, 20));
        assert_eq!(
            table.find_wait_event(10, 10, -1, 2),
            Ok(Some(WaitEvent::Stopped {
                pid: 11,
                signal: 20
            }))
        );
        assert_eq!(
            table.consume_wait_event(
                10,
                WaitEvent::Stopped {
                    pid: 11,
                    signal: 20
                }
            ),
            Some(0)
        );
        assert_eq!(table.find_wait_event(10, 10, -1, 2), Ok(None));

        let tids = table.signal_targets(10, 11, 18).unwrap();
        assert_eq!(tids, alloc::vec![2]);
        assert!(!table.is_stopped(11));
        assert_eq!(
            table.find_wait_event(10, 10, -1, 8),
            Ok(Some(WaitEvent::Continued { pid: 11 }))
        );
        assert_eq!(
            table.consume_wait_event(10, WaitEvent::Continued { pid: 11 }),
            Some(0)
        );
        assert_eq!(table.find_wait_event(10, 10, -1, 8), Ok(None));
    }

    #[test]
    fn rusage_serializes_timeval_for_32_and_64_bit_abis() {
        let usage = RUsage {
            user_ticks: 125,
            system_ticks: 25,
        };
        let bytes64 = encode_rusage(usage, 8, 100);
        assert_eq!(bytes64.len(), 144);
        assert_eq!(u64::from_le_bytes(bytes64[0..8].try_into().unwrap()), 1);
        assert_eq!(
            u64::from_le_bytes(bytes64[8..16].try_into().unwrap()),
            250_000
        );
        assert_eq!(u64::from_le_bytes(bytes64[16..24].try_into().unwrap()), 0);
        assert_eq!(
            u64::from_le_bytes(bytes64[24..32].try_into().unwrap()),
            250_000
        );
        let bytes32 = encode_rusage(usage, 4, 100);
        assert_eq!(bytes32.len(), 72);
        assert_eq!(u32::from_le_bytes(bytes32[0..4].try_into().unwrap()), 1);
        assert_eq!(
            u32::from_le_bytes(bytes32[4..8].try_into().unwrap()),
            250_000
        );
        assert_eq!(u32::from_le_bytes(bytes32[8..12].try_into().unwrap()), 0);
        assert_eq!(
            u32::from_le_bytes(bytes32[12..16].try_into().unwrap()),
            250_000
        );
    }

    #[test]
    fn wait_event_status_matches_linux_stop_continue_encoding() {
        assert_eq!(
            WaitEvent::Stopped { pid: 9, signal: 20 }.status(),
            (20 << 8) | 0x7f
        );
        assert_eq!(WaitEvent::Continued { pid: 9 }.status(), 0xffff);
        assert_eq!(
            WaitEvent::Exited {
                pid: 9,
                status: 7 << 8,
                tid: 4,
                rusage: RUsage::default(),
            }
            .status(),
            7 << 8
        );
    }

    #[test]
    fn process_groups_and_sessions_enforce_parent_and_session_rules() {
        let mut table = ProcTable::new();
        table.register(10, 0, 10, 10, 1, true, true);
        table.register(11, 10, 10, 10, 2, false, true);
        table.register(12, 10, 10, 10, 3, false, true);

        assert_eq!(table.getpgid(10, 0), Ok(10));
        assert_eq!(table.getsid(10, 0), Ok(10));
        assert_eq!(table.getpgid(10, 999), Err(ESRCH));
        assert_eq!(table.getpgid(10, -1), Err(EINVAL));
        assert_eq!(table.getsid(10, -1), Err(EINVAL));

        // The parent can move an un-execed child to a new group or an
        // existing group in the same session.
        assert_eq!(table.setpgid(10, 11, 11), Ok(()));
        assert_eq!(table.getpgid(10, 11), Ok(11));
        assert_eq!(table.setpgid(10, 12, 11), Ok(()));
        assert_eq!(table.getpgid(10, 12), Ok(11));

        // Once the child has execed, its parent can no longer move it.
        table.mark_exec(11);
        assert_eq!(table.setpgid(10, 11, 0), Err(EACCES));

        // A session leader cannot change its process group.
        assert_eq!(table.setpgid(10, 10, 11), Err(EPERM));

        // A process that is not a group leader can start a new session.
        assert_eq!(table.setsid(12), Ok(12));
        assert_eq!(table.setsid(12), Err(EPERM));
        assert_eq!(table.setpgid(10, 12, 11), Err(EPERM));
        assert_eq!(table.getpgid(10, 12), Err(EPERM));
        assert_eq!(table.getsid(10, 12), Err(EPERM));
        assert_eq!(table.setsid(10), Err(EPERM));
    }

    #[test]
    fn vfork_parent_is_released_only_after_exec_or_exit() {
        let mut table = ProcTable::new();
        table.register(10, 0, 10, 10, 1, true, true);
        table.register(11, 10, 10, 10, 2, false, false);
        assert!(!table.vfork_done(11));
        table.mark_exec(11);
        assert!(table.vfork_done(11));

        table.register(12, 10, 10, 10, 3, false, false);
        assert!(!table.vfork_done(12));
        table.mark_exit(12, 0, 0, RUsage::default());
        assert!(table.vfork_done(12));

        // Unknown/removed children no longer keep a parent asleep.
        assert!(table.vfork_done(999));
    }

    #[test]
    fn foreground_terminal_group_must_be_live_and_in_callers_session() {
        let mut table = ProcTable::new();
        table.register(10, 0, 10, 10, 1, true, true);
        table.register(11, 10, 11, 10, 2, false, true);
        table.register(20, 0, 20, 20, 3, true, true);
        assert_eq!(table.foreground_group_allowed(10, 11), Ok(()));
        assert_eq!(table.foreground_group_allowed(10, 20), Err(EPERM));
        assert_eq!(table.foreground_group_allowed(10, 99), Err(EPERM));
        assert_eq!(table.foreground_group_allowed(10, 0), Err(EINVAL));
        table.entries[1].state = ProcState::Zombie {
            exit_code: 0,
            wait_status: 0,
            rusage: RUsage::default(),
        };
        assert_eq!(table.foreground_group_allowed(10, 11), Err(EPERM));
    }

    #[test]
    fn process_table_queues_process_group_signals_and_respects_masks() {
        let mut table = ProcTable::new();
        table.register(10, 0, 10, 10, 1, true, true);
        table.register(11, 10, 10, 10, 2, false, true);
        table.register(12, 10, 20, 10, 3, false, true);

        let tids = table.signal_targets(10, 0, 10).unwrap();
        assert_eq!(tids, alloc::vec![1, 2]);
        assert!(table.has_unblocked_signals(10, 0, 0));
        assert!(!table.has_unblocked_signals(11, 1 << 9, 0));
        assert!(table.has_unblocked_signals(11, 0, 0));
        assert_eq!(table.take_unblocked_signals(11, 1 << 9), 0);
        assert_eq!(table.take_unblocked_signals(11, 0), 1 << 9);
        assert!(!table.has_unblocked_signals(11, 0, 0));
        assert_eq!(table.take_unblocked_signals(10, 0), 1 << 9);

        assert_eq!(table.signal_targets(10, -20, 12).unwrap(), alloc::vec![3]);
        assert_eq!(table.take_unblocked_signals(12, 0), 1 << 11);
        assert_eq!(table.signal_targets(10, 99, 12), Err(ESRCH));
        assert_eq!(table.signal_targets(10, 11, 65), Err(EINVAL));
    }

    #[test]
    fn process_table_waits_and_reparents_orphans() {
        let mut t = ProcTable::new();
        t.register(10, 0, 10, 10, 1, true, true);
        t.register(11, 10, 10, 10, 2, false, true);
        t.register(12, 10, 20, 10, 3, false, true);
        assert_eq!(t.ids(11), (10, 10, 10));
        assert_eq!(t.find_waitable(10, 10, -1), Ok(None));
        assert_eq!(t.find_waitable(11, 10, -1), Err(ECHILD));

        t.mark_exit(
            11,
            7,
            7 << 8,
            RUsage {
                user_ticks: 25,
                system_ticks: 3,
            },
        );
        assert_eq!(t.find_waitable(10, 10, 12), Ok(None));
        assert_eq!(t.find_waitable(10, 10, 11), Ok(Some((11, 7 << 8, 2))));
        assert_eq!(
            t.find_wait_event(10, 10, 11, 0),
            Ok(Some(WaitEvent::Exited {
                pid: 11,
                status: 7 << 8,
                tid: 2,
                rusage: RUsage {
                    user_ticks: 25,
                    system_ticks: 3
                },
            }))
        );
        // Looking at the zombie does not consume it; only a successful wait reaps it.
        assert_eq!(t.find_waitable(10, 10, 11), Ok(Some((11, 7 << 8, 2))));
        assert_eq!(t.reap(10, 11), Some(2));
        assert_eq!(t.find_waitable(10, 10, 11), Err(ECHILD));
        // Only child 12 remains, in pgid 20.
        assert_eq!(t.find_waitable(10, 10, -20), Ok(None));
        // If parent 10 exits while child 12 is still running, 12 becomes auto-reap orphan.
        t.mark_exit(10, 0, 0, RUsage::default());
        assert_eq!(t.take_run_exit(10), Some((0, 1)));
        t.mark_exit(12, 3, 3 << 8, RUsage::default());
        assert!(t.entries.is_empty());
    }
}
