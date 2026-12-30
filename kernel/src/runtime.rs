//! Minimal freestanding C memory intrinsics used by compiler-generated code.
//! Volatile accesses prevent the optimizer from lowering these routines back
//! into recursive calls to the same intrinsic.
//! They are not exported in host unit tests, where the C library provides them.

use core::ffi::c_void;
use core::ptr::{read_volatile, write_volatile};

/// Fills `n` bytes. The string instructions move a cache line at a time.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline(always)]
unsafe fn fill(d: *mut u8, value: u8, n: usize) {
    // SAFETY: the caller gives `n` writable bytes; the direction flag is clear (ABI).
    unsafe {
        #[cfg(target_arch = "x86_64")]
        core::arch::asm!("rep stosb", inout("rcx") n => _, inout("rdi") d => _,
            in("al") value, options(nostack, preserves_flags));
        #[cfg(target_arch = "x86")]
        core::arch::asm!("rep stosb", inout("ecx") n => _, inout("edi") d => _,
            in("al") value, options(nostack, preserves_flags));
    }
}

/// Copies `n` bytes upwards.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline(always)]
unsafe fn copy_up(d: *mut u8, s: *const u8, n: usize) {
    // SAFETY: the caller gives `n` valid bytes at both; the direction flag is clear
    // (ABI). On x86-32 the compiler keeps `esi` for itself, so it is swapped.
    unsafe {
        #[cfg(target_arch = "x86_64")]
        core::arch::asm!("rep movsb", inout("rcx") n => _, inout("rdi") d => _,
            inout("rsi") s => _, options(nostack, preserves_flags));
        #[cfg(target_arch = "x86")]
        core::arch::asm!("xchg esi, {s}", "rep movsb", "xchg esi, {s}",
            s = inout(reg) s => _, inout("ecx") n => _, inout("edi") d => _,
            options(nostack, preserves_flags));
    }
}

/// Fills `n` bytes, whole aligned words where it can: with the MMU off, memory
/// takes no unaligned access.
#[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
#[inline(always)]
unsafe fn fill(d: *mut u8, value: u8, n: usize) {
    let word = usize::from_ne_bytes([value; size_of::<usize>()]);
    let mut i = 0;
    // SAFETY: every write is below `n`, and word writes are aligned.
    unsafe {
        while i < n && !(d as usize + i).is_multiple_of(size_of::<usize>()) {
            write_volatile(d.add(i), value);
            i += 1;
        }
        while i + size_of::<usize>() <= n {
            write_volatile(d.add(i).cast::<usize>(), word);
            i += size_of::<usize>();
        }
        while i < n {
            write_volatile(d.add(i), value);
            i += 1;
        }
    }
}

/// Copies `n` bytes upwards, whole words when both ends can be aligned.
#[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
#[inline(always)]
unsafe fn copy_up(d: *mut u8, s: *const u8, n: usize) {
    const W: usize = size_of::<usize>();
    let mut i = 0;
    // SAFETY: every access is below `n`, and word accesses are aligned.
    unsafe {
        if (d as usize ^ s as usize).is_multiple_of(W) {
            while i < n && !(d as usize + i).is_multiple_of(W) {
                write_volatile(d.add(i), read_volatile(s.add(i)));
                i += 1;
            }
            while i + 4 * W <= n {
                let (from, to) = (s.add(i).cast::<usize>(), d.add(i).cast::<usize>());
                let words = [
                    read_volatile(from),
                    read_volatile(from.add(1)),
                    read_volatile(from.add(2)),
                    read_volatile(from.add(3)),
                ];
                write_volatile(to, words[0]);
                write_volatile(to.add(1), words[1]);
                write_volatile(to.add(2), words[2]);
                write_volatile(to.add(3), words[3]);
                i += 4 * W;
            }
        }
        while i < n {
            write_volatile(d.add(i), read_volatile(s.add(i)));
            i += 1;
        }
    }
}

/// # Safety
/// `destination` must be valid for `count` bytes.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn memset(destination: *mut c_void, value: i32, count: usize) -> *mut c_void {
    // SAFETY: same contract.
    unsafe { fill(destination.cast(), value as u8, count) };
    destination
}

/// # Safety
/// Both pointers must be valid for `count` bytes, without overlap.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn memcpy(
    destination: *mut c_void,
    source: *const c_void,
    count: usize,
) -> *mut c_void {
    // SAFETY: same contract.
    unsafe { copy_up(destination.cast(), source.cast(), count) };
    destination
}

/// # Safety
/// Both pointers must be valid for `count` bytes; they may overlap.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn memmove(
    destination: *mut c_void,
    source: *const c_void,
    count: usize,
) -> *mut c_void {
    let (d, s) = (destination.cast::<u8>(), source.cast::<u8>());
    let ahead = (d as usize).wrapping_sub(s as usize);
    // SAFETY: valid for `count` bytes (contract). Going up is right unless the
    // destination starts inside the source; then the copy goes down.
    unsafe {
        if ahead >= count {
            copy_up(d, s, count);
        } else if ahead > 0 {
            const W: usize = size_of::<usize>();
            let mut i = count;
            // Words may go down when they do not overlap each other.
            if ahead.is_multiple_of(W) {
                while i > 0 && !(d as usize + i).is_multiple_of(W) {
                    i -= 1;
                    write_volatile(d.add(i), read_volatile(s.add(i)));
                }
                while i >= W {
                    i -= W;
                    let word = read_volatile(s.add(i).cast::<usize>());
                    write_volatile(d.add(i).cast::<usize>(), word);
                }
            }
            while i > 0 {
                i -= 1;
                write_volatile(d.add(i), read_volatile(s.add(i)));
            }
        }
    }
    destination
}

/// # Safety
///
/// `left` and `right` must each be valid for reads of `count` bytes.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn memcmp(left: *const c_void, right: *const c_void, count: usize) -> i32 {
    let left = left.cast::<u8>();
    let right = right.cast::<u8>();
    for index in 0..count {
        // SAFETY: caller guarantees both pointers are valid for `count` bytes (C mem* contract)
        // and `index < count`.
        let a = unsafe { read_volatile(left.add(index)) };
        // SAFETY: caller guarantees both pointers are valid for `count` bytes (C mem* contract)
        // and `index < count`.
        let b = unsafe { read_volatile(right.add(index)) };
        if a != b {
            return a as i32 - b as i32;
        }
    }
    0
}

/// Equality-only comparison: zero when equal, non-zero otherwise. LLVM emits
/// it for slice/`str` equality (e.g. `match` on string literals).
///
/// # Safety
///
/// `left` and `right` must each be valid for reads of `count` bytes.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn bcmp(left: *const c_void, right: *const c_void, count: usize) -> i32 {
    // SAFETY: same contract as this function: valid pointers for `count` bytes.
    unsafe { memcmp(left, right, count) }
}

#[cfg(test)]
mod tests {
    use super::{bcmp, memcmp, memcpy, memmove, memset};

    #[test]
    fn bcmp_reports_equality_only() {
        let a = *b"iron  ";
        let b = *b"iron65";
        // SAFETY: pointers come from live local arrays/buffers that hold at least `count`
        // bytes.
        unsafe {
            assert_eq!(bcmp(a.as_ptr().cast(), a.as_ptr().cast(), 6), 0);
            assert_ne!(bcmp(a.as_ptr().cast(), b.as_ptr().cast(), 6), 0);
            assert_eq!(bcmp(a.as_ptr().cast(), b.as_ptr().cast(), 0), 0);
        }
    }
    use core::ffi::c_void;

    #[test]
    fn memset_and_memcpy_copy_exact_bytes() {
        let mut buffer = [0u8; 8];
        // SAFETY: pointers come from live local arrays/buffers that hold at least `count`
        // bytes.
        unsafe { memset(buffer.as_mut_ptr().cast::<c_void>(), 0x1ab, 5) };
        assert_eq!(buffer, [0xab, 0xab, 0xab, 0xab, 0xab, 0, 0, 0]);
        let source = [1u8, 2, 3, 4];
        // SAFETY: pointers come from live local arrays/buffers that hold at least `count`
        // bytes.
        unsafe { memcpy(buffer.as_mut_ptr().cast(), source.as_ptr().cast(), 4) };
        assert_eq!(buffer, [1, 2, 3, 4, 0xab, 0, 0, 0]);
    }

    #[test]
    fn memmove_handles_both_overlap_directions() {
        let mut forward = [1u8, 2, 3, 4, 5, 6];
        let base = forward.as_mut_ptr();
        // SAFETY: pointers come from live local arrays/buffers that hold at least `count`
        // bytes.
        unsafe { memmove(base.add(2).cast(), base.cast::<c_void>(), 4) };
        assert_eq!(forward, [1, 2, 1, 2, 3, 4]);

        let mut backward = [1u8, 2, 3, 4, 5, 6];
        let base = backward.as_mut_ptr();
        // SAFETY: pointers come from live local arrays/buffers that hold at least `count`
        // bytes.
        unsafe { memmove(base.cast(), base.add(2).cast::<c_void>(), 4) };
        assert_eq!(backward, [3, 4, 5, 6, 5, 6]);
    }

    #[test]
    fn memcmp_orders_unsigned_bytes() {
        let a = [1u8, 0x80];
        let b = [1u8, 0x7f];
        // SAFETY: pointers come from live local arrays/buffers that hold at least `count`
        // bytes.
        unsafe {
            assert_eq!(memcmp(a.as_ptr().cast(), a.as_ptr().cast(), 2), 0);
            assert!(memcmp(a.as_ptr().cast(), b.as_ptr().cast(), 2) > 0);
            assert!(memcmp(b.as_ptr().cast(), a.as_ptr().cast(), 2) < 0);
        }
    }
}
