//! Size-class allocator in front of a general one. Each page of 4 KiB holds
//! blocks of one size, so allocating or freeing up to [`SMALL`] bytes takes a
//! few steps whatever the heap's size. A page left empty serves any size.
#![no_std]

mod heap;
pub use heap::{Heap, Region};

use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

const ALIGN: usize = 16;
/// Largest block kept in a page; bigger ones go straight to the back end.
const SMALL: usize = 512;
/// One class every 16 bytes.
const CLASSES: usize = SMALL / ALIGN;
const PAGE: usize = 4096;
/// Bytes of a page in use; the rest is room for the back end's own header, so
/// that chunks can lie one after another.
const LIMIT: usize = PAGE - ALIGN;
/// Where a page's blocks start, after its header.
const FIRST: usize = size_of::<Page>().next_multiple_of(ALIGN);

/// A value used by one thread at a time.
struct Lock<T> {
    held: AtomicBool,
    value: UnsafeCell<T>,
}

// SAFETY: `value` is only touched while `held` is set, and its pointers lead to
// memory that belongs to the allocator, not to a thread.
unsafe impl<T> Sync for Lock<T> {}

impl<T> Lock<T> {
    const fn new(value: T) -> Self {
        Self {
            held: AtomicBool::new(false),
            value: UnsafeCell::new(value),
        }
    }

    #[inline]
    fn with<O>(&self, work: impl FnOnce(&mut T) -> O) -> O {
        while self.held.swap(true, Ordering::Acquire) {
            core::hint::spin_loop();
        }
        // SAFETY: the lock gives exclusive access until it is released.
        let out = work(unsafe { &mut *self.value.get() });
        self.held.store(false, Ordering::Release);
        out
    }
}

struct Free {
    next: *mut Free,
}

/// Header at the start of each page.
struct Page {
    /// Blocks given back.
    free: *mut Free,
    /// Neighbours among the pages of this class with room.
    next: *mut Page,
    prev: *mut Page,
    /// Offset of the first block never handed out.
    fresh: usize,
    /// Blocks in use.
    used: usize,
}

impl Page {
    fn is_full(&self, bytes: usize) -> bool {
        self.free.is_null() && self.fresh + bytes > LIMIT
    }
}

struct Pages {
    /// Pages with room, by class.
    room: [*mut Page; CLASSES],
    /// Pages without blocks, linked by `next`.
    empty: *mut Page,
}

/// `B` serves the pages, `CHUNK` bytes at a time, and the large blocks. A small
/// block always comes from a page, so `B` never sees one freed.
pub struct SizeClasses<B, const CHUNK: usize> {
    pages: Lock<Pages>,
    back: B,
}

/// Class of a size in `1..=SMALL` and the bytes its blocks have.
#[inline]
fn class(size: usize) -> (usize, usize) {
    let i = (size - 1) / ALIGN;
    (i, (i + 1) * ALIGN)
}

#[inline]
fn is_small(layout: Layout) -> bool {
    layout.size() <= SMALL && layout.align() <= ALIGN && layout.size() != 0
}

impl<B: GlobalAlloc, const CHUNK: usize> SizeClasses<B, CHUNK> {
    pub const fn new(back: B) -> Self {
        assert!(CHUNK != 0 && CHUNK.is_multiple_of(PAGE));
        Self {
            pages: Lock::new(Pages {
                room: [ptr::null_mut(); CLASSES],
                empty: ptr::null_mut(),
            }),
            back,
        }
    }

    /// Gives class `i`, which has no page with room, an empty one.
    #[cold]
    fn refill(&self, pages: &mut Pages, i: usize) -> *mut Page {
        if pages.empty.is_null() {
            // SAFETY: `CHUNK` is a multiple of `PAGE`, a power of two.
            let chunk = unsafe {
                self.back
                    .alloc(Layout::from_size_align_unchecked(CHUNK - ALIGN, PAGE))
            };
            if chunk.is_null() {
                return ptr::null_mut();
            }
            for at in (0..CHUNK).step_by(PAGE).rev() {
                // SAFETY: the chunk has an aligned page at `at`, of `LIMIT` bytes.
                unsafe {
                    let page = chunk.add(at).cast::<Page>();
                    (*page).next = pages.empty;
                    pages.empty = page;
                }
            }
        }
        let page = pages.empty;
        // SAFETY: pages in `empty` hold no blocks; only their header is used.
        unsafe {
            pages.empty = (*page).next;
            page.write(Page {
                free: ptr::null_mut(),
                next: ptr::null_mut(),
                prev: ptr::null_mut(),
                fresh: FIRST,
                used: 0,
            });
        }
        pages.room[i] = page;
        page
    }
}

// SAFETY: a small block belongs to one owner at a time (its page hands it out
// once until it is given back), has at least the bytes asked for and is
// aligned to 16; everything else is the back end's.
unsafe impl<B: GlobalAlloc, const CHUNK: usize> GlobalAlloc for SizeClasses<B, CHUNK> {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if !is_small(layout) {
            // SAFETY: the caller's contract, passed on.
            return unsafe { self.back.alloc(layout) };
        }
        let (i, bytes) = class(layout.size());
        self.pages.with(|pages| {
            let mut page = pages.room[i];
            if page.is_null() {
                page = self.refill(pages, i);
                if page.is_null() {
                    return ptr::null_mut();
                }
            }
            // SAFETY: pages in `room` are live and have a block left, given
            // back or fresh; links lead to live pages of the same list.
            unsafe {
                let block = (*page).free;
                let block = if block.is_null() {
                    let at = (*page).fresh;
                    (*page).fresh = at + bytes;
                    page.cast::<u8>().add(at)
                } else {
                    (*page).free = (*block).next;
                    block.cast()
                };
                (*page).used += 1;
                if (*page).is_full(bytes) {
                    let next = (*page).next;
                    pages.room[i] = next;
                    if !next.is_null() {
                        (*next).prev = ptr::null_mut();
                    }
                }
                block
            }
        })
    }

    #[inline]
    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        if !is_small(layout) {
            // SAFETY: a block of this layout came from the back end.
            return unsafe { self.back.dealloc(block, layout) };
        }
        let (i, bytes) = class(layout.size());
        self.pages.with(|pages| {
            // SAFETY: the caller gives back a block of this class, which has 16
            // bytes or more and lies in a page that starts at a multiple of
            // `PAGE`; links lead to live pages of the same list.
            unsafe {
                let page = block.sub(block.addr() % PAGE).cast::<Page>();
                let was_full = (*page).is_full(bytes);
                let block = block.cast::<Free>();
                (*block).next = (*page).free;
                (*page).free = block;
                (*page).used -= 1;
                if was_full {
                    let next = pages.room[i];
                    (*page).next = next;
                    (*page).prev = ptr::null_mut();
                    if !next.is_null() {
                        (*next).prev = page;
                    }
                    pages.room[i] = page;
                } else if (*page).used == 0 {
                    let (prev, next) = ((*page).prev, (*page).next);
                    // The only page with room stays, or a lone block going
                    // back and forth would set one up each time.
                    if prev.is_null() && next.is_null() {
                        return;
                    }
                    if prev.is_null() {
                        pages.room[i] = next;
                    } else {
                        (*prev).next = next;
                    }
                    if !next.is_null() {
                        (*next).prev = prev;
                    }
                    (*page).next = pages.empty;
                    pages.empty = page;
                }
            }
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
    use core::sync::atomic::AtomicUsize;
    use std::alloc::System;
    use std::collections::BTreeSet;
    use std::vec::Vec;

    #[test]
    fn classes_are_tight() {
        for size in 1..=SMALL {
            let (i, bytes) = class(size);
            assert!(i < CLASSES && bytes >= size && bytes - size < ALIGN);
        }
    }

    /// Memory freed at one size is used again for another.
    #[test]
    fn empty_pages_serve_any_size() {
        let heap = SizeClasses::<_, 65536>::new(System);
        let fill = |size: usize| {
            let layout = Layout::from_size_align(size, 8).unwrap();
            // SAFETY: non-zero layout; each block is freed once with it.
            let blocks: Vec<_> = (0..(2 << 20) / size)
                .map(|_| unsafe { heap.alloc(layout) })
                .collect();
            let top = blocks
                .iter()
                .map(|b| b.addr() / PAGE)
                .collect::<BTreeSet<_>>();
            for block in blocks {
                // SAFETY: as above.
                unsafe { heap.dealloc(block, layout) };
            }
            top
        };
        let first = fill(48);
        assert!(fill(160).difference(&first).count() < first.len() / 8);
    }

    /// Every live block keeps its own pattern through a long random run.
    #[test]
    fn blocks_never_overlap() {
        long_run(&SizeClasses::<_, 65536>::new(System));
        long_run(&Heap::new(Arena::new()));
        long_run(&SizeClasses::<_, 65536>::new(Heap::new(Arena::new())));
    }

    /// A region of its own for a [`Heap`].
    struct Arena {
        start: usize,
        end: AtomicUsize,
    }

    const ARENA: usize = 256 << 20;

    impl Arena {
        fn new() -> Self {
            let bytes = Vec::<u8>::with_capacity(ARENA).leak().as_mut_ptr();
            // An odd start, as a program's data may end anywhere.
            let start = bytes.expose_provenance() + 7;
            Self {
                start,
                end: AtomicUsize::new(start),
            }
        }
    }

    impl Region for Arena {
        fn end(&self, to: usize) -> usize {
            if (self.start..self.start + ARENA - 7).contains(&to) {
                self.end.store(to, Ordering::Relaxed);
            }
            self.end.load(Ordering::Relaxed)
        }
    }

    impl Region for &Arena {
        fn end(&self, to: usize) -> usize {
            (*self).end(to)
        }
    }

    /// Freed in any order, the blocks become one again and go back.
    #[test]
    fn a_heap_gives_back_what_it_took() {
        let arena = Arena::new();
        let heap = Heap::new(&arena);
        let layout = |i: usize| Layout::from_size_align(1 + i * 37 % 9000, 16 << (i % 9)).unwrap();
        for _ in 0..3 {
            // SAFETY: non-zero layouts; each block is freed once with its own.
            unsafe {
                let blocks: Vec<_> = (0..4000).map(|i| heap.alloc(layout(i))).collect();
                assert!(arena.end(0) - arena.start > 16 << 20);
                for i in (0..4000).map(|i| i * 1237 % 4000) {
                    heap.dealloc(blocks[i], layout(i));
                }
            }
            assert!(arena.end(0) - arena.start <= 136 << 10);
        }
        // More than there is: refused, and the heap still works.
        // SAFETY: as above.
        unsafe {
            let huge = Layout::from_size_align(ARENA, 16).unwrap();
            assert!(heap.alloc(huge).is_null());
            assert!(!heap.alloc(layout(5)).is_null());
        }
    }

    /// What a block gave up by shrinking is free for its neighbours too: one
    /// that ends where the heap does and grows again takes it back.
    #[test]
    fn a_block_that_shrank_and_grew_overlaps_no_other() {
        let arena = Arena::new();
        for size in (64..3 * PAGE).step_by(ALIGN) {
            let heap = Heap::new(&arena);
            let layout = |size| Layout::from_size_align(size, 8).unwrap();
            // SAFETY: non-zero layouts, each block resized with its own.
            unsafe {
                let block = heap.alloc(layout(size));
                let block = heap.realloc(block, layout(size), size / 2);
                let block = heap.realloc(block, layout(size / 2), size * 2);
                let own = block.addr()..block.addr() + size * 2;
                for other in (1..40).map(|i| heap.alloc(layout(i * 16)).addr()) {
                    assert!(!own.contains(&other), "{size}");
                }
            }
        }
    }

    /// A block that grows at the end of the heap is not copied.
    #[test]
    fn the_last_block_grows_in_place() {
        let heap = Heap::new(Arena::new());
        let layout = |size| Layout::from_size_align(size, 8).unwrap();
        // SAFETY: the block always has the size of the last call.
        unsafe {
            let block = heap.alloc(layout(1000));
            block.write_bytes(7, 1000);
            for turn in 1..100 {
                assert_eq!(
                    heap.realloc(block, layout(turn * 1000), (turn + 1) * 1000),
                    block
                );
            }
            assert_eq!(heap.realloc(block, layout(100_000), 500), block);
            assert!((0..500).all(|i| *block.add(i) == 7));
            // What it gave up serves the next one.
            assert_eq!(heap.alloc(layout(900)).addr(), block.addr() + 512 + 16);
        }
    }

    fn long_run(heap: &impl GlobalAlloc) {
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
