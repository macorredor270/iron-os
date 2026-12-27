//! W^X executable code buffer using raw x86-64 Linux ABI syscalls.
//!
//! Both Linux x86-64 and IRON OS x86-64 expose `SYS_mmap` (9), `SYS_mprotect`
//! (10) and `SYS_munmap` (11) with the exact same calling convention and flags,
//! so this works identically in `#![no_std]` on IRON OS and in host tests on
//! Linux without any third-party crate or libc dependency.

use core::arch::asm;
use core::ptr::NonNull;

const SYS_MMAP: usize = 9;
const SYS_MPROTECT: usize = 10;
const SYS_MUNMAP: usize = 11;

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
            let rc = syscall3(SYS_MPROTECT, raw as usize, len, PROT_READ | PROT_EXEC);
            if is_err(rc) {
                let _ = syscall2(SYS_MUNMAP, raw as usize, len);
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
            let _ = syscall2(SYS_MUNMAP, self.ptr.as_ptr() as usize, self.len);
        }
    }
}

#[inline(always)]
fn is_err(ret: isize) -> bool {
    // Linux / IRON OS syscalls return -4095..-1 on error.
    (-4095..0).contains(&ret)
}

#[inline(always)]
unsafe fn syscall2(num: usize, a1: usize, a2: usize) -> isize {
    let ret: isize;
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") num as isize => ret,
            in("rdi") a1,
            in("rsi") a2,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    ret
}

#[inline(always)]
unsafe fn syscall3(num: usize, a1: usize, a2: usize, a3: usize) -> isize {
    let ret: isize;
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") num as isize => ret,
            in("rdi") a1,
            in("rsi") a2,
            in("rdx") a3,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    ret
}

#[inline(always)]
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

#[cfg(test)]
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
