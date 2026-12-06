//! Kernel heap: first-fit free list, sorted by address, with coalescing.
//!
//! Every block boundary is a multiple of `UNIT` (16 bytes), so splitting a
//! free block always leaves pieces that can hold a free-list node. The heap can
//! grow: when an allocation fails it asks the architecture (through a
//! registered callback) to map more virtual memory and retries.

use crate::sync::SpinLock;
use core::alloc::{GlobalAlloc, Layout};
use core::ptr::{self, NonNull};

const UNIT: usize = 16;

#[repr(C)]
struct Node {
    size: usize,
    next: *mut Node,
}

const _: () = assert!(core::mem::size_of::<Node>() <= UNIT);

const fn align_up(value: usize, align: usize) -> Option<usize> {
    match value.checked_add(align - 1) {
        Some(sum) => Some(sum & !(align - 1)),
        None => None,
    }
}

pub struct Heap {
    head: *mut Node,
    total: usize,
    free: usize,
}

// SAFETY: the raw pointers refer to memory owned by the heap; it is only used
// behind a lock.
unsafe impl Send for Heap {}

impl Default for Heap {
    fn default() -> Self {
        Self::new()
    }
}

impl Heap {
    pub const fn new() -> Self {
        Self {
            head: ptr::null_mut(),
            total: 0,
            free: 0,
        }
    }

    pub const fn total_bytes(&self) -> usize {
        self.total
    }

    pub const fn free_bytes(&self) -> usize {
        self.free
    }

    pub const fn used_bytes(&self) -> usize {
        self.total - self.free
    }

    /// Number of separate free blocks (fragmentation indicator).
    pub fn free_blocks(&self) -> usize {
        let mut count = 0;
        let mut node = self.head;
        while !node.is_null() {
            count += 1;
            // SAFETY: nodes in the list are valid free blocks.
            node = unsafe { (*node).next };
        }
        count
    }

    /// Gives a memory range to the heap. Unaligned edges are trimmed.
    ///
    /// # Safety
    /// The range must be valid, writable, unused memory that stays reserved
    /// for the heap forever, and must not overlap memory already added.
    pub unsafe fn add_region(&mut self, start: usize, size: usize) {
        let Some(begin) = align_up(start, UNIT) else {
            return;
        };
        let Some(end) = start.checked_add(size).map(|end| end & !(UNIT - 1)) else {
            return;
        };
        if end <= begin {
            return;
        }
        self.total += end - begin;
        // SAFETY: the caller guarantees the range is owned by the heap.
        unsafe { self.insert_free(begin, end - begin) };
    }

    fn block_size(layout: Layout) -> Option<(usize, usize)> {
        let size = align_up(layout.size().max(UNIT), UNIT)?;
        let align = layout.align().max(UNIT);
        Some((size, align))
    }

    pub fn allocate(&mut self, layout: Layout) -> Option<NonNull<u8>> {
        let (size, align) = Self::block_size(layout)?;
        let mut previous: *mut Node = ptr::null_mut();
        let mut node = self.head;
        while !node.is_null() {
            // SAFETY: nodes in the list are valid free blocks.
            let (block_size, next) = unsafe { ((*node).size, (*node).next) };
            let block_start = node as usize;
            let block_end = block_start + block_size;
            if let Some(start) = align_up(block_start, align)
                && let Some(end) = start.checked_add(size)
                && end <= block_end
            {
                // Unlink the block, then return the unused front/back pieces.
                // SAFETY: `previous` is null or a valid node preceding `node`.
                unsafe {
                    if previous.is_null() {
                        self.head = next;
                    } else {
                        (*previous).next = next;
                    }
                }
                self.free -= block_size;
                // Both pieces are multiples of UNIT (all boundaries are).
                // SAFETY: the pieces are parts of a free block we own.
                unsafe {
                    if start > block_start {
                        self.insert_free(block_start, start - block_start);
                    }
                    if block_end > end {
                        self.insert_free(end, block_end - end);
                    }
                }
                return NonNull::new(start as *mut u8);
            }
            previous = node;
            node = next;
        }
        None
    }

    /// # Safety
    /// `pointer` must come from `allocate` on this heap with the same layout
    /// and must not be freed twice.
    pub unsafe fn deallocate(&mut self, pointer: NonNull<u8>, layout: Layout) {
        let Some((size, _)) = Self::block_size(layout) else {
            return;
        };
        // SAFETY: forwarded caller contract.
        unsafe { self.insert_free(pointer.as_ptr() as usize, size) };
    }

    /// Inserts a free block keeping address order and merging neighbours.
    unsafe fn insert_free(&mut self, start: usize, size: usize) {
        self.free += size;
        let mut previous: *mut Node = ptr::null_mut();
        let mut next = self.head;
        // SAFETY: list nodes are valid; `start..start+size` is owned by us.
        unsafe {
            while !next.is_null() && (next as usize) < start {
                previous = next;
                next = (*next).next;
            }
            debug_assert!(
                next.is_null() || start + size <= next as usize,
                "double free"
            );
            debug_assert!(
                previous.is_null() || previous as usize + (*previous).size <= start,
                "double free"
            );

            let node = start as *mut Node;
            node.write(Node { size, next });
            // Merge with the following block.
            if !next.is_null() && start + size == next as usize {
                (*node).size += (*next).size;
                (*node).next = (*next).next;
            }
            // Link from (and possibly merge into) the preceding block.
            if previous.is_null() {
                self.head = node;
            } else if previous as usize + (*previous).size == start {
                (*previous).size += (*node).size;
                (*previous).next = (*node).next;
            } else {
                (*previous).next = node;
            }
        }
    }
}

/// Callback that maps at least `bytes` more heap memory and returns the new
/// `(start, size)` range, or `None` when no memory is left.
pub type GrowFn = fn(bytes: usize) -> Option<(usize, usize)>;

/// Global allocator wrapper: `#[global_allocator] static HEAP: KernelHeap`.
pub struct KernelHeap {
    heap: SpinLock<Heap>,
    grow: SpinLock<Option<GrowFn>>,
}

impl Default for KernelHeap {
    fn default() -> Self {
        Self::new()
    }
}

impl KernelHeap {
    pub const fn new() -> Self {
        Self {
            heap: SpinLock::new(Heap::new()),
            grow: SpinLock::new(None),
        }
    }

    /// # Safety
    /// Same contract as [`Heap::add_region`].
    pub unsafe fn add_region(&self, start: usize, size: usize) {
        // SAFETY: forwarded caller contract.
        unsafe { self.heap.lock().add_region(start, size) };
    }

    pub fn set_grow(&self, grow: GrowFn) {
        *self.grow.lock() = Some(grow);
    }

    /// `(total, used, free blocks)`.
    pub fn stats(&self) -> (usize, usize, usize) {
        let heap = self.heap.lock();
        (heap.total_bytes(), heap.used_bytes(), heap.free_blocks())
    }
}

unsafe impl GlobalAlloc for KernelHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if let Some(pointer) = self.heap.lock().allocate(layout) {
            return pointer.as_ptr();
        }
        let grow = *self.grow.lock();
        let Some(grow) = grow else {
            return ptr::null_mut();
        };
        // Enough for the block even at worst-case alignment.
        let request = layout
            .size()
            .saturating_add(layout.align())
            .saturating_add(UNIT);
        let Some((start, size)) = grow(request) else {
            return ptr::null_mut();
        };
        let mut heap = self.heap.lock();
        // SAFETY: the grow callback hands over freshly mapped, unused memory.
        unsafe { heap.add_region(start, size) };
        heap.allocate(layout)
            .map_or(ptr::null_mut(), |pointer| pointer.as_ptr())
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        if let Some(pointer) = NonNull::new(pointer) {
            // SAFETY: GlobalAlloc contract.
            unsafe { self.heap.lock().deallocate(pointer, layout) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Heap, UNIT};
    use core::alloc::Layout;
    use core::ptr::NonNull;

    #[repr(C, align(4096))]
    struct Arena([u8; 1 << 16]);

    fn arena() -> &'static mut Arena {
        // Leaked per test so tests can run in parallel.
        extern crate std;
        std::boxed::Box::leak(std::boxed::Box::new(Arena([0; 1 << 16])))
    }

    #[test]
    fn allocates_aligned_blocks_and_coalesces_everything_back() {
        let memory = arena();
        let base = memory.0.as_mut_ptr() as usize;
        let mut heap = Heap::new();
        unsafe { heap.add_region(base + 3, (1 << 16) - 3) };
        let total = heap.total_bytes();
        assert_eq!(total, (1 << 16) - UNIT);

        let layouts = [
            Layout::from_size_align(1, 1).unwrap(),
            Layout::from_size_align(24, 8).unwrap(),
            Layout::from_size_align(100, 64).unwrap(),
            Layout::from_size_align(4096, 4096).unwrap(),
            Layout::from_size_align(7, 2).unwrap(),
        ];
        let mut blocks = [(NonNull::<u8>::dangling(), layouts[0]); 5];
        for (slot, layout) in blocks.iter_mut().zip(layouts) {
            let pointer = heap.allocate(layout).unwrap();
            assert_eq!(pointer.as_ptr() as usize % layout.align(), 0);
            unsafe { pointer.as_ptr().write_bytes(0xa5, layout.size()) };
            *slot = (pointer, layout);
        }
        // No two blocks overlap.
        for (index, (a, la)) in blocks.iter().enumerate() {
            for (b, lb) in &blocks[index + 1..] {
                let (a, b) = (a.as_ptr() as usize, b.as_ptr() as usize);
                assert!(a + la.size() <= b || b + lb.size() <= a);
            }
        }
        for (pointer, layout) in blocks.iter().rev() {
            unsafe { heap.deallocate(*pointer, *layout) };
        }
        assert_eq!(heap.free_bytes(), total);
        assert_eq!(heap.free_blocks(), 1);
    }

    #[test]
    fn randomized_stress_keeps_accounting_exact() {
        let memory = arena();
        let mut heap = Heap::new();
        unsafe { heap.add_region(memory.0.as_mut_ptr() as usize, 1 << 16) };
        let total = heap.total_bytes();
        let mut live: [(usize, Layout); 64] = [(0, Layout::new::<u8>()); 64];
        let mut seed = 0x1234_5678u32;
        for _ in 0..20_000 {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let slot = (seed >> 8) as usize % live.len();
            if live[slot].0 != 0 {
                let pointer = NonNull::new(live[slot].0 as *mut u8).unwrap();
                // Contents must be intact (no overlap with other blocks).
                let tag = (slot as u8).wrapping_mul(7);
                let bytes =
                    unsafe { core::slice::from_raw_parts(pointer.as_ptr(), live[slot].1.size()) };
                assert!(bytes.iter().all(|&byte| byte == tag));
                unsafe { heap.deallocate(pointer, live[slot].1) };
                live[slot].0 = 0;
            } else {
                let size = 1 + (seed >> 16) as usize % 700;
                let align = 1 << ((seed >> 4) % 8);
                let layout = Layout::from_size_align(size, align).unwrap();
                if let Some(pointer) = heap.allocate(layout) {
                    assert_eq!(pointer.as_ptr() as usize % align, 0);
                    let tag = (slot as u8).wrapping_mul(7);
                    unsafe { pointer.as_ptr().write_bytes(tag, size) };
                    live[slot] = (pointer.as_ptr() as usize, layout);
                }
            }
        }
        for (pointer, layout) in live {
            if pointer != 0 {
                unsafe { heap.deallocate(NonNull::new(pointer as *mut u8).unwrap(), layout) };
            }
        }
        assert_eq!(heap.free_bytes(), total);
        assert_eq!(heap.free_blocks(), 1);
    }

    #[test]
    fn exhaustion_returns_none_and_separate_regions_work() {
        let memory = arena();
        let base = memory.0.as_mut_ptr() as usize;
        let mut heap = Heap::new();
        unsafe { heap.add_region(base, 4096) };
        let big = Layout::from_size_align(8192, 16).unwrap();
        assert!(heap.allocate(big).is_none());
        // A second, non-adjacent region makes room.
        unsafe { heap.add_region(base + 16384, 16384) };
        let pointer = heap.allocate(big).unwrap();
        assert!(pointer.as_ptr() as usize >= base + 16384);
        assert_eq!(heap.free_blocks(), 2);
        unsafe { heap.deallocate(pointer, big) };
        assert_eq!(heap.free_bytes(), heap.total_bytes());
    }
}
