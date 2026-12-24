//! Minimal `brk`-backed bump/free-list allocator for user-space `alloc`.

use crate::sys;
use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

const MIN_ALIGN: usize = 16;
/// Smallest free remainder worth keeping as its own block when splitting.
const SPLIT_MIN: usize = 64;

#[repr(C)]
struct FreeNode {
    size: usize,
    next: *mut FreeNode,
}

#[repr(C, align(16))]
struct BlockHeader {
    size: usize,
}

pub struct BrkAllocator {
    lock: AtomicBool,
    heap_end: usize,
    free_head: *mut FreeNode,
}

impl BrkAllocator {
    pub const fn new() -> Self {
        Self {
            lock: AtomicBool::new(false),
            heap_end: 0,
            free_head: ptr::null_mut(),
        }
    }

    fn acquire(&self) {
        while self
            .lock
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
    }

    fn release(&self) {
        self.lock.store(false, Ordering::Release);
    }

    /// # Safety
    /// Caller holds exclusive access via `acquire`.
    unsafe fn alloc_inner(&mut self, layout: Layout) -> *mut u8 {
        let align = layout.align().max(MIN_ALIGN);
        // Header plus payload, as recorded in `BlockHeader::size` and in the
        // free list. Every block starts and ends on a MIN_ALIGN boundary, so
        // a free block of this size can hold the request without extra slack
        // (the old `+ align` here meant a freed block never fitted a request
        // of its own size again, and the heap grew without bound).
        let needed = layout
            .size()
            .saturating_add(size_of::<BlockHeader>())
            .next_multiple_of(MIN_ALIGN)
            .max(size_of::<FreeNode>());

        // First-fit from free list when alignment <= MIN_ALIGN.
        if align <= MIN_ALIGN {
            let mut prev: *mut *mut FreeNode = &raw mut self.free_head;
            // SAFETY: free list nodes reside in previously mapped `brk` heap
            // pages, are MIN_ALIGN-aligned and do not overlap.
            unsafe {
                while !(*prev).is_null() {
                    let node = *prev;
                    let total = (*node).size;
                    if total >= needed {
                        // Split off the tail when it is big enough to be
                        // useful, so a small request does not take a large
                        // block whole.
                        if total - needed >= SPLIT_MIN {
                            let rest = node.cast::<u8>().add(needed).cast::<FreeNode>();
                            (*rest).size = total - needed;
                            (*rest).next = (*node).next;
                            *prev = rest;
                            (*node.cast::<BlockHeader>()).size = needed;
                        } else {
                            *prev = (*node).next;
                            (*node.cast::<BlockHeader>()).size = total;
                        }
                        return node.cast::<BlockHeader>().add(1).cast();
                    }
                    prev = &raw mut (*node).next;
                }
            }
        }

        if self.heap_end == 0 {
            self.heap_end = sys::brk(0);
            if self.heap_end == 0 {
                return ptr::null_mut();
            }
        }

        // Blocks with a larger alignment are never freed (see `dealloc_inner`),
        // so they need no header: whole pages take whole pages.
        let header = if align > MIN_ALIGN {
            0
        } else {
            size_of::<BlockHeader>()
        };
        let start = (self.heap_end + header).next_multiple_of(align);
        let total_end = start
            .saturating_add(layout.size())
            .next_multiple_of(MIN_ALIGN);
        let req_end = total_end.next_multiple_of(4096);
        let actual = sys::brk(req_end);
        if actual < total_end {
            return ptr::null_mut();
        }
        let leftover = actual - total_end;
        self.heap_end = actual;
        // SAFETY: `[total_end, actual)` and `[hdr, start)` lie inside the mapped heap.
        unsafe {
            if leftover >= size_of::<FreeNode>() {
                // Freed through the normal path so the list stays sorted and
                // the tail merges with a free block that ends at `total_end`.
                let free = total_end as *mut BlockHeader;
                (*free).size = leftover;
                self.dealloc_inner(free.add(1).cast(), Layout::new::<u8>());
            }
            if header != 0 {
                let hdr = (start as *mut BlockHeader).sub(1);
                (*hdr).size = total_end - hdr as usize;
            }
        }
        start as *mut u8
    }

    /// # Safety
    /// `ptr` must have been allocated by `alloc_inner` with `layout`, and the
    /// caller holds exclusive access via `acquire`.
    unsafe fn dealloc_inner(&mut self, ptr: *mut u8, layout: Layout) {
        if ptr.is_null() || layout.align() > MIN_ALIGN {
            return;
        }
        // SAFETY: `BlockHeader` sits immediately before `ptr`; free nodes are
        // inside the `brk` heap and the list is kept sorted by address.
        unsafe {
            let hdr = ptr.cast::<BlockHeader>().sub(1);
            let size = (*hdr).size;
            if size < size_of::<FreeNode>() {
                return;
            }
            let node = hdr.cast::<FreeNode>();
            (*node).size = size;
            // Insert in address order...
            let mut prev: *mut FreeNode = ptr::null_mut();
            let mut next = self.free_head;
            while !next.is_null() && next < node {
                prev = next;
                next = (*next).next;
            }
            (*node).next = next;
            if prev.is_null() {
                self.free_head = node;
            } else {
                (*prev).next = node;
            }
            // ...and merge with the neighbours it touches, so freed blocks
            // become large again instead of fragmenting the heap for good.
            if !next.is_null() && node.cast::<u8>().add((*node).size) == next.cast::<u8>() {
                (*node).size += (*next).size;
                (*node).next = (*next).next;
            }
            if !prev.is_null() && prev.cast::<u8>().add((*prev).size) == node.cast::<u8>() {
                (*prev).size += (*node).size;
                (*prev).next = (*node).next;
            }
        }
    }
}

impl Default for BrkAllocator {
    fn default() -> Self {
        Self::new()
    }
}

pub struct GlobalBrk(UnsafeCell<BrkAllocator>);

// SAFETY: internal `BrkAllocator` access is serialized by its atomic spinlock.
unsafe impl Sync for GlobalBrk {}

impl GlobalBrk {
    pub const fn new() -> Self {
        Self(UnsafeCell::new(BrkAllocator::new()))
    }
}

impl Default for GlobalBrk {
    fn default() -> Self {
        Self::new()
    }
}

unsafe impl GlobalAlloc for GlobalBrk {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: protected by `acquire`/`release`.
        unsafe {
            let inner = &mut *self.0.get();
            inner.acquire();
            let ptr = inner.alloc_inner(layout);
            inner.release();
            ptr
        }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: protected by `acquire`/`release`.
        unsafe {
            let inner = &mut *self.0.get();
            inner.acquire();
            inner.dealloc_inner(ptr, layout);
            inner.release();
        }
    }
}
