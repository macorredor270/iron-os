//! Size-class allocator in front of a general one: allocating or freeing a
//! block of up to [`SMALL`] bytes pops or pushes a list, whatever the heap's
//! size. Small blocks carry no header and stay in their class once freed.
#![no_std]

use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

const ALIGN: usize = 16;
/// Largest block kept in a class; bigger ones go straight to the back end.
const SMALL: usize = 32 << 10;
/// Steps of 16 bytes up to 512, then four steps per doubling up to `SMALL`.
const CLASSES: usize = 32 + 6 * 4;
/// Blocks up to this size are cut from a shared region.
const CUT: usize = 1 << 10;
/// Leaves room for the 16-byte header `iron-rt` puts before each block, so a
/// region takes four whole pages.
const REGION: usize = (16 << 10) - 16;

struct Free {
    next: *mut Free,
}

struct Lists {
    free: [*mut Free; CLASSES],
    /// Unused part of the current region.
    next: usize,
    end: usize,
}

/// `B` serves the regions and the large blocks. A small block is always handed
/// out by this allocator, so `B` never sees one freed.
pub struct SizeClasses<B> {
    lock: AtomicBool,
    lists: UnsafeCell<Lists>,
    back: B,
}

// SAFETY: `lists` is only touched while `lock` is held.
unsafe impl<B: Sync> Sync for SizeClasses<B> {}

/// Class of a size in `1..=SMALL` and the bytes its blocks have.
#[inline]
fn class(size: usize) -> (usize, usize) {
    if size <= 512 {
        let i = (size - 1) / 16;
        return (i, (i + 1) * 16);
    }
    let shift = (size - 1).ilog2() - 2;
    let step = (size - 1) >> shift;
    (
        32 + (shift as usize - 7) * 4 + (step & 3),
        (step + 1) << shift,
    )
}

#[inline]
fn is_small(layout: Layout) -> bool {
    layout.size() <= SMALL && layout.align() <= ALIGN && layout.size() != 0
}

impl<B: GlobalAlloc> SizeClasses<B> {
    pub const fn new(back: B) -> Self {
        Self {
            lock: AtomicBool::new(false),
            lists: UnsafeCell::new(Lists {
                free: [ptr::null_mut(); CLASSES],
                next: 0,
                end: 0,
            }),
            back,
        }
    }

    #[inline]
    fn locked<T>(&self, work: impl FnOnce(&mut Lists) -> T) -> T {
        while self.lock.swap(true, Ordering::Acquire) {
            core::hint::spin_loop();
        }
        // SAFETY: the lock gives exclusive access until it is released.
        let out = work(unsafe { &mut *self.lists.get() });
        self.lock.store(false, Ordering::Release);
        out
    }

    /// A new block for a class whose list is empty.
    #[cold]
    fn refill(&self, lists: &mut Lists, bytes: usize) -> *mut u8 {
        if bytes > CUT {
            // SAFETY: `bytes` is a non-zero multiple of `ALIGN` below `SMALL`.
            return unsafe {
                self.back
                    .alloc(Layout::from_size_align_unchecked(bytes, ALIGN))
            };
        }
        if lists.end - lists.next < bytes {
            // SAFETY: constant, valid, non-zero layout.
            let region = unsafe {
                self.back
                    .alloc(Layout::from_size_align_unchecked(REGION, ALIGN))
            };
            if region.is_null() {
                return region;
            }
            // What is left of the old region is a multiple of 16 below 1 KiB:
            // keep it as a block of the largest class it can hold.
            let mut left = lists.end - lists.next;
            while left != 0 {
                let (mut i, mut size) = class(left);
                if size > left {
                    i -= 1;
                    size = 512 + (i - 31) * 128;
                }
                let block = lists.next as *mut Free;
                // SAFETY: `size` unused bytes of the region start at `next`.
                unsafe { (*block).next = lists.free[i] };
                lists.free[i] = block;
                lists.next += size;
                left -= size;
            }
            lists.next = region as usize;
            lists.end = lists.next + REGION;
        }
        let block = lists.next as *mut u8;
        lists.next += bytes;
        block
    }
}

// SAFETY: a small block belongs to one owner at a time (it leaves its list
// when allocated, enters it when freed), has at least the bytes asked for and
// is aligned to 16; everything else is the back end's.
unsafe impl<B: GlobalAlloc> GlobalAlloc for SizeClasses<B> {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if !is_small(layout) {
            // SAFETY: the caller's contract, passed on.
            return unsafe { self.back.alloc(layout) };
        }
        let (i, bytes) = class(layout.size());
        self.locked(|lists| {
            let block = lists.free[i];
            if block.is_null() {
                return self.refill(lists, bytes);
            }
            // SAFETY: blocks in a list are free and start with a `Free`.
            lists.free[i] = unsafe { (*block).next };
            block.cast()
        })
    }

    #[inline]
    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        if !is_small(layout) {
            // SAFETY: a block of this layout came from the back end.
            return unsafe { self.back.dealloc(block, layout) };
        }
        let (i, _) = class(layout.size());
        self.locked(|lists| {
            let block = block.cast::<Free>();
            // SAFETY: the caller gives the block back; it has 16 bytes or more.
            unsafe { (*block).next = lists.free[i] };
            lists.free[i] = block;
        });
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if !is_small(layout) {
            // SAFETY: the caller's contract, passed on.
            return unsafe { self.back.alloc_zeroed(layout) };
        }
        // SAFETY: the block has `layout.size()` bytes.
        unsafe {
            let block = self.alloc(layout);
            if !block.is_null() {
                ptr::write_bytes(block, 0, layout.size());
            }
            block
        }
    }

    unsafe fn realloc(&self, block: *mut u8, old: Layout, size: usize) -> *mut u8 {
        // SAFETY: the caller guarantees `size` is valid for this alignment.
        let new = unsafe { Layout::from_size_align_unchecked(size, old.align()) };
        match (is_small(old), is_small(new)) {
            (true, true) if class(old.size()) == class(size) => return block,
            // SAFETY: both sizes belong to the back end, which owns the block.
            (false, false) => return unsafe { self.back.realloc(block, old, size) },
            _ => {}
        }
        // SAFETY: two distinct blocks of at least the bytes copied.
        unsafe {
            let to = self.alloc(new);
            if !to.is_null() {
                ptr::copy_nonoverlapping(block, to, old.size().min(size));
                self.dealloc(block, old);
            }
            to
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::alloc::System;
    use std::vec::Vec;

    #[test]
    fn classes_are_tight_and_in_order() {
        let mut last = (0, 16);
        for size in 1..=SMALL {
            let (i, bytes) = class(size);
            assert!(i < CLASSES && bytes >= size && bytes % ALIGN == 0);
            assert!(bytes - size < 16.max(size / 4 + 1), "{size} -> {bytes}");
            assert!((i, bytes) == last || (i == last.0 + 1 && size == last.1 + 1));
            last = (i, bytes);
        }
        assert_eq!(last, (CLASSES - 1, SMALL));
    }

    /// Every live block keeps its own pattern through a long random run.
    #[test]
    fn blocks_never_overlap() {
        let heap = SizeClasses::new(System);
        let mut live: Vec<(*mut u8, Layout, u8)> = Vec::new();
        let mut seed = 1u64;
        let mut random = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as usize % n
        };
        let check = |block: *mut u8, len: usize, mark: u8| {
            // SAFETY: the block is live and has `len` bytes.
            let bytes = unsafe { core::slice::from_raw_parts(block, len) };
            assert!(bytes.iter().all(|b| *b == mark));
        };
        for turn in 0..60_000usize {
            let mark = turn as u8;
            let most = [48, 700, 5000, 70_000][random(4)];
            let size = 1 + random(most);
            let align = [1, 8, 16, 64][random(4)];
            let layout = Layout::from_size_align(size, align).unwrap();
            // SAFETY: layouts are non-zero and every block is freed once with
            // the layout it has.
            unsafe {
                match random(5) {
                    0 | 1 if live.len() > 300 => {
                        let (block, layout, mark) = live.swap_remove(random(live.len()));
                        check(block, layout.size(), mark);
                        heap.dealloc(block, layout);
                    }
                    2 if !live.is_empty() => {
                        let at = random(live.len());
                        let (block, old, was) = live[at];
                        let to = heap.realloc(block, old, size);
                        check(to, old.size().min(size), was);
                        ptr::write_bytes(to, mark, size);
                        live[at] = (
                            to,
                            Layout::from_size_align(size, old.align()).unwrap(),
                            mark,
                        );
                    }
                    3 => {
                        let block = heap.alloc_zeroed(layout);
                        check(block, size, 0);
                        ptr::write_bytes(block, mark, size);
                        live.push((block, layout, mark));
                    }
                    _ => {
                        let block = heap.alloc(layout);
                        assert_eq!(block as usize % align, 0);
                        ptr::write_bytes(block, mark, size);
                        live.push((block, layout, mark));
                    }
                }
            }
        }
        for (block, layout, mark) in live {
            check(block, layout.size(), mark);
            // SAFETY: as above.
            unsafe { heap.dealloc(block, layout) };
        }
    }
}
