//! W^X executable code buffer using raw Linux ABI syscalls.
//!
//! IRON OS follows the Linux numbers and calling convention on each
//! architecture, so this works in `#![no_std]` on IRON OS and in host tests on
//! Linux without any third-party crate or libc dependency.

use core::arch::asm;
use core::ptr::NonNull;

#[cfg(target_arch = "x86_64")]
const SYS_MMAP: usize = 9;
#[cfg(target_arch = "x86_64")]
const SYS_MPROTECT: usize = 10;
#[cfg(target_arch = "x86_64")]
const SYS_MUNMAP: usize = 11;
/// `mmap2`: the offset, always 0 here, counts pages.
#[cfg(target_arch = "x86")]
const SYS_MMAP: usize = 192;
#[cfg(target_arch = "x86")]
const SYS_MPROTECT: usize = 125;
#[cfg(target_arch = "x86")]
const SYS_MUNMAP: usize = 91;
#[cfg(target_arch = "aarch64")]
const SYS_MMAP: usize = 222;
#[cfg(target_arch = "aarch64")]
const SYS_MPROTECT: usize = 226;
#[cfg(target_arch = "aarch64")]
const SYS_MUNMAP: usize = 215;

const PROT_READ: usize = 1;
const PROT_WRITE: usize = 2;
const PROT_EXEC: usize = 4;

const MAP_PRIVATE: usize = 0x02;
const MAP_ANONYMOUS: usize = 0x20;

const PAGE_SIZE: usize = 4096;

/// An immutable, executable (`R-X`) page-aligned region holding compiled x86-64
/// machine code. Unmapped automatically on [`Drop`].
pub struct CodeBuf {
    ptr: NonNull<u8>,
    len: usize,
}

impl core::fmt::Debug for CodeBuf {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CodeBuf")
            .field("ptr", &self.ptr)
            .field("len", &self.len)
            .finish()
    }
}

impl CodeBuf {
    /// Allocates RW pages, copies `code`, then flips protection to RX (W^X).
    /// Returns `None` if the OS refuses anonymous or executable mappings.
    pub fn from_bytes(code: &[u8]) -> Option<CodeBuf> {
        if code.is_empty() {
            return None;
        }
        let len = code.len().checked_add(PAGE_SIZE - 1)? & !(PAGE_SIZE - 1);
        let raw = unsafe {
            syscall6(
                SYS_MMAP,
                0,
                len,
                PROT_READ | PROT_WRITE,
                MAP_PRIVATE | MAP_ANONYMOUS,
                usize::MAX, // fd = -1
                0,
            )
        };
        if is_err(raw) || raw == 0 {
            return None;
        }
        let ptr = NonNull::new(raw as *mut u8)?;
        unsafe {
            core::ptr::copy_nonoverlapping(code.as_ptr(), ptr.as_ptr(), code.len());
            // On AArch64 the kernel also makes the instruction cache coherent.
            let prot = PROT_READ | PROT_EXEC;
            let rc = syscall6(SYS_MPROTECT, raw as usize, len, prot, 0, 0, 0);
            if is_err(rc) {
                let _ = syscall6(SYS_MUNMAP, raw as usize, len, 0, 0, 0, 0);
                return None;
            }
        }
        Some(CodeBuf { ptr, len })
    }

    /// Pointer to the instruction at `offset` bytes into this buffer.
    #[inline(always)]
    pub fn entry(&self, offset: usize) -> *const u8 {
        debug_assert!(offset < self.len);
        unsafe { self.ptr.as_ptr().add(offset) }
    }

    #[cfg(test)]
    pub fn byte_len(&self) -> usize {
        self.len
    }
}

impl Drop for CodeBuf {
    fn drop(&mut self) {
        unsafe {
            let _ = syscall6(SYS_MUNMAP, self.ptr.as_ptr() as usize, self.len, 0, 0, 0, 0);
        }
    }
}

#[inline(always)]
fn is_err(ret: isize) -> bool {
    // Linux / IRON OS syscalls return -4095..-1 on error.
    (-4095..0).contains(&ret)
}

#[cfg(target_arch = "x86")]
unsafe fn syscall6(
    num: usize,
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
    a6: usize,
) -> isize {
    // LLVM keeps some of these registers to itself, so all are loaded by hand.
    let args = [num, a1, a2, a3, a4, a5, a6];
    let ret: isize;
    unsafe {
        asm!(
            "push ebp",
            "push ebx",
            "push esi",
            "push edi",
            "mov ebx, [eax + 4]",
            "mov ecx, [eax + 8]",
            "mov edx, [eax + 12]",
            "mov esi, [eax + 16]",
            "mov edi, [eax + 20]",
            "mov ebp, [eax + 24]",
            "mov eax, [eax]",
            "int 0x80",
            "pop edi",
            "pop esi",
            "pop ebx",
            "pop ebp",
            inlateout("eax") args.as_ptr() => ret,
            out("ecx") _,
            out("edx") _,
        );
    }
    ret
}

#[cfg(target_arch = "aarch64")]
unsafe fn syscall6(
    num: usize,
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
    a6: usize,
) -> isize {
    let ret: isize;
    unsafe {
        asm!(
            "svc 0",
            in("x8") num,
            inlateout("x0") a1 => ret,
            in("x1") a2,
            in("x2") a3,
            in("x3") a4,
            in("x4") a5,
            in("x5") a6,
            options(nostack),
        );
    }
    ret
}

#[cfg(target_arch = "x86_64")]
unsafe fn syscall6(
    num: usize,
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
    a6: usize,
) -> isize {
    let ret: isize;
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") num as isize => ret,
            in("rdi") a1,
            in("rsi") a2,
            in("rdx") a3,
            in("r10") a4,
            in("r8") a5,
            in("r9") a6,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    ret
}

#[cfg(all(test, any(target_arch = "x86_64", target_arch = "x86")))]
mod tests {
    use super::*;

    #[test]
    fn executes_wx_machine_code() {
        // mov eax, 42; ret
        let code = [0xb8, 42, 0, 0, 0, 0xc3];
        let buf = CodeBuf::from_bytes(&code).expect("W^X mmap+mprotect works");
        assert_eq!(buf.byte_len(), PAGE_SIZE);
        let f: extern "C" fn() -> i32 = unsafe { core::mem::transmute(buf.entry(0)) };
        assert_eq!(f(), 42);
    }
}
