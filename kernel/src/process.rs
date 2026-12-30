//! User processes, architecture independent: ELF loading, the initial Linux
//! stack, validated user-memory access, exit and fault handling, and execution
//! of ELF binaries from the file system (`/bin` or explicit paths). Each
//! architecture implements [`Platform`] (page tables, entering user mode,
//! console, arch initramfs) and maps its own syscall numbers to [`linux::Sys`].

extern crate alloc;

mod exec;
mod signals;
mod table;

use crate::cred::Cred;
use exec::*;
pub use signals::*;
use table::*;

use crate::elf;
use crate::errno::*;
pub use crate::linux::SignalInfo;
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
const MAX_EXEC_ARGS: usize = 4096;
/// Bytes of all the argument (or environment) strings together: with both
/// at the limit they still fit the 1 MiB stack of the 32-bit and ARM programs.
const MAX_EXEC_BYTES: usize = 256 * 1024;
const MAX_EXEC_STR: usize = 128 * 1024;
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
    /// Calls `visit(page, PAGE_* flags)` for the user pages in `start..end`.
    fn user_pages(&self, _root: u64, _start: u64, _end: u64, _visit: &mut dyn FnMut(u64, u8)) {}
    fn abi(&self) -> Abi;
    /// Architecture-specific cpio archive unpacked over the common initramfs
    /// (`/bin`), packed by `tools/user_build.rs`.
    fn initramfs(&self) -> &'static [u8] {
        &[]
    }
    /// Called once, when nothing reads `initramfs` any more.
    fn release_initramfs(&self) {}
    /// Usable and free physical memory in bytes, for `sysinfo`.
    fn memory_bytes(&self) -> (u64, u64) {
        (0, 0)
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
    fn protect_user(
        &self,
        root: u64,
        address: u64,
        readable: bool,
        writable: bool,
        executable: bool,
    );
    /// Unmaps a page and frees its frame.
    fn unmap_user(&self, root: u64, address: u64);
    /// Physical address behind a user address, checking user (and write) access.
    fn user_translate(&self, root: u64, address: u64, write: bool) -> Option<u64>;
    /// Whether a user page has a mapping, regardless of its protection bits
    /// (a PROT_NONE page is mapped but not present).
    fn user_mapped(&self, root: u64, address: u64) -> bool;
    /// Reserves an anonymous range. The default maps zeroed pages eagerly;
    /// x86-64 leaves them not present and materialises them on fault.
    fn reserve_user(
        &self,
        root: u64,
        address: u64,
        length: u64,
        readable: bool,
        writable: bool,
        executable: bool,
    ) -> bool {
        if !map_zeroed_in(root, address, length, true, false) {
            return false;
        }
        let mut page = address & !(PAGE - 1);
        while page < address.saturating_add(length) {
            self.protect_user(root, page, readable, writable, executable);
            page += PAGE;
        }
        true
    }
    /// Materialises a demand-zero page after a user fault.
    fn user_fault(&self, _root: u64, _address: u64, _write: bool, _execute: bool) -> bool {
        false
    }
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
    /// Current user stack pointer, so SA_ONSTACK can tell whether the handler
    /// is already running on the alternate stack.
    fn stack_pointer(&self, regs: &UserRegs) -> u64;
    /// Builds the ABI-specific signal frame. With `info` the handler is an
    /// SA_SIGINFO one and receives `siginfo_t` and `ucontext_t` pointers; with
    /// `alt_stack` the frame goes on that alternate stack.
    fn signal_frame(
        &self,
        regs: &UserRegs,
        signal: u64,
        restorer: u64,
        info: Option<SignalInfo>,
        alt_stack: Option<linux::AltStack>,
    ) -> Option<SignalFrame>;
    /// Rewrites the saved user registers to enter the signal handler.
    fn setup_signal_handler(
        &self,
        regs: &mut UserRegs,
        signal: u64,
        handler: u64,
        restorer: u64,
        frame: &SignalFrame,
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
    arch.release_initramfs();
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

/// Clock for file times: the date, or the time since boot while it is unknown.
fn clock() -> u64 {
    let arch = *PLATFORM.lock();
    let uptime = arch.map_or(0, |arch| arch.uptime_ns());
    crate::rtc::now_ns(uptime).unwrap_or(uptime)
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
    /// True when the handler was entered on the alternate signal stack.
    alt_stack: bool,
}

/// Frame built for a signal handler. `bytes` are copied at `stack`; `info`
/// and `context` are the `siginfo_t`/`ucontext_t` addresses (0 without
/// SA_SIGINFO). `siginfo` says which calling convention to set up.
pub struct SignalFrame {
    pub stack: u64,
    pub bytes: Vec<u8>,
    pub info: u64,
    pub context: u64,
    pub siginfo: bool,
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
    /// `(pid, blocked, ignored)` while a generic syscall runs: `process` is
    /// moved out of the context for `linux::dispatch`, and blocking calls
    /// (pipes, PTYs) must still see the caller's signal state to return
    /// `EINTR`. `None` outside `linux::dispatch`.
    signal_view: Option<(u32, u64, u64)>,
    /// What stands in for `process` while a syscall holds it, kept so that
    /// every syscall does not allocate a fresh set of shared tables.
    spare: Option<Process>,
}

static CURRENT: AtomicPtr<Context> = AtomicPtr::new(core::ptr::null_mut());
static NEXT_PID: AtomicU64 = AtomicU64::new(1);
static WAIT_EVENT: AtomicU64 = AtomicU64::new(0);
static PROCESS_STATE_EVENT: AtomicU64 = AtomicU64::new(0);
static VFORK_EVENT: AtomicU64 = AtomicU64::new(0);
/// What `/proc/<pid>` shows of a process.
pub struct ProcInfo {
    pub cred: Arc<Cred>,
    pub ppid: u32,
    pub pgid: u32,
    pub sid: u32,
    pub zombie: bool,
    pub thread_id: ThreadId,
    pub exe: String,
    pub cmdline: String,
    pub dead: (u64, u64),
    pub children: (u64, u64),
}

/// Records a thread's new credentials where other processes look them up.
pub fn set_cred(pid: u32, cred: &Arc<Cred>) {
    PROC_TABLE.lock().set_cred(pid, cred);
}

pub fn info(pid: u32) -> Option<ProcInfo> {
    PROC_TABLE.lock().info(pid)
}

/// Thread-group leaders, for the `/proc` listing.
pub fn pids() -> Vec<u32> {
    PROC_TABLE.lock().leaders()
}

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

/// Materialises a demand-zero page for the running process. Returns false when
/// the fault is a real protection violation, so the caller kills the process.
pub fn handle_user_fault(address: u64, write: bool, execute: bool) -> bool {
    let Some(context) = current() else {
        return false;
    };
    if !platform().user_fault(context.root, address, write, execute) {
        return false;
    }
    context.process.minflt = context.process.minflt.saturating_add(1);
    context.process.resident_pages = context.process.resident_pages.saturating_add(1);
    context.process.peak_pages = context
        .process
        .peak_pages
        .max(context.process.resident_pages);
    true
}

pub const PAGE_READ: u8 = 1;
pub const PAGE_WRITE: u8 = 2;
pub const PAGE_EXEC: u8 = 4;
/// The page has a physical frame.
pub const PAGE_RESIDENT: u8 = 8;

/// Pages of `start..start + length` that hold a frame.
fn resident_in(root: u64, start: u64, length: u64) -> u64 {
    let mut count = 0;
    let end = start.saturating_add(length);
    platform().user_pages(root, start & !(PAGE - 1), end, &mut |_, flags| {
        count += u64::from(flags & PAGE_RESIDENT != 0);
    });
    count
}

/// Maps the missing pages of a range with zeroed frames; on failure the pages
/// it mapped are released again.
fn map_zeroed_in(root: u64, address: u64, length: u64, writable: bool, executable: bool) -> bool {
    let arch = platform();
    let mut page = address & !(PAGE - 1);
    let Some(end) = address.checked_add(length) else {
        return false;
    };
    let mut mapped: alloc::vec::Vec<u64> = alloc::vec::Vec::new();
    while page < end {
        if arch.user_translate(root, page, false).is_none() {
            let frame = mapped
                .try_reserve(1)
                .ok()
                .and_then(|()| arch.allocate_frame());
            let ok = frame.is_some_and(|frame| {
                // SAFETY: fresh frame reached through the direct map.
                unsafe { core::ptr::write_bytes(arch.phys_to_virt(frame), 0, PAGE as usize) };
                let ok = arch.map_user(root, page, frame, writable, executable);
                if !ok {
                    arch.free_frame(frame);
                }
                ok
            });
            if !ok {
                for page in mapped {
                    arch.unmap_user(root, page);
                }
                return false;
            }
            mapped.push(page);
        }
        page += PAGE;
    }
    true
}

/// Copies between kernel and user memory, page by page. `write` checks
/// user write permission; initial ELF loading bypasses it.
/// `user_translate` that first materialises a reserved (demand-zero) page, so
/// kernel accesses see the same memory a user access would.
fn translate_or_fault(root: u64, address: u64, write: bool) -> Option<u64> {
    let arch = platform();
    arch.user_translate(root, address, write).or_else(|| {
        if !arch.user_fault(root, address, write, false) {
            return None;
        }
        arch.user_translate(root, address, write)
    })
}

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
        let Some(physical) = translate_or_fault(root, at, write) else {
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
        let mut page = address & !(PAGE - 1);
        let end = address.saturating_add(length);
        let mut fresh = 0u64;
        while page < end {
            if platform().user_translate(self.root, page, false).is_none() {
                fresh += 1;
            }
            page += PAGE;
        }
        if !map_zeroed_in(self.root, address, length, writable, executable) {
            return false;
        }
        self.process.minflt = self.process.minflt.saturating_add(fresh);
        self.process.resident_pages = self.process.resident_pages.saturating_add(fresh);
        self.process.peak_pages = self.process.peak_pages.max(self.process.resident_pages);
        true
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

    fn reserve_anonymous(
        &mut self,
        address: u64,
        length: u64,
        readable: bool,
        writable: bool,
        executable: bool,
    ) -> bool {
        let before = resident_in(self.root, address, length);
        if !platform().reserve_user(self.root, address, length, readable, writable, executable) {
            return false;
        }
        // Eager architectures give the range frames here; x86-64 does not.
        let fresh = resident_in(self.root, address, length).saturating_sub(before);
        self.process.resident_pages = self.process.resident_pages.saturating_add(fresh);
        self.process.peak_pages = self.process.peak_pages.max(self.process.resident_pages);
        true
    }

    fn unmap(&mut self, address: u64, length: u64) {
        let arch = platform();
        let mut page = address & !(PAGE - 1);
        // Counted by frame, so PROT_NONE pages are subtracted too.
        let removed = resident_in(self.root, address, length);
        while page < address.saturating_add(length) {
            arch.unmap_user(self.root, page);
            page += PAGE;
        }
        self.process.resident_pages = self.process.resident_pages.saturating_sub(removed);
    }

    fn protect(
        &mut self,
        address: u64,
        length: u64,
        readable: bool,
        writable: bool,
        executable: bool,
    ) -> bool {
        let arch = platform();
        let start = address & !(PAGE - 1);
        let Some(end) = address.checked_add(length) else {
            return false;
        };
        let mut page = start;
        while page < end {
            if !self.user_mapped(page) {
                return false;
            }
            page += PAGE;
        }
        let mut page = start;
        while page < end {
            arch.protect_user(self.root, page, readable, writable, executable);
            page += PAGE;
        }
        true
    }

    fn user_mapped(&self, address: u64) -> bool {
        platform().user_mapped(self.root, address)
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

    fn memory_bytes(&self) -> (u64, u64) {
        platform().memory_bytes()
    }
    fn user_pages(&self, visit: &mut dyn FnMut(u64, u8)) {
        platform().user_pages(self.root, 0, u64::MAX, visit);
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

    fn stack_size(&self) -> u64 {
        platform().abi().stack_size
    }

    fn stat_layout(&self) -> StatLayout {
        platform().abi().stat
    }

    fn physical_address(&self, address: u64) -> Option<u64> {
        translate_or_fault(self.root, address, false)
    }

    fn signal_pending(&self) -> bool {
        // Outside `linux::dispatch` there is no snapshot to consult; the
        // syscall path records `(pid, blocked, ignored)` before moving the
        // process state out of the context.
        let Some((pid, blocked, ignored)) = self.signal_view else {
            return false;
        };
        PROC_TABLE
            .lock()
            .has_unblocked_signals(pid, blocked, ignored)
    }
}

pub(super) fn log(text: &str) {
    // Kernel diagnostics bypass the TTY's OPOST, so add the carriage return
    // that a terminal needs before every newline.
    let mut line = Vec::with_capacity(text.len() + 8);
    for &byte in text.as_bytes() {
        if byte == b'\n' {
            line.push(b'\r');
        }
        line.push(byte);
    }
    platform().console_write(&line);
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
/// Temporary: prints a decimal number on the console.
fn sys_fork_clone(context: &mut Context, regs: &UserRegs, args: [u64; 6]) -> i64 {
    const SIGCHLD: u64 = 17;
    const CLONE_VM: u64 = 0x0000_0100;
    const CLONE_FS: u64 = 0x0000_0200;
    const CLONE_FILES: u64 = 0x0000_0400;
    const CLONE_SIGHAND: u64 = 0x0000_0800;
    const CLONE_VFORK: u64 = 0x0000_4000;
    const CLONE_THREAD: u64 = 0x0001_0000;
    const CLONE_SETTLS: u64 = 0x0008_0000;
    const CLONE_PARENT_SETTID: u64 = 0x0010_0000;
    const CLONE_CHILD_CLEARTID: u64 = 0x0020_0000;
    const CLONE_CHILD_SETTID: u64 = 0x0100_0000;
    const CLONE_SYSVSEM: u64 = 0x0004_0000;
    // glibc's fork() passes CHILD_SETTID | CHILD_CLEARTID | SIGCHLD.
    const SUPPORTED: u64 =
        SIGCHLD | CLONE_SETTLS | CLONE_PARENT_SETTID | CLONE_CHILD_SETTID | CLONE_CHILD_CLEARTID;
    /// The flag set a POSIX thread shares with its group.
    const THREAD_FLAGS: u64 =
        CLONE_VM | CLONE_FS | CLONE_FILES | CLONE_SIGHAND | CLONE_THREAD | CLONE_SYSVSEM;
    const VFORK_FLAGS: u64 = CLONE_VM | CLONE_VFORK;

    let [flags, stack, ptid, ctid, tls, _] = args;
    let is_thread = flags & CLONE_THREAD != 0;
    let is_vfork = !is_thread && flags & VFORK_FLAGS == VFORK_FLAGS;
    if is_vfork {
        // Linux vfork: share memory and block the parent until execve or exit.
        // Descriptor tables remain private; other clone flags are not accepted.
        if flags & !(VFORK_FLAGS | SIGCHLD) != 0 || (flags & 0xff != 0 && flags & 0xff != SIGCHLD) {
            return -ENOSYS;
        }
    } else if is_thread {
        // A thread must share the address space and signal handlers with its
        // group, exactly as Linux enforces.
        if flags & (CLONE_VM | CLONE_SIGHAND) != (CLONE_VM | CLONE_SIGHAND) {
            return -EINVAL;
        }
        if flags & !(THREAD_FLAGS | SUPPORTED) != 0
            || (flags & 0xff != 0 && flags & 0xff != SIGCHLD)
        {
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
    let shares_space = is_vfork || is_thread;
    let child_root = if shares_space {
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
        if translate_or_fault(child_root, stack - 1, true).is_none() {
            if !shares_space {
                arch.destroy_address_space(child_root);
            }
            return -EFAULT;
        }
        arch.set_child_stack(&mut child_regs, stack);
    }
    let child_tls = if flags & CLONE_SETTLS != 0 {
        let Some(base) = arch.apply_clone_tls(child_root, &mut child_regs, tls) else {
            if !shares_space {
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
        if !shares_space {
            arch.destroy_address_space(child_root);
        }
        return -EFAULT;
    }
    if flags & (CLONE_CHILD_SETTID | CLONE_CHILD_CLEARTID) != 0
        && (ctid == 0 || translate_or_fault(child_root, ctid, true).is_none())
    {
        if !shares_space {
            arch.destroy_address_space(child_root);
        }
        return -EFAULT;
    }
    if flags & CLONE_CHILD_SETTID != 0
        && !transfer_in(child_root, ctid, 4, true, |target, offset, size| {
            // SAFETY: validated writable user frame in child space.
            unsafe { core::ptr::copy_nonoverlapping(tid_bytes[offset..].as_ptr(), target, size) }
        })
    {
        // A thread or vfork child runs on the parent's live address space.
        if !shares_space {
            arch.destroy_address_space(child_root);
        }
        return -EFAULT;
    }

    let parent_pid = context.process.pid;
    let parent_tgid = context.process.tgid;
    let (ppid, pgid, sid) = PROC_TABLE.lock().ids(parent_pid);
    let child_tgid = if is_thread { parent_tgid } else { child_pid };
    let child_process = Process {
        cred: context.process.cred.clone(),
        pid: child_pid,
        tgid: child_tgid,
        mm: if is_thread {
            context.process.mm.clone()
        } else {
            Arc::new(SpinLock::new(*context.process.mm.lock()))
        },
        exit_code: None,
        files: if flags & CLONE_FILES != 0 {
            context.process.files.clone()
        } else {
            Arc::new(SpinLock::new(context.process.files.lock().clone()))
        },
        fs: if flags & CLONE_FS != 0 {
            context.process.fs.clone()
        } else {
            let copy = context.process.fs.lock().clone();
            Arc::new(SpinLock::new(copy))
        },
        executable: context.process.executable.clone(),
        controlling_tty: context.process.controlling_tty,
        signals: {
            let mut signals = context.process.signals.clone();
            // A fork child never starts inside a handler on the alternate stack.
            signals.alt_stack_depth = 0;
            if flags & CLONE_SIGHAND == 0 {
                signals.unshare_actions();
            }
            signals
        },
        sandbox: context.process.sandbox.clone(),
        clear_child_tid: if flags & CLONE_CHILD_CLEARTID != 0 {
            ctid
        } else {
            0
        },
        // A forked copy faults every page back in; a vfork child shares the
        // parent's space and starts with no resident pages of its own.
        minflt: if shares_space {
            0
        } else {
            context.process.resident_pages
        },
        majflt: 0,
        resident_pages: if shares_space {
            0
        } else {
            context.process.resident_pages
        },
        peak_pages: if shares_space {
            0
        } else {
            context.process.resident_pages
        },
    };
    let child_name = context.name.clone();
    let child_address_space = if shares_space {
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
        signal_view: None,
        spare: None,
    });
    let launch = Box::into_raw(Box::new(ForkLaunch {
        context: child_context,
        regs: child_regs,
    }));
    sched::without_interrupts(|| {
        if is_thread {
            PROC_TABLE
                .lock()
                .register_thread(child_pid, child_tgid, ppid, pgid, sid, 0);
        } else {
            PROC_TABLE
                .lock()
                .register(child_pid, parent_pid, pgid, sid, 0, false, !is_vfork);
        }
        let tid = sched::spawn(&child_name, start_fork, launch as usize);
        PROC_TABLE.lock().set_thread_id(child_pid, tid);
    });
    if is_vfork {
        sched::wait_until(vfork_channel(), || PROC_TABLE.lock().vfork_done(child_pid));
    }
    child_pid as i64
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
    write_long(&mut bytes, 4, usage.max_rss_kb);
    write_long(&mut bytes, 8, usage.minflt);
    write_long(&mut bytes, 9, usage.majflt);
    bytes
}

fn sys_wait(
    context: &mut Context,
    target_pid: i32,
    wstatus_ptr: u64,
    options: u64,
    rusage: u64,
) -> i64 {
    if let Err(error) = validate_wait_options(options) {
        return -error;
    }
    let event = match next_wait_event(context, target_pid, options) {
        Ok(Some(event)) => event,
        Ok(None) => return 0,
        Err(error) => return -error,
    };
    let wait_status = event.status();
    // A bad status or rusage pointer must leave an exited child waitable.
    if wstatus_ptr != 0 && !context.copy_to_user(wstatus_ptr, &wait_status.to_le_bytes()) {
        return -EFAULT;
    }
    if !write_wait_usage(context, event, rusage) {
        return -EFAULT;
    }
    finish_wait(context, event, event.pid() as i64)
}

/// `waitid(idtype, id, siginfo, options, rusage)`.
fn sys_waitid(context: &mut Context, args: [u64; 6]) -> i64 {
    const WNOHANG: u64 = 1;
    const WSTOPPED: u64 = 2;
    const WEXITED: u64 = 4;
    const WCONTINUED: u64 = 8;
    const WNOWAIT: u64 = 0x0100_0000;
    let [kind, id, info, options, rusage, _] = args;
    let events = options & (WSTOPPED | WEXITED | WCONTINUED);
    if events == 0 || options & !(events | WNOHANG | WNOWAIT) != 0 {
        return -EINVAL;
    }
    // shortcut: no P_PIDFD (3), add it when pidfd_open exists.
    let target = match (kind, id as i32) {
        (0, _) => -1,
        (1, pid) if pid > 0 => pid,
        (2, group) if group >= 0 => -group,
        _ => return -EINVAL,
    };
    let mut wanted = options & (WNOHANG | WSTOPPED | WCONTINUED);
    if options & WEXITED == 0 {
        wanted |= SKIP_EXITED;
    }
    let event = match next_wait_event(context, target, wanted) {
        Ok(event) => event,
        Err(error) => return -error,
    };
    // Without an event the caller sees a zeroed siginfo_t.
    let mut bytes = [0u8; 128];
    if let Some(event) = event {
        const SIGCHLD: i32 = 17;
        let (code, status) = event.child_info();
        let uid = PROC_TABLE.lock().cred_of(event.pid()).ruid;
        let fields = if context.word() == 8 { 16 } else { 12 };
        for (offset, value) in [
            (0, SIGCHLD),
            (8, code),
            (fields, event.pid() as i32),
            (fields + 4, uid as i32),
            (fields + 8, status),
        ] {
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
    }
    if info != 0 && !context.copy_to_user(info, &bytes) {
        return -EFAULT;
    }
    match event {
        Some(event) if !write_wait_usage(context, event, rusage) => -EFAULT,
        Some(event) if options & WNOWAIT == 0 => finish_wait(context, event, 0),
        _ => 0,
    }
}

/// Waits for an event of the selected children; `None` only with `WNOHANG`.
fn next_wait_event(
    context: &mut Context,
    target_pid: i32,
    options: u64,
) -> Result<Option<WaitEvent>, i64> {
    const WNOHANG: u64 = 1;
    let parent_pid = context.process.pid;
    let (_, pgid, _) = PROC_TABLE.lock().ids(parent_pid);
    loop {
        let status = PROC_TABLE
            .lock()
            .find_wait_event(parent_pid, pgid, target_pid, options);
        match status {
            Err(error) => return Err(error),
            Ok(Some(event)) => return Ok(Some(event)),
            Ok(None) if options & WNOHANG != 0 => return Ok(None),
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
                    return Err(EINTR);
                }
            }
        }
    }
}

fn write_wait_usage(context: &mut Context, event: WaitEvent, address: u64) -> bool {
    if address == 0 {
        return true;
    }
    // Linux reports no child resource usage for stop/continue events.
    let usage = match event {
        WaitEvent::Exited { rusage, .. } => rusage,
        _ => RUsage::default(),
    };
    let bytes = encode_rusage(usage, context.word(), sched::ticks_per_second());
    context.copy_to_user(address, &bytes)
}

/// Consumes an event the caller has already received and returns `value`.
fn finish_wait(context: &mut Context, event: WaitEvent, value: i64) -> i64 {
    let parent_pid = context.process.pid;
    let Some(child_tid) = PROC_TABLE.lock().consume_wait_event(parent_pid, event) else {
        return -ECHILD;
    };
    if child_tid != 0 {
        sched::join(child_tid);
    }
    value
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
            let value = queue_signal(context, args[0] as i32, args[1] as u32, 0);
            return complete_syscall(context, regs, sys, args, value);
        }
        Sys::Tkill => {
            let value = queue_thread_signal(context, None, args[0] as u32, args[1] as u32, -6);
            return complete_syscall(context, regs, sys, args, value);
        }
        Sys::Tgkill => {
            let value = queue_thread_signal(
                context,
                Some(args[0] as u32),
                args[1] as u32,
                args[2] as u32,
                -6,
            );
            return complete_syscall(context, regs, sys, args, value);
        }
        Sys::ExitGroup => {
            // `exit_group` terminates every thread of the group, unlike
            // `exit`, which only ends the calling thread.
            let code = args[0] as i32 & 0xff;
            finish_group(code, (code & 0xff) << 8)
        }
        Sys::RtSigreturn => {
            let Some(frame) = context.signal_frames.pop() else {
                return complete_syscall(context, regs, sys, args, -EINVAL);
            };
            context.process.signals.blocked = frame.blocked_mask;
            if frame.alt_stack && context.process.signals.alt_stack_depth > 0 {
                context.process.signals.alt_stack_depth -= 1;
            }
            *regs = frame.regs;
            let _ = deliver_pending(context, regs, 0, sys, [0; 6]);
            return SyscallResult {
                value: 0,
                exec: true,
            };
        }
        Sys::RtSigsuspend => {
            let value = suspend_until_signal(context, regs, sys, args);
            return SyscallResult {
                value,
                exec: value == -EINTR,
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
        Sys::Waitid => {
            let value = sys_waitid(context, args);
            return complete_syscall(context, regs, sys, args, value);
        }
        Sys::Getrusage => {
            let value = match args[0] as i32 {
                who @ -1..=1 => {
                    let mut usage = RUsage::default();
                    let finished = PROC_TABLE.lock().info(context.process.tgid);
                    if who == -1 {
                        (usage.user_ticks, usage.system_ticks) =
                            finished.map_or((0, 0), |info| info.children);
                    } else {
                        (usage.user_ticks, usage.system_ticks) = if who == 1 {
                            sched::thread_usage(sched::current_id())
                        } else {
                            let live = sched::process_usage();
                            let dead = finished.map_or((0, 0), |info| info.dead);
                            (live.0 + dead.0, live.1 + dead.1)
                        };
                        usage.max_rss_kb = context.process.peak_pages.saturating_mul(4);
                        usage.minflt = context.process.minflt;
                        usage.majflt = context.process.majflt;
                    }
                    let bytes = encode_rusage(usage, context.word(), sched::ticks_per_second());
                    if context.copy_to_user(args[1], &bytes) {
                        0
                    } else {
                        -EFAULT
                    }
                }
                _ => -EINVAL,
            };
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
    // io_uring_setup and clone3: every caller tries them and falls back.
    if let Sys::Unknown(number) = sys
        && !matches!(number, 425 | 435)
    {
        log("[syscall] unimplemented Linux ");
        log(platform().abi().machine);
        log(" syscall ");
        log_number(number, false);
        log("\n");
    }
    let caller_mask = match temporary_mask(context, sys, args) {
        Ok(None) => None,
        Ok(Some(mask)) => Some(core::mem::replace(
            &mut context.process.signals.blocked,
            mask,
        )),
        Err(error) => return complete_syscall(context, regs, sys, args, -error),
    };
    context.signal_view = Some((
        context.process.pid,
        context.process.signals.blocked,
        context.process.signals.ignored_mask(),
    ));
    let spare = context.spare.take().unwrap_or_default();
    let mut process = core::mem::replace(&mut context.process, spare);
    let outcome = linux::dispatch(&mut process, context, sys, args);
    context.spare = Some(core::mem::replace(&mut context.process, process));
    context.signal_view = None;
    match outcome {
        Outcome::Return(value) => {
            let Some(caller_mask) = caller_mask else {
                return complete_syscall(context, regs, sys, args, value);
            };
            if value != -linux::EINTR {
                context.process.signals.blocked = caller_mask;
                return complete_syscall(context, regs, sys, args, value);
            }
            // The handler runs under the temporary mask; its return restores
            // the caller's own.
            let frames = context.signal_frames.len();
            let result = complete_syscall(context, regs, sys, args, value);
            if context.signal_frames.len() > frames {
                if let Some(frame) = context.signal_frames.last_mut() {
                    frame.blocked_mask = caller_mask;
                }
            } else {
                context.process.signals.blocked = caller_mask;
            }
            result
        }
        Outcome::Exit(code) => finish(code, (code & 0xff) << 8),
    }
}

/// The signal mask that `ppoll`, `pselect6` and `epoll_pwait` install while
/// they wait, if the caller gave one.
fn temporary_mask(context: &mut Context, sys: Sys, args: [u64; 6]) -> Result<Option<u64>, i64> {
    const UNBLOCKABLE: u64 = (1 << (9 - 1)) | (1 << (19 - 1));
    let (address, size) = match sys {
        Sys::Ppoll | Sys::PpollTime64 => (args[3], args[4]),
        Sys::EpollPwait => (args[4], args[5]),
        // The sixth argument points to an (address, size) pair of longs.
        Sys::Pselect6 | Sys::Pselect6Time64 if args[5] != 0 => {
            let word = context.word();
            let mut raw = [0u8; 16];
            if !context.copy_from_user(args[5], &mut raw[..word * 2]) {
                return Err(linux::EFAULT);
            }
            let mut pair = [0u64; 2];
            for (value, bytes) in pair.iter_mut().zip(raw.chunks_exact(word)) {
                for (index, &byte) in bytes.iter().enumerate() {
                    *value |= (byte as u64) << (index * 8);
                }
            }
            (pair[0], pair[1])
        }
        _ => return Ok(None),
    };
    if address == 0 {
        return Ok(None);
    }
    if size != 8 {
        return Err(linux::EINVAL);
    }
    let mut mask = [0u8; 8];
    if !context.copy_from_user(address, &mut mask) {
        return Err(linux::EFAULT);
    }
    Ok(Some(u64::from_le_bytes(mask) & !UNBLOCKABLE))
}

/// Wakes a parent whose SIGCHLD was just queued.
fn wake_parent(thread: Option<sched::ThreadId>) {
    if let Some(thread) = thread.filter(|&thread| thread != 0) {
        sched::wake_thread(thread);
    }
}

/// Ends the current process: frees its address space, records exit status,
/// reparents orphans, wakes waiters, and terminates the kernel thread.
fn finish(code: i32, wait_status: i32) -> ! {
    let ptr = CURRENT.load(Ordering::Acquire);
    let mut pid = 0u32;
    let mut tgid = 0u32;
    let mut accounting = (0u64, 0u64, 0u64);
    if !ptr.is_null() {
        // SAFETY: `CURRENT` belongs exclusively to this running thread.
        let context = unsafe { &mut *ptr };
        pid = context.process.pid;
        tgid = context.process.tgid;
        // set_tid_address/CLONE_CHILD_CLEARTID: store 0 and wake one waiter,
        // as pthread_join and glibc expect. Failure is ignored, as in Linux.
        let address = context.process.clear_child_tid;
        if address != 0 && context.copy_to_user(address, &0u32.to_le_bytes()) {
            // Linux wakes the futex with the shared flag, so a joiner that only
            // reads the word does not block; wake both keys, because a shared
            // futex on an anonymous private page has no physical key and glibc
            // also waits privately in other paths.
            sched::wake_limit(crate::linux::futex_channel(tgid, address), 1);
            if let Some(physical) = context.physical_address(address) {
                sched::wake_limit(crate::linux::futex_shared_channel(physical), 1);
            }
        }
        accounting = (
            context.process.peak_pages.saturating_mul(4),
            context.process.minflt,
            context.process.majflt,
        );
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
            max_rss_kb: accounting.0,
            minflt: accounting.1,
            majflt: accounting.2,
        };
        if pid == tgid {
            let parent = PROC_TABLE.lock().mark_exit(pid, code, wait_status, usage);
            wake_parent(parent);
        } else {
            // A non-leader thread leaves the group; the leader's zombie entry
            // stays waitable until every thread has gone.
            let mut table = PROC_TABLE.lock();
            table.add_dead_time(tgid, usage.user_ticks, usage.system_ticks);
            table.exit_thread(pid);
        }
    }
    sched::wake(vfork_channel());
    sched::wake(wait_channel());
    sched::exit_current()
}

/// Ends every thread of the current thread group (Linux `exit_group`, a
/// fatal signal or a user-mode fault).
pub(super) fn finish_group(code: i32, wait_status: i32) -> ! {
    let ptr = CURRENT.load(Ordering::Acquire);
    let mut pid = 0u32;
    let mut tgid = 0u32;
    if !ptr.is_null() {
        // SAFETY: `CURRENT` belongs exclusively to this running thread.
        let context = unsafe { &*ptr };
        pid = context.process.pid;
        tgid = context.process.tgid;
    }
    if pid != 0 {
        let targets = PROC_TABLE.lock().terminate_group(tgid, tgid);
        for tid in targets {
            if tid != 0 {
                sched::wake_thread(tid);
            }
        }
        if pid != tgid {
            // The group leader may be blocked; record its exit now so a parent
            // waiting in `wait4` is released as soon as the threads are gone.
            let (user_ticks, system_ticks) = sched::thread_usage(sched::current_id());
            let parent = PROC_TABLE.lock().mark_exit(
                tgid,
                code,
                wait_status,
                RUsage {
                    user_ticks,
                    system_ticks,
                    ..RUsage::default()
                },
            );
            wake_parent(parent);
        }
    }
    finish(code, wait_status)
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
    finish_group(code, signal)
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
    let parent = PROC_TABLE
        .lock()
        .mark_exit(pid, code, (code & 0xff) << 8, RUsage::default());
    wake_parent(parent);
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
        &[
            "PATH=/bin:/usr/local/bin",
            "LANG=C.UTF-8",
            "TERM=vt100",
            "HOME=/root",
        ],
        &mut seed,
        launch.cwd,
        &Default::default(),
        &Default::default(),
    ) {
        Ok(loaded) => loaded,
        Err(ENOEXEC) => {
            return fail_pid(launch.pid, "malformed or unsupported ELF executable", 126);
        }
        Err(_) => return fail_pid(launch.pid, "out of memory", 127),
    };
    let process = Process {
        mm: Arc::new(SpinLock::new(linux::Mm {
            brk_start: loaded.brk,
            brk_end: loaded.brk,
            mmap_top: loaded.mmap_top,
        })),
        // Loading the image is the process' first set of major faults.
        majflt: loaded.mapped_pages,
        resident_pages: loaded.mapped_pages,
        peak_pages: loaded.mapped_pages,
        ..Process::new(launch.pid, &launch.executable)
    };
    process.fs.lock().cwd = launch.cwd;
    let context = Box::new(Context {
        root: loaded.root,
        address_space: Arc::new(SharedAddressSpace { root: loaded.root }),
        tls: 0,
        name: launch.name.clone(),
        process,
        random: seed,
        signal_frames: Vec::new(),
        signal_view: None,
        spare: None,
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
        // SAFETY: the thread that owns `launch_ptr` has not been spawned yet.
        let args: Vec<&str> = unsafe { &*launch_ptr }
            .args
            .iter()
            .map(String::as_str)
            .collect();
        let exe = args.first().copied().unwrap_or(short);
        PROC_TABLE.lock().set_image(pid, exe, &args);
        crate::tty::set_foreground_group(pid);
        let tid = sched::spawn(short, start, launch_ptr as usize);
        PROC_TABLE.lock().set_thread_id(pid, tid);
        tid
    });
    (tid, pid)
}

/// Runs a user ELF image with explicit arguments and working directory to completion.
pub fn run_with_args(executable: &str, image: Vec<u8>, args: &[&str], cwd: Ino) -> i32 {
    run_to_end(executable, image, args, cwd).0
}

/// Runs a process until it ends: its exit code and its `wait4` status.
fn run_to_end(executable: &str, image: Vec<u8>, args: &[&str], cwd: Ino) -> (i32, i32) {
    let (tid, pid) = spawn_process(executable, image, args, cwd);
    sched::join(tid);
    let mut table = PROC_TABLE.lock();
    let status = table.wait_status(pid);
    table
        .take_run_exit(pid)
        .zip(status)
        .map_or((-1, -1), |((code, _), status)| (code, status))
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
fn load_executable(path: &str, cwd: Ino, who: &Arc<Cred>) -> Result<(String, Vec<u8>), i64> {
    vfs::with(|fs| {
        // Only the search and execute checks act as the caller.
        fs.actor = (who.fsuid != 0).then(|| who.clone());
        let found = fs.lookup(cwd, path, true).and_then(|ino| {
            fs.access(ino, crate::cred::X)?;
            Ok(ino)
        });
        fs.actor = None;
        let ino = found?;
        let stat = fs.stat(ino)?;
        match &fs.inode(ino)?.node {
            Node::Directory(_) => Err(EISDIR),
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
                // A program can be hundreds of MiB: fail the exec, do not panic.
                let mut image = Vec::new();
                image.try_reserve_exact(data.len()).map_err(|_| ENOMEM)?;
                image.extend_from_slice(data);
                Ok((abs, image))
            }
            _ => Err(EACCES),
        }
    })
    .unwrap_or(Err(ENOSYS))
}

/// `run_path` for callers that must tell a signal from an exit: returns the
/// `wait4` status.
pub fn run_path_status(path: &str, args: &[&str], cwd: Ino) -> Result<i32, i64> {
    let initial: Vec<String> = args.iter().map(|&s| String::from(s)).collect();
    let (resolved, final_args, image) = resolve_program(cwd, path, &initial, &Default::default())?;
    let arg_refs: Vec<&str> = final_args.iter().map(String::as_str).collect();
    Ok(run_to_end(&resolved, image, &arg_refs, cwd).1)
}

/// Resolves and runs an executable at `path` (or `/bin/<name>`) with `args`.
pub fn run_path(path: &str, args: &[&str], cwd: Ino) -> Result<i32, i64> {
    let initial: Vec<String> = args.iter().map(|&s| String::from(s)).collect();
    let (resolved, final_args, image) = resolve_program(cwd, path, &initial, &Default::default())?;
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
    let (resolved, final_args, image) =
        match resolve_program(cwd, &lookup_path, &args, &Default::default()) {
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
    let (resolved, final_args, image) =
        match resolve_program(cwd, &lookup_path, &words, &Default::default()) {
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
mod tests;
