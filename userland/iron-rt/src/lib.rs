//! Minimal Rust user-space runtime for IRON OS (no libc, `core` only).
//!
//! Provides `_start` per architecture, `argc`/`argv`/`envp` accessors, raw
//! Linux system call wrappers, an allocator for `alloc`, and a panic handler.

#![no_std]

pub mod alloc;
pub use iron_alloc;
pub mod sys;

use core::fmt::{self, Write};
use core::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

static ARGC: AtomicUsize = AtomicUsize::new(0);
static ARGV: AtomicPtr<*const u8> = AtomicPtr::new(core::ptr::null_mut());

/// Initializes `argv` from the initial Linux stack pointer and runs `main`.
///
/// # Safety
/// Must be called only once from `_start` with `sp` pointing to the Linux
/// initial process stack (`argc`, `argv...`, `NULL`, `envp...`, `NULL`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iron_rt_start(sp: *const usize) -> ! {
    unsafe extern "Rust" {
        fn __iron_rt_user_main() -> i32;
    }
    // SAFETY: Linux stack layout provided by the kernel loader.
    unsafe {
        let argc = *sp;
        let argv = sp.add(1) as *mut *const u8;
        ARGC.store(argc, Ordering::Release);
        ARGV.store(argv, Ordering::Release);
        let code = __iron_rt_user_main();
        sys::exit_group(code)
    }
}

/// Prints panic info to stderr and exits with code 101.
pub fn panic_abort(info: &core::panic::PanicInfo) -> ! {
    let mut err = FdWriter(2);
    let _ = write!(err, "panic");
    if let Some(loc) = info.location() {
        let _ = write!(err, " at {}:{}", loc.file(), loc.line());
    }
    let _ = writeln!(err, ": {}", info.message());
    sys::exit_group(101)
}

/// Entry point macro for `#![no_std]` `#![no_main]` user-space binaries.
#[macro_export]
macro_rules! entry {
    ($main:path) => {
        #[global_allocator]
        static __IRON_RT_ALLOC: $crate::iron_alloc::SizeClasses<$crate::alloc::GlobalBrk, { 16 << 10 }> =
            $crate::iron_alloc::SizeClasses::new($crate::alloc::GlobalBrk::new($crate::alloc::Brk));

        #[unsafe(no_mangle)]
        extern "Rust" fn __iron_rt_user_main() -> i32 {
            let f: fn() -> i32 = $main;
            f()
        }

        #[panic_handler]
        fn __iron_rt_panic(info: &core::panic::PanicInfo) -> ! {
            $crate::panic_abort(info)
        }

        #[cfg(any(target_arch = "x86", all(target_arch = "x86_64", target_os = "linux")))]
        #[unsafe(no_mangle)]
        extern "C" fn _Unwind_Resume() -> ! {
            $crate::sys::exit_group(101)
        }

        #[cfg(any(target_arch = "x86", all(target_arch = "x86_64", target_os = "linux")))]
        #[unsafe(no_mangle)]
        extern "C" fn rust_eh_personality() {}

        /// The Linux target, whose programs may use SSE, expects these from libc.
        #[cfg(all(target_arch = "x86_64", target_os = "linux"))]
        mod __iron_rt_x86_64_mem {
            use core::arch::asm;

            /// Copies `T` at both ends, which overlap in the middle.
            ///
            /// # Safety
            /// `n` bytes valid at both pointers, `size_of::<T>() <= n <= 2 * size_of::<T>()`.
            #[inline(always)]
            unsafe fn ends<T: Copy>(d: *mut u8, s: *const u8, n: usize) {
                let last = n - size_of::<T>();
                // SAFETY: both reads and writes stay within the `n` bytes.
                unsafe {
                    let (a, b) = (s.cast::<T>().read_unaligned(), s.add(last).cast::<T>().read_unaligned());
                    d.cast::<T>().write_unaligned(a);
                    d.add(last).cast::<T>().write_unaligned(b);
                }
            }

            /// Any overlap is fine: everything is read before it is written.
            #[inline(always)]
            unsafe fn short(d: *mut u8, s: *const u8, n: usize) {
                // SAFETY: the caller's `n <= 32` bytes, by size.
                unsafe {
                    match n {
                        0 => {}
                        1 => d.write(s.read()),
                        2..=3 => ends::<u16>(d, s, n),
                        4..=7 => ends::<u32>(d, s, n),
                        8..=15 => ends::<u64>(d, s, n),
                        _ => ends::<[u64; 2]>(d, s, n),
                    }
                }
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn memcpy(d: *mut u8, s: *const u8, n: usize) -> *mut u8 {
                // SAFETY: the caller gives `n` valid bytes at both pointers (C contract).
                unsafe {
                    if n <= 32 {
                        short(d, s, n);
                    } else {
                        asm!("rep movsb", inout("rcx") n => _, inout("rdi") d => _,
                            inout("rsi") s => _, options(nostack, preserves_flags));
                    }
                }
                d
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn memmove(d: *mut u8, s: *const u8, n: usize) -> *mut u8 {
                // SAFETY: as in `memcpy`; the copy goes down when `d` is inside the source.
                unsafe {
                    if n <= 32 {
                        short(d, s, n);
                    } else if (d as usize).wrapping_sub(s as usize) >= n {
                        memcpy(d, s, n);
                    } else {
                        let words = n / 8;
                        asm!("std", "rep movsb", "sub rsi, 7", "sub rdi, 7",
                            "mov rcx, {words}", "rep movsq", "cld",
                            words = in(reg) words, inout("rcx") n % 8 => _,
                            inout("rdi") d.add(n - 1) => _, inout("rsi") s.add(n - 1) => _,
                            options(nostack));
                    }
                }
                d
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn memset(d: *mut u8, value: i32, n: usize) -> *mut u8 {
                // SAFETY: the caller gives `n` writable bytes.
                unsafe {
                    asm!("rep stosb", inout("rcx") n => _, inout("rdi") d => _,
                        in("al") value as u8, options(nostack, preserves_flags));
                }
                d
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn memcmp(a: *const u8, b: *const u8, n: usize) -> i32 {
                let mut i = 0;
                // SAFETY: every read is below `n`.
                unsafe {
                    while i + 8 <= n
                        && a.add(i).cast::<u64>().read_unaligned() == b.add(i).cast::<u64>().read_unaligned()
                    {
                        i += 8;
                    }
                    while i < n {
                        let (x, y) = (a.add(i).read(), b.add(i).read());
                        if x != y {
                            return i32::from(x) - i32::from(y);
                        }
                        i += 1;
                    }
                }
                0
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn bcmp(a: *const u8, b: *const u8, n: usize) -> i32 {
                // SAFETY: same contract.
                unsafe { memcmp(a, b, n) }
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn strlen(s: *const u8) -> usize {
                let mut n = 0;
                // SAFETY: the caller's string ends with a zero.
                while unsafe { s.add(n).read_volatile() } != 0 {
                    n += 1;
                }
                n
            }
        }

        #[cfg(target_arch = "x86")]
        mod __iron_rt_x86_mem {
            use core::ffi::c_void;
            use core::ptr::{read_volatile, write_volatile};

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn memset(
                dst: *mut c_void,
                val: i32,
                count: usize,
            ) -> *mut c_void {
                let word = val as u8 as u32 * 0x0101_0101;
                // SAFETY: caller guarantees `dst` is valid for `count` bytes (C mem*
                // contract): `count / 4` words and then the `count % 4` bytes left.
                unsafe {
                    core::arch::asm!(
                        "rep stosd", "mov ecx, {rest}", "rep stosb",
                        rest = in(reg) count % 4, inout("ecx") count / 4 => _,
                        inout("edi") dst => _, in("eax") word,
                        options(nostack, preserves_flags)
                    );
                }
                dst
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn memcpy(
                dst: *mut c_void,
                src: *const c_void,
                count: usize,
            ) -> *mut c_void {
                // SAFETY: caller guarantees both pointers are valid for `count` bytes (C
                // mem* contract); it copies upwards, which `memmove` relies on. The
                // compiler keeps `esi` for itself, so it is swapped in and out.
                unsafe {
                    core::arch::asm!(
                        "xchg esi, {src}", "rep movsd", "mov ecx, edx", "rep movsb",
                        "xchg esi, {src}",
                        src = inout(reg) src => _, in("edx") count % 4,
                        inout("ecx") count / 4 => _, inout("edi") dst => _,
                        options(nostack, preserves_flags)
                    );
                }
                dst
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn memmove(
                dst: *mut c_void,
                src: *const c_void,
                count: usize,
            ) -> *mut c_void {
                let d = dst.cast::<u8>();
                let s = src.cast::<u8>();
                if (dst as usize) <= (src as usize)
                    || (dst as usize) >= (src as usize).saturating_add(count)
                {
                    // SAFETY: same contract as this function: valid pointers for `count` bytes.
                    unsafe { memcpy(dst, src, count) }
                } else {
                    for i in (0..count).rev() {
                        // SAFETY: caller guarantees both pointers are valid for `count` bytes
                        // (C mem* contract) and `index < count`.
                        unsafe { write_volatile(d.add(i), read_volatile(s.add(i))) };
                    }
                    dst
                }
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn memcmp(
                left: *const c_void,
                right: *const c_void,
                count: usize,
            ) -> i32 {
                let l = left.cast::<u8>();
                let r = right.cast::<u8>();
                for i in 0..count {
                    // SAFETY: caller guarantees both pointers are valid for `count` bytes (C
                    // mem* contract) and `index < count`.
                    let a = unsafe { read_volatile(l.add(i)) };
                    // SAFETY: caller guarantees both pointers are valid for `count` bytes (C
                    // mem* contract) and `index < count`.
                    let b = unsafe { read_volatile(r.add(i)) };
                    if a != b {
                        return a as i32 - b as i32;
                    }
                }
                0
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn bcmp(
                left: *const c_void,
                right: *const c_void,
                count: usize,
            ) -> i32 {
                // SAFETY: same contract as this function: valid pointers for `count` bytes.
                unsafe { memcmp(left, right, count) }
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn strlen(s: *const u8) -> usize {
                let mut len = 0;
                // SAFETY: caller guarantees a NUL-terminated string, so every byte up to the
                // terminator is readable.
                while unsafe { read_volatile(s.add(len)) } != 0 {
                    len += 1;
                }
                len
            }
        }

        #[cfg(target_arch = "x86_64")]
        core::arch::global_asm!(
            r#"
            .section .text._start, "ax"
            .global _start
        _start:
            xor rbp, rbp
            mov rdi, rsp
            and rsp, -16
            call iron_rt_start
        "#
        );

        #[cfg(target_arch = "x86")]
        core::arch::global_asm!(
            r#"
            .section .text._start, "ax"
            .global _start
        _start:
            xor ebp, ebp
            mov eax, esp
            and esp, -16
            sub esp, 12
            push eax
            call iron_rt_start
        "#
        );

        #[cfg(target_arch = "aarch64")]
        core::arch::global_asm!(
            r#"
            .section .text._start, "ax"
            .global _start
        _start:
            mov x29, xzr
            mov x30, xzr
            mov x0, sp
            bl iron_rt_start
        "#
        );
    };
}

unsafe fn cstr_bytes(ptr: *const u8) -> &'static [u8] {
    if ptr.is_null() {
        return &[];
    }
    let mut len = 0usize;
    // SAFETY: NUL-terminated string from process stack (`argv`/`envp`).
    unsafe {
        while *ptr.add(len) != 0 {
            len += 1;
        }
        core::slice::from_raw_parts(ptr, len)
    }
}

/// Number of command-line arguments (`argc`).
pub fn argc() -> usize {
    ARGC.load(Ordering::Acquire)
}

/// Returns argument `index` as UTF-8.
pub fn arg(index: usize) -> Option<&'static str> {
    if index >= argc() {
        return None;
    }
    // SAFETY: `index < ARGC` and `ARGV` was populated by `iron_rt_start`.
    let ptr = unsafe { *ARGV.load(Ordering::Acquire).add(index) };
    core::str::from_utf8(unsafe { cstr_bytes(ptr) }).ok()
}

/// Iterator over UTF-8 command-line arguments.
pub fn args() -> impl Iterator<Item = &'static str> {
    (0..argc()).filter_map(arg)
}

pub struct FdWriter(pub usize);

impl Write for FdWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        sys::write_all(self.0, s.as_bytes()).map_err(|_| fmt::Error)
    }
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => {{
        use core::fmt::Write;
        let _ = write!($crate::FdWriter(1), $($arg)*);
    }};
}

#[macro_export]
macro_rules! println {
    () => { $crate::print!("\n") };
    ($($arg:tt)*) => {{
        use core::fmt::Write;
        let _ = writeln!($crate::FdWriter(1), $($arg)*);
    }};
}

#[macro_export]
macro_rules! eprint {
    ($($arg:tt)*) => {{
        use core::fmt::Write;
        let _ = write!($crate::FdWriter(2), $($arg)*);
    }};
}

#[macro_export]
macro_rules! eprintln {
    () => { $crate::eprint!("\n") };
    ($($arg:tt)*) => {{
        use core::fmt::Write;
        let _ = writeln!($crate::FdWriter(2), $($arg)*);
    }};
}

/// The `NAME=value` strings of the environment (empty outside a real start).
pub fn envs() -> impl Iterator<Item = &'static str> {
    let argv = ARGV.load(Ordering::Acquire);
    let mut index = argc() + 1;
    core::iter::from_fn(move || {
        if argv.is_null() {
            return None;
        }
        // SAFETY: `envp` follows `argv` and its NULL, and ends with a NULL.
        let ptr = unsafe { *argv.add(index) };
        if ptr.is_null() {
            return None;
        }
        index += 1;
        // SAFETY: NUL-terminated string from the process stack.
        Some(core::str::from_utf8(unsafe { cstr_bytes(ptr) }).unwrap_or(""))
    })
}

/// Value of an environment variable.
pub fn env(name: &str) -> Option<&'static str> {
    envs()
        .filter_map(|entry| entry.split_once('='))
        .find_map(|(key, value)| (key == name).then_some(value))
}
