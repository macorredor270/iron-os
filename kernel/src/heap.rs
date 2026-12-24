//! Kernel heap: first-fit free list, sorted by address, with coalescing.
//!
//! Every block boundary is a multiple of `UNIT` (16 bytes), so splitting a
//! free block always leaves pieces that can hold a free-list node. The heap can
//! grow: when an allocation fails it asks the architecture (through a
//! registered callback) to map more virtual memory and retries.
//!
//! Large free blocks are "hollow": they give their whole pages back to the
//! system, except the one with the list node, and map them again on use.

use crate::sync::SpinLock;
use core::alloc::{GlobalAlloc, Layout};
use core::ptr::{self, NonNull};

const UNIT: usize = 16;
const PAGE: usize = 4096;
/// Free blocks from this size on give their pages back.
const HOLLOW_MIN: usize = 256 * 1024;

#[repr(C)]
struct Node {
    /// The size, with [`HOLLOW`] in its free low bit.
    tagged: usize,
    next: *mut Node,
}

/// Mark of a free block none of whose [`inner`] pages is mapped.
const HOLLOW: usize = 1;

impl Node {
    const fn size(&self) -> usize {
        self.tagged & !HOLLOW
    }

    const fn hollow(&self) -> bool {
        self.tagged & HOLLOW != 0
    }
}

/// How the architecture backs heap pages with memory.
#[derive(Clone, Copy)]
pub struct Pages {
    /// Maps the page at an address; true if it is (or already was) mapped.
    pub map: fn(usize) -> bool,
    /// Unmaps the page at an address and frees its memory, if mapped.
    pub unmap: fn(usize),
}

/// The whole pages of a free block, without the one that holds its node.
fn inner(start: usize, end: usize) -> (usize, usize) {
    ((start + UNIT).next_multiple_of(PAGE), end & !(PAGE - 1))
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
    pages: Option<Pages>,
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
            pages: None,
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
        unsafe { self.insert_free(begin, end - begin, false) };
    }

    /// Maps the pages of `start..end`, part of the hollow block `block`.
    fn fill(&self, block: (usize, usize), start: usize, end: usize) -> bool {
        let Some(pages) = self.pages else {
            return true;
        };
        let first = start & !(PAGE - 1);
        for page in (first..end).step_by(PAGE) {
            if !(pages.map)(page) {
                let (low, high) = inner(block.0, block.1);
                for page in (first.max(low)..page.min(high)).step_by(PAGE) {
                    (pages.unmap)(page);
                }
                return false;
            }
        }
        true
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
            let (block_size, next, hollow) =
                unsafe { ((*node).size(), (*node).next, (*node).hollow()) };
            let block_start = node as usize;
            let block_end = block_start + block_size;
            if let Some(start) = align_up(block_start, align)
                && let Some(end) = start.checked_add(size)
                && end <= block_end
                // The piece left behind needs its node mapped too.
                && (!hollow || self.fill((block_start, block_end), start, (end + UNIT).min(block_end)))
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
                        self.insert_free(block_start, start - block_start, hollow);
                    }
                    if block_end > end {
                        self.insert_free(end, block_end - end, hollow);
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
        unsafe { self.insert_free(pointer.as_ptr() as usize, size, false) };
    }

    /// Inserts a free block keeping address order and merging neighbours.
    /// `hollow`: it is a piece of a hollow block.
    unsafe fn insert_free(&mut self, start: usize, size: usize, hollow: bool) {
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
                previous.is_null() || previous as usize + (*previous).size() <= start,
                "double free"
            );

            // `mapped`: the part of the merged block that may have pages.
            let mut node = start as *mut Node;
            let mut mapped = if hollow {
                (start, start)
            } else {
                (start, start + size)
            };
            let (mut size, mut after, mut hollow) = (size, next, hollow);
            // Merge with the following block.
            if !next.is_null() && start + size == next as usize {
                size += (*next).size();
                after = (*next).next;
                mapped.1 = if (*next).hollow() {
                    next as usize + UNIT
                } else {
                    start + size
                };
                hollow |= (*next).hollow();
            }
            // Merge into (or link from) the preceding block.
            if !previous.is_null() && previous as usize + (*previous).size() == start {
                size += (*previous).size();
                hollow |= (*previous).hollow();
                if !(*previous).hollow() {
                    mapped.0 = previous as usize;
                }
                node = previous;
            } else if previous.is_null() {
                self.head = node;
            } else {
                (*previous).next = node;
            }
            if let Some(pages) = self.pages
                && (hollow || size >= HOLLOW_MIN)
            {
                hollow = true;
                let (low, high) = inner(node as usize, node as usize + size);
                let first = (mapped.0 & !(PAGE - 1)).max(low);
                for page in (first..mapped.1.next_multiple_of(PAGE).min(high)).step_by(PAGE) {
                    (pages.unmap)(page);
                }
            }
            node.write(Node {
                tagged: size | if hollow { HOLLOW } else { 0 },
                next: after,
            });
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

    /// Lets large free blocks give their pages back.
    pub fn set_pages(&self, pages: Pages) {
        self.heap.lock().pages = Some(pages);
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
    use super::{Heap, PAGE, Pages, UNIT};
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

    /// Pages of a pretend address space: unmapping a page poisons it, so that
    /// reading a node or data of an unmapped page fails the test.
    mod paged {
        use super::super::PAGE;
        use std::cell::RefCell;
        use std::collections::BTreeSet;

        extern crate std;

        std::thread_local! {
            pub static MAPPED: RefCell<BTreeSet<usize>> = const { RefCell::new(BTreeSet::new()) };
            pub static LIMIT: RefCell<usize> = const { RefCell::new(usize::MAX) };
        }

        pub fn map(page: usize) -> bool {
            assert_eq!(page % PAGE, 0);
            MAPPED.with_borrow_mut(|mapped| {
                if mapped.contains(&page) {
                    return true;
                }
                if mapped.len() >= LIMIT.with_borrow(|limit| *limit) {
                    return false;
                }
                mapped.insert(page)
            })
        }

        pub fn unmap(page: usize) {
            assert_eq!(page % PAGE, 0);
            if MAPPED.with_borrow_mut(|mapped| mapped.remove(&page)) {
                unsafe { (page as *mut u8).write_bytes(0xee, PAGE) };
            }
        }

        pub fn count() -> usize {
            MAPPED.with_borrow(|mapped| mapped.len())
        }
    }

    #[test]
    fn large_free_blocks_give_their_pages_back() {
        extern crate std;
        const SIZE: usize = 8 << 20;
        let base = unsafe { std::alloc::alloc(Layout::from_size_align(SIZE, PAGE).unwrap()) };
        let start = base as usize;
        paged::MAPPED.with_borrow_mut(|mapped| mapped.extend((start..start + SIZE).step_by(PAGE)));
        let mut heap = Heap::new();
        heap.pages = Some(Pages {
            map: paged::map,
            unmap: paged::unmap,
        });
        unsafe { heap.add_region(start, SIZE) };
        assert_eq!(paged::count(), 1);

        let mut live: std::vec::Vec<(NonNull<u8>, Layout, u8)> = std::vec::Vec::new();
        let mut seed = 0x1234_5678u32;
        for step in 0..20_000usize {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let random = (seed >> 8) as usize;
            if live.len() > 40 || (random.is_multiple_of(2) && !live.is_empty()) {
                let (pointer, layout, tag) = live.swap_remove(random / 2 % live.len());
                let bytes = unsafe { core::slice::from_raw_parts(pointer.as_ptr(), layout.size()) };
                assert!(bytes.iter().all(|&byte| byte == tag));
                unsafe { heap.deallocate(pointer, layout) };
            } else {
                let size = if random.is_multiple_of(9) {
                    1 + random % 900_000
                } else {
                    1 + random % 6000
                };
                let layout = Layout::from_size_align(size, 1 << (random % 13)).unwrap();
                // Now and then no page is left: the heap must stay whole.
                let limit = if step.is_multiple_of(5) {
                    0
                } else {
                    usize::MAX
                };
                paged::LIMIT.with_borrow_mut(|pages| *pages = limit);
                if let Some(pointer) = heap.allocate(layout) {
                    let (first, end) =
                        (pointer.as_ptr() as usize, pointer.as_ptr() as usize + size);
                    paged::MAPPED.with_borrow(|mapped| {
                        let mut pages = (first & !(PAGE - 1)..end).step_by(PAGE);
                        assert!(pages.all(|page| mapped.contains(&page)));
                    });
                    let tag = step as u8 | 1;
                    unsafe { pointer.as_ptr().write_bytes(tag, size) };
                    live.push((pointer, layout, tag));
                }
            }
        }
        for (pointer, layout, _) in live {
            unsafe { heap.deallocate(pointer, layout) };
        }
        assert_eq!((heap.free_bytes(), heap.free_blocks()), (SIZE, 1));
        assert_eq!(paged::count(), 1);
    }
}
