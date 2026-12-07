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
    /// True after a successful `execve`: the arch wrapper restores all registers
    /// from `UserRegs` before returning to user space.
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
    /// Builds clean initial user registers for entry at `entry` with user stack `stack`.
    fn fresh_regs(&self, entry: u64, stack: u64) -> UserRegs;
    /// Writes `value` to the syscall return register in `regs`.
    fn set_syscall_return(&self, regs: &mut UserRegs, value: i64);
    /// Overrides the user stack pointer in `regs` (used when `clone` passes a stack).
    fn set_child_stack(&self, regs: &mut UserRegs, stack: u64);
    /// Applies `CLONE_SETTLS` (`tls_arg`) to `regs` and returns the resolved TLS base.
    fn apply_clone_tls(&self, root: u64, regs: &mut UserRegs, tls_arg: u64) -> Option<u64>;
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

/// Per-process state, owned by the process' kernel thread.
pub struct Context {
    pub root: u64,
    /// Thread pointer (x86-64 FS base, AArch64 TPIDR_EL0, i386 TLS base).
    pub tls: u64,
    pub name: String,
    process: Process,
    random: u64,
}

static CURRENT: AtomicPtr<Context> = AtomicPtr::new(core::ptr::null_mut());
static NEXT_PID: AtomicU64 = AtomicU64::new(1);
static WAIT_EVENT: AtomicU64 = AtomicU64::new(0);
static VFORK_EVENT: AtomicU64 = AtomicU64::new(0);
static PROC_TABLE: SpinLock<ProcTable> = SpinLock::new(ProcTable::new());

fn wait_channel() -> usize {
    &WAIT_EVENT as *const AtomicU64 as usize
}

fn vfork_channel() -> usize {
    &VFORK_EVENT as *const AtomicU64 as usize
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ProcState {
    Running,
    Zombie { exit_code: i32, wait_status: i32 },
}

struct ProcEntry {
    pid: u32,
    ppid: u32,
    pgid: u32,
    sid: u32,
    thread_id: ThreadId,
    state: ProcState,
    auto_reap: bool,
    vfork_done: bool,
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

    fn register(&mut self, pid: u32, ppid: u32, pgid: u32, sid: u32, thread_id: ThreadId) {
        self.entries.push(ProcEntry {
            pid,
            ppid,
            pgid,
            sid,
            thread_id,
            state: ProcState::Running,
            auto_reap: false,
            vfork_done: false,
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

    fn mark_vfork_done(&mut self, pid: u32) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.pid == pid) {
            entry.vfork_done = true;
        }
    }

    fn is_vfork_done(&self, pid: u32) -> bool {
        self.entries
            .iter()
            .find(|e| e.pid == pid)
            .is_none_or(|e| e.vfork_done || matches!(e.state, ProcState::Zombie { .. }))
    }

    fn mark_exit(&mut self, pid: u32, exit_code: i32, wait_status: i32) {
        for child in self.entries.iter_mut() {
            if child.ppid == pid {
                child.ppid = 0;
                child.auto_reap = true;
            }
        }
        self.entries
            .retain(|e| !(e.auto_reap && matches!(e.state, ProcState::Zombie { .. })));
        if let Some(pos) = self.entries.iter().position(|e| e.pid == pid) {
            if self.entries[pos].auto_reap {
                self.entries.swap_remove(pos);
            } else {
                self.entries[pos].state = ProcState::Zombie {
                    exit_code,
                    wait_status,
                };
                self.entries[pos].vfork_done = true;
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

    fn has_wait_result(&self, ppid: u32, pgid: u32, target: i32) -> bool {
        let mut any_child = false;
        for entry in &self.entries {
            if Self::matches(entry, ppid, pgid, target) {
                any_child = true;
                if matches!(entry.state, ProcState::Zombie { .. }) {
                    return true;
                }
            }
        }
        !any_child
    }

    fn try_wait(
        &mut self,
        ppid: u32,
        pgid: u32,
        target: i32,
    ) -> Result<Option<(u32, i32, ThreadId)>, i64> {
        let mut any_child = false;
        let mut zombie_index = None;
        for (index, entry) in self.entries.iter().enumerate() {
            if Self::matches(entry, ppid, pgid, target) {
                any_child = true;
                if matches!(entry.state, ProcState::Zombie { .. }) {
                    zombie_index = Some(index);
                    break;
                }
            }
        }
        if !any_child {
            return Err(ECHILD);
        }
        let Some(index) = zombie_index else {
            return Ok(None);
        };
        let removed = self.entries.swap_remove(index);
        let ProcState::Zombie { wait_status, .. } = removed.state else {
            return Ok(None);
        };
        Ok(Some((removed.pid, wait_status, removed.thread_id)))
    }

    fn take_run_exit(&mut self, pid: u32) -> Option<(i32, ThreadId)> {
        let pos = self
            .entries
            .iter()
            .position(|e| e.pid == pid && matches!(e.state, ProcState::Zombie { .. }))?;
        let removed = self.entries.swap_remove(pos);
        match removed.state {
            ProcState::Zombie { exit_code, .. } => Some((exit_code, removed.thread_id)),
            ProcState::Running => None,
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

    fn console_write(&mut self, bytes: &[u8]) {
        platform().console_write(bytes);
    }

    fn console_read(&mut self, buffer: &mut [u8]) -> usize {
        if buffer.is_empty() {
            return 0;
        }
        crate::tty::read(buffer)
    }

    fn uptime_ns(&self) -> u64 {
        platform().uptime_ns()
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
}

fn load_elf_into_space(
    abi: &Abi,
    image: &[u8],
    args: &[&str],
    envs: &[&str],
    seed: &mut u64,
) -> Result<LoadedImage, i64> {
    let arch = platform();
    let executable = elf::parse(
        image,
        abi.elf_machine,
        abi.elf_64,
        abi.pie_base,
        abi.user_end,
    )
    .map_err(|_| ENOEXEC)?;
    let root = arch.create_address_space().ok_or(ENOMEM)?;
    let mut loaded = true;
    for segment in executable.segments() {
        let file = &image[segment.file_offset as usize..][..segment.file_size as usize];
        loaded = loaded
            && map_zeroed_in(
                root,
                segment.virtual_address,
                segment.memory_size,
                segment.writable(),
                segment.executable(),
            )
            && fill_in(root, segment.virtual_address, file);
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
            (exec::AT_BASE, 0),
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
        entry: executable.entry,
        stack_pointer: stack.stack_pointer,
        brk: executable.image_end().next_multiple_of(PAGE),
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
    const CLONE_VFORK: u64 = 0x0000_4000;
    const CLONE_THREAD: u64 = 0x0001_0000;
    const CLONE_SETTLS: u64 = 0x0008_0000;
    const CLONE_PARENT_SETTID: u64 = 0x0010_0000;
    const CLONE_CHILD_CLEARTID: u64 = 0x0020_0000;
    const CLONE_CHILD_SETTID: u64 = 0x0100_0000;

    let [flags, stack, ptid, ctid, tls, _] = args;
    if flags & CLONE_THREAD != 0 {
        return -ENOSYS;
    }
    let arch = platform();
    let Some(child_root) = arch.clone_address_space(context.root) else {
        return -ENOMEM;
    };
    let mut child_regs = *regs;
    arch.set_syscall_return(&mut child_regs, 0);
    if stack != 0 {
        arch.set_child_stack(&mut child_regs, stack);
    }
    let child_tls = if flags & CLONE_SETTLS != 0 {
        let Some(base) = arch.apply_clone_tls(child_root, &mut child_regs, tls) else {
            arch.destroy_address_space(child_root);
            return -EINVAL;
        };
        base
    } else {
        context.tls
    };

    let child_pid = NEXT_PID.fetch_add(1, Ordering::Relaxed) as u32;
    let tid_bytes = (child_pid as i32).to_le_bytes();
    if flags & CLONE_PARENT_SETTID != 0 && !context.copy_to_user(ptid, &tid_bytes) {
        arch.destroy_address_space(child_root);
        return -EFAULT;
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
        clear_child_tid: if flags & CLONE_CHILD_CLEARTID != 0 {
            ctid
        } else {
            0
        },
        exit_code: None,
        files: context.process.files.clone(),
        cwd: context.process.cwd,
        umask: context.process.umask,
        executable: context.process.executable.clone(),
    };
    let child_name = context.name.clone();
    let child_context = Box::new(Context {
        root: child_root,
        tls: child_tls,
        name: child_name.clone(),
        process: child_process,
        random: (arch.uptime_ns() ^ 0x9e37_79b9_7f4a_7c15 ^ ((child_pid as u64) << 32)) | 1,
    });
    let launch = Box::into_raw(Box::new(ForkLaunch {
        context: child_context,
        regs: child_regs,
    }));
    sched::without_interrupts(|| {
        PROC_TABLE
            .lock()
            .register(child_pid, parent_pid, pgid, sid, 0);
        let tid = sched::spawn(&child_name, start_fork, launch as usize);
        PROC_TABLE.lock().set_thread_id(child_pid, tid);
    });
    if flags & CLONE_VFORK != 0 {
        sched::wait_until(vfork_channel(), || {
            PROC_TABLE.lock().is_vfork_done(child_pid)
        });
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
    let loaded = match load_elf_into_space(&abi, &image, &arg_refs, &env_refs, &mut context.random)
    {
        Ok(l) => l,
        Err(e) => return fail_exec(e),
    };

    let old_root = context.root;
    sched::without_interrupts(|| {
        context.root = loaded.root;
        context.tls = 0;
        arch.switch_address_space(loaded.root, 0);
    });
    arch.destroy_address_space(old_root);

    context.process.files.close_on_exec();
    context.process.brk_start = loaded.brk;
    context.process.brk_end = loaded.brk;
    context.process.mmap_top = abi.mmap_top;
    context.process.clear_child_tid = 0;
    context.process.executable = resolved.clone();
    let short = resolved.rsplit('/').next().unwrap_or(&resolved);
    context.name = String::from(short);
    sched::rename_current(short);
    PROC_TABLE.lock().mark_vfork_done(context.process.pid);
    sched::wake(vfork_channel());

    *regs = arch.fresh_regs(loaded.entry, loaded.stack_pointer);
    SyscallResult {
        value: 0,
        exec: true,
    }
}

fn sys_wait(
    context: &mut Context,
    target_pid: i32,
    wstatus_ptr: u64,
    options: u64,
    rusage: u64,
) -> i64 {
    const WNOHANG: u64 = 1;
    const WUNTRACED: u64 = 2;
    const WCONTINUED: u64 = 8;
    const WALL: u64 = 0x4000_0000;
    if options & !(WNOHANG | WUNTRACED | WCONTINUED | WALL) != 0 {
        return -EINVAL;
    }
    let parent_pid = context.process.pid;
    let (_, pgid, _) = PROC_TABLE.lock().ids(parent_pid);
    let collected = loop {
        let status = PROC_TABLE.lock().try_wait(parent_pid, pgid, target_pid);
        match status {
            Err(error) => return -error,
            Ok(Some(child)) => break child,
            Ok(None) if options & WNOHANG != 0 => return 0,
            Ok(None) => {
                sched::wait_until(wait_channel(), || {
                    PROC_TABLE.lock().has_wait_result(parent_pid, pgid, target_pid)
                });
            }
        }
    };
    let (child_pid, wait_status, child_tid) = collected;
    if child_tid != 0 {
        sched::join(child_tid);
    }
    if wstatus_ptr != 0 && !context.copy_to_user(wstatus_ptr, &wait_status.to_le_bytes()) {
        return -EFAULT;
    }
    if rusage != 0 {
        let size = 18 * platform().abi().word;
        if !context.copy_to_user(rusage, &alloc::vec![0u8; size]) {
            return -EFAULT;
        }
    }
    child_pid as i64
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
        Sys::Fork => {
            return SyscallResult {
                value: sys_fork_clone(context, regs, [0; 6]),
                exec: false,
            };
        }
        Sys::Vfork => {
            return SyscallResult {
                value: sys_fork_clone(context, regs, [0x4100, 0, 0, 0, 0, 0]),
                exec: false,
            };
        }
        Sys::Clone => {
            return SyscallResult {
                value: sys_fork_clone(context, regs, args),
                exec: false,
            };
        }
        Sys::Execve => return sys_execve(context, regs, args),
        Sys::Wait4 => {
            return SyscallResult {
                value: sys_wait(context, args[0] as i32, args[1], args[2], args[3]),
                exec: false,
            };
        }
        Sys::Waitpid => {
            return SyscallResult {
                value: sys_wait(context, args[0] as i32, args[1], args[2], 0),
                exec: false,
            };
        }
        Sys::Getppid => {
            let (ppid, _, _) = PROC_TABLE.lock().ids(context.process.pid);
            return SyscallResult {
                value: ppid as i64,
                exec: false,
            };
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
        Outcome::Return(value) => SyscallResult { value, exec: false },
        Outcome::Exit(code) => finish(code),
    }
}

/// Ends the current process: frees its address space, records exit status,
/// reparents orphans, wakes waiters, and terminates the kernel thread.
fn finish(code: i32) -> ! {
    let ptr = CURRENT.load(Ordering::Acquire);
    let mut pid = 0u32;
    if !ptr.is_null() {
        // SAFETY: `CURRENT` belongs exclusively to this running thread.
        let context = unsafe { &mut *ptr };
        pid = context.process.pid;
        if context.process.clear_child_tid != 0 {
            let addr = context.process.clear_child_tid;
            let _ = context.copy_to_user(addr, &[0u8; 4]);
        }
    }
    sched::set_address_space(0);
    if !ptr.is_null() {
        // SAFETY: context was leaked for this thread only; now safe to drop.
        let context = unsafe { Box::from_raw(ptr) };
        platform().destroy_address_space(context.root);
    }
    let wait_status = if code >= 128 {
        (code - 128) & 0x7f
    } else {
        (code & 0xff) << 8
    };
    if pid != 0 {
        PROC_TABLE.lock().mark_exit(pid, code, wait_status);
    }
    sched::wake(wait_channel());
    sched::wake(vfork_channel());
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
    finish(code)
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
    PROC_TABLE.lock().mark_exit(pid, code, (code & 0xff) << 8);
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
        mmap_top: abi.mmap_top,
        ..Process::new(launch.pid, &launch.executable)
    };
    process.cwd = launch.cwd;
    let context = Box::new(Context {
        root: loaded.root,
        tls: 0,
        name: launch.name.clone(),
        process,
        random: seed,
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
        PROC_TABLE.lock().register(pid, 0, pid, pid, 0);
        let tid = sched::spawn(short, start, launch_ptr as usize);
        PROC_TABLE.lock().set_thread_id(pid, tid);
        tid
    });
    (tid, pid)
}

/// Spawns a user process from an ELF image with explicit arguments and working directory.
pub fn spawn_with_args(executable: &str, image: Vec<u8>, args: &[&str], cwd: Ino) -> ThreadId {
    spawn_process(executable, image, args, cwd).0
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
    fn process_table_waits_and_reparents_orphans() {
        let mut t = ProcTable::new();
        t.register(10, 0, 10, 10, 1);
        t.register(11, 10, 10, 10, 2);
        t.register(12, 10, 20, 10, 3);
        assert_eq!(t.ids(11), (10, 10, 10));
        assert_eq!(t.try_wait(10, 10, -1), Ok(None));
        assert_eq!(t.try_wait(11, 10, -1), Err(ECHILD));

        t.mark_exit(11, 7, 7 << 8);
        assert_eq!(t.try_wait(10, 10, 12), Ok(None));
        assert_eq!(t.try_wait(10, 10, 11), Ok(Some((11, 7 << 8, 2))));
        // Only child 12 remains, in pgid 20.
        assert_eq!(t.try_wait(10, 10, -20), Ok(None));
        // If parent 10 exits while child 12 is still running, 12 becomes auto-reap orphan.
        t.mark_exit(10, 0, 0);
        assert_eq!(t.take_run_exit(10), Some((0, 1)));
        t.mark_exit(12, 3, 3 << 8);
        assert!(t.entries.is_empty());
    }
}
