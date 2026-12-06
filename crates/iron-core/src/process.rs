//! User processes, architecture independent: ELF loading, the initial Linux
//! stack, validated user-memory access, exit and fault handling, and the
//! registry of runnable programs. Each architecture implements [`Platform`]
//! (page tables, entering user mode, console) and maps its own syscall
//! numbers to [`linux::Sys`].

extern crate alloc;

use crate::elf;
use crate::exec;
use crate::linux::{self, Outcome, Process, StatLayout, Sys, UserSpace};
use crate::sched::{self, ThreadId};
use crate::sync::SpinLock;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

const PAGE: u64 = 4096;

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
    fn create_address_space(&self) -> Option<u64>;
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
    /// Unmaps a page and frees its frame.
    fn unmap_user(&self, root: u64, address: u64);
    /// Physical address behind a user address, checking user (and write) access.
    fn user_translate(&self, root: u64, address: u64, write: bool) -> Option<u64>;
    fn phys_to_virt(&self, physical: u64) -> *mut u8;
    fn allocate_frame(&self) -> Option<u64>;
    fn free_frame(&self, physical: u64);
    fn console_write(&self, bytes: &[u8]);
    fn uptime_ns(&self) -> u64;
    /// Drops to user mode at `entry` with the user stack `stack`; traps
    /// come back on `kernel_stack_top`.
    ///
    /// # Safety
    /// The current thread's address space must be active and loaded.
    unsafe fn enter_user(&self, entry: u64, stack: u64, kernel_stack_top: usize) -> !;
}

static PLATFORM: SpinLock<Option<&'static dyn Platform>> = SpinLock::new(None);

fn platform() -> &'static dyn Platform {
    PLATFORM.lock().expect("process layer not initialized")
}

pub fn init(arch: &'static dyn Platform) {
    *PLATFORM.lock() = Some(arch);
    crate::vfs::init(clock);
    if let Some(count) = crate::vfs::with(|fs| fs.inode_count()) {
        let mut line = alloc::string::String::new();
        let _ = core::fmt::write(
            &mut line,
            format_args!("[OK] File tree ready: tmpfs at /, {count} entries\n"),
        );
        match crate::vfs::initramfs_summary() {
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
    pub name: &'static str,
    process: Process,
    random: u64,
}

static CURRENT: AtomicPtr<Context> = AtomicPtr::new(core::ptr::null_mut());
static EXIT_CODES: SpinLock<BTreeMap<ThreadId, i32>> = SpinLock::new(BTreeMap::new());
static NEXT_PID: AtomicU64 = AtomicU64::new(1);
static PROGRAMS: SpinLock<Vec<(&'static str, &'static [u8])>> = SpinLock::new(Vec::new());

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

impl Context {
    fn map_zeroed(&mut self, address: u64, length: u64, writable: bool, executable: bool) -> bool {
        let arch = platform();
        let mut page = address & !(PAGE - 1);
        let Some(end) = address.checked_add(length) else {
            return false;
        };
        while page < end {
            if arch.user_translate(self.root, page, false).is_none() {
                let Some(frame) = arch.allocate_frame() else {
                    return false;
                };
                // SAFETY: fresh frame reached through the direct map.
                unsafe { core::ptr::write_bytes(arch.phys_to_virt(frame), 0, PAGE as usize) };
                if !arch.map_user(self.root, page, frame, writable, executable) {
                    arch.free_frame(frame);
                    return false;
                }
            }
            page += PAGE;
        }
        true
    }

    /// Copies between kernel and user memory, page by page. `write` checks
    /// user write permission; `loader` bypasses it (initial image).
    fn transfer(
        &mut self,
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
            let Some(physical) = arch.user_translate(self.root, at, write) else {
                return false;
            };
            let size = ((PAGE - (at & (PAGE - 1))) as usize).min(length - done);
            chunk(arch.phys_to_virt(physical), done, size);
            done += size;
        }
        true
    }

    fn fill(&mut self, address: u64, data: &[u8]) -> bool {
        self.transfer(address, data.len(), false, |target, offset, size| {
            // SAFETY: mapped user frame reached through the direct map.
            unsafe { core::ptr::copy_nonoverlapping(data[offset..].as_ptr(), target, size) }
        })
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

/// Runs a generic syscall for the current process. Never returns on exit.
pub fn syscall(sys: Sys, args: [u64; 6]) -> i64 {
    let Some(context) = current() else {
        return -linux::ENOSYS;
    };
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
        Outcome::Return(value) => value,
        Outcome::Exit(code) => finish(code),
    }
}

/// Ends the current process: frees its address space and its thread.
fn finish(code: i32) -> ! {
    let context = CURRENT.load(Ordering::Acquire);
    sched::set_address_space(0);
    if !context.is_null() {
        // SAFETY: the context was leaked by `start` for this thread only.
        let context = unsafe { Box::from_raw(context) };
        platform().destroy_address_space(context.root);
    }
    EXIT_CODES.lock().insert(sched::current_id(), code);
    sched::exit_current()
}

/// Kills the current process after a fault in user mode.
pub fn kill_current(reason: &str, pc: u64, address: Option<u64>, code: i32) -> ! {
    log("[process] ");
    log(current().map_or("?", |context| context.name));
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
    name: &'static str,
    image: &'static [u8],
}

fn fail(message: &str, code: i32) {
    log("[process] ");
    log(message);
    log("\n");
    EXIT_CODES.lock().insert(sched::current_id(), code);
}

/// Thread body: builds the address space, loads the ELF, enters user mode.
fn start(argument: usize) {
    // SAFETY: `spawn` leaked this box for us.
    let launch = unsafe { Box::from_raw(argument as *mut Launch) };
    let arch = platform();
    let abi = arch.abi();
    let executable = match elf::parse(
        launch.image,
        abi.elf_machine,
        abi.elf_64,
        abi.pie_base,
        abi.user_end,
    ) {
        Ok(executable) => executable,
        Err(elf::ElfError::Dynamic) => {
            return fail("dynamically linked program (no loader yet)", 126);
        }
        Err(elf::ElfError::WrongMachine | elf::ElfError::WrongClass) => {
            return fail("program built for another architecture", 126);
        }
        Err(_) => return fail("malformed ELF executable", 126),
    };
    let Some(root) = arch.create_address_space() else {
        return fail("out of memory", 127);
    };
    let pid = NEXT_PID.fetch_add(1, Ordering::Relaxed) as u32;
    let brk = executable.image_end().next_multiple_of(PAGE);
    let mut context = Box::new(Context {
        root,
        tls: 0,
        name: launch.name,
        process: Process {
            brk_start: brk,
            brk_end: brk,
            mmap_top: abi.mmap_top,
            ..Process::new(pid, &alloc::format!("/bin/{}", launch.name))
        },
        random: arch.uptime_ns() ^ 0x9e37_79b9_7f4a_7c15 ^ ((pid as u64) << 32),
    });

    let mut loaded = true;
    for segment in executable.segments() {
        let file = &launch.image[segment.file_offset as usize..][..segment.file_size as usize];
        loaded = loaded
            && context.map_zeroed(
                segment.virtual_address,
                segment.memory_size,
                segment.writable(),
                segment.executable(),
            )
            && context.fill(segment.virtual_address, file);
    }
    loaded =
        loaded && context.map_zeroed(abi.stack_top - abi.stack_size, abi.stack_size, true, false);
    let mut random = [0u8; 16];
    random[..8].copy_from_slice(&context.random().to_le_bytes());
    random[8..].copy_from_slice(&context.random().to_le_bytes());
    let stack = exec::build(
        abi.stack_top,
        abi.word,
        &[launch.name],
        &["PATH=/bin", "LANG=C.UTF-8", "TERM=vt100", "HOME=/"],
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
    loaded = loaded && context.fill(stack.base, &stack.bytes);
    if !loaded {
        arch.destroy_address_space(root);
        return fail("cannot load the program (out of memory or bad layout)", 127);
    }
    let entry = executable.entry;
    let kernel_stack_top = sched::set_address_space(Box::into_raw(context) as usize);
    // SAFETY: the address space is active and fully loaded.
    unsafe { arch.enter_user(entry, stack.stack_pointer, kernel_stack_top) }
}

/// Registers a runnable program (built-in test program or boot module).
pub fn register_program(name: &'static str, image: &'static [u8]) {
    PROGRAMS.lock().push((name, image));
}

pub fn find_program(name: &str) -> Option<(&'static str, &'static [u8])> {
    PROGRAMS
        .lock()
        .iter()
        .find(|(program, _)| *program == name)
        .copied()
}

pub fn for_each_program(mut visit: impl FnMut(&str)) {
    let names: Vec<&'static str> = PROGRAMS.lock().iter().map(|(name, _)| *name).collect();
    for name in names {
        visit(name);
    }
}

pub fn spawn(name: &'static str, image: &'static [u8]) -> ThreadId {
    let launch = Box::new(Launch { name, image });
    sched::spawn(name, start, Box::into_raw(launch) as usize)
}

/// Runs a program to completion and returns its exit code.
pub fn run(name: &'static str, image: &'static [u8]) -> i32 {
    let id = spawn(name, image);
    sched::join(id);
    EXIT_CODES.lock().remove(&id).unwrap_or(-1)
}

/// Terminal command `run <program>`; returns false for other commands.
pub fn command(command: &str, arguments: &str) -> bool {
    if command != "run" {
        return false;
    }
    let Some((name, image)) = find_program(arguments) else {
        log("Programs:");
        for_each_program(|name| {
            log(" ");
            log(name);
        });
        log("\nUsage: run <program>\n");
        return true;
    };
    let code = run(name, image);
    log("[exit code ");
    log_number(code as u32 as u64 & 0xff, false);
    log("]\n");
    true
}
