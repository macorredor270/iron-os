//! Minimal freestanding C memory intrinsics used by compiler-generated code.
//! Volatile accesses prevent the optimizer from lowering these routines back
//! into recursive calls to the same intrinsic.
//! They are not exported in host unit tests, where the C library provides them.

use core::ffi::c_void;
use core::ptr::{read_volatile, write_volatile};

/// # Safety
///
/// `destination` must be valid for writes of `count` bytes.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn memset(destination: *mut c_void, value: i32, count: usize) -> *mut c_void {
    let destination = destination.cast::<u8>();
    for index in 0..count {
        // SAFETY: caller guarantees both pointers are valid for `count` bytes (C mem* contract)
        // and `index < count`.
        unsafe { write_volatile(destination.add(index), value as u8) };
    }
    destination.cast::<c_void>()
}

/// # Safety
///
/// `destination` must be valid for writes and `source` for reads of `count` bytes, and the regions must not overlap.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn memcpy(
    destination: *mut c_void,
    source: *const c_void,
    count: usize,
) -> *mut c_void {
    let destination_bytes = destination.cast::<u8>();
    let source_bytes = source.cast::<u8>();
    for index in 0..count {
        // SAFETY: caller guarantees both pointers are valid for `count` bytes (C mem* contract)
        // and `index < count`.
        let byte = unsafe { read_volatile(source_bytes.add(index)) };
        // SAFETY: caller guarantees both pointers are valid for `count` bytes (C mem* contract)
        // and `index < count`.
        unsafe { write_volatile(destination_bytes.add(index), byte) };
    }
    destination
}

/// # Safety
///
/// `destination` must be valid for writes and `source` for reads of `count` bytes; the regions may overlap.
#[cfg_attr(not(test), unsafe(no_mangle))]
pub unsafe extern "C" fn memmove(
    destination: *mut c_void,
    source: *const c_void,
    count: usize,
) -> *mut c_void {
    let destination_bytes = destination.cast::<u8>();
    let source_bytes = source.cast::<u8>();
    let destination_address = destination as usize;
    let source_address = source as usize;
    if destination_address <= source_address
        || destination_address >= source_address.saturating_add(count)
    {
        // SAFETY: same contract as this function: valid pointers for `count` bytes.
        unsafe { memcpy(destination, source, count) }
    } else {
        for index in (0..count).rev() {
            // SAFETY: caller guarantees both pointers are valid for `count` bytes (C mem*
            // contract) and `index < count`.
            let byte = unsafe { read_volatile(source_bytes.add(index)) };
            // SAFETY: caller guarantees both pointers are valid for `count` bytes (C mem*
            // contract) and `index < count`.
            unsafe { write_volatile(destination_bytes.add(index), byte) };
        }
        destination
    }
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
