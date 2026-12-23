//! Only for the windows-msvc stand-in target: its `core` expects a C runtime
//! for these; the real UEFI targets ship them.

use core::arch::asm;
use core::ffi::c_void;

// Referenced by the prebuilt `core`; never used with `panic = "abort"`.
#[unsafe(no_mangle)]
static _fltused: i32 = 0;
#[unsafe(no_mangle)]
extern "C" fn __CxxFrameHandler3() {}

#[unsafe(no_mangle)]
unsafe extern "C" fn memcpy(to: *mut c_void, from: *const c_void, count: usize) -> *mut c_void {
    // SAFETY: C contract. rsi/rdi are callee-saved in this ABI, hence the swaps.
    unsafe {
        asm!("xchg rsi, {from}", "xchg rdi, {to}", "rep movsb", "xchg rsi, {from}", "xchg rdi, {to}",
            from = inout(reg) from => _, to = inout(reg) to => _, inout("rcx") count => _);
    }
    to
}

#[unsafe(no_mangle)]
unsafe extern "C" fn memset(to: *mut c_void, value: i32, count: usize) -> *mut c_void {
    // SAFETY: C contract.
    unsafe {
        asm!("xchg rdi, {to}", "rep stosb", "xchg rdi, {to}",
            to = inout(reg) to => _, inout("rcx") count => _, in("al") value as u8);
    }
    to
}

#[unsafe(no_mangle)]
unsafe extern "C" fn memcmp(a: *const c_void, b: *const c_void, count: usize) -> i32 {
    for i in 0..count {
        // SAFETY: C contract.
        let (x, y) = unsafe { (a.cast::<u8>().add(i).read(), b.cast::<u8>().add(i).read()) };
        if x != y {
            return i32::from(x) - i32::from(y);
        }
    }
    0
}
