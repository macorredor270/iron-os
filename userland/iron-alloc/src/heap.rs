//! General heap over one region that grows and shrinks at its end, as `brk`
//! gives. Free blocks hang from lists by size, and each block knows whether
//! the one before it is free, so no step depends on how many there are.

use crate::{ALIGN, Lock, PAGE};
use core::alloc::{GlobalAlloc, Layout};
use core::ptr;

/// Bytes before each block's contents, which start at a multiple of 16.
const HEAD: usize = 16;
/// Smallest block, header included.
const LEAST: usize = 32;
/// Four lists for each power of two from [`LEAST`] on.
const LISTS: usize = (usize::BITS as usize - 5) * 4;
/// Blocks looked at in the request's own list, which may be a bit too small.
const LOOKS: usize = 8;
/// Free bytes at the end of the region that go back to the system ...
const TRIM: usize = 1 << 20;
/// ... and how many of them stay.
const KEEP: usize = 128 << 10;

const USED: usize = 1;
const PREV_USED: usize = 2;
const FLAGS: usize = USED | PREV_USED;

/// Where the region ends.
pub trait Region {
    /// Moves the end to `to` and returns where it is then; `0` only asks.
    fn end(&self, to: usize) -> usize;
}

#[repr(C)]
struct Block {
    /// Size of the block before, valid while that one is free.
    prev: usize,
    /// Size with the header, a multiple of 16, and the flags.
    size: usize,
    /// Links of a free block.
    next: *mut Block,
    back: *mut Block,
}

type Ptr = *mut Block;

/// # Safety
/// `b` is a block's header and `by` leads to another one of the region.
#[inline]
unsafe fn after(b: Ptr, by: usize) -> Ptr {
    // SAFETY: the caller's contract.
    unsafe { b.byte_add(by) }
}

/// Block size for `size` bytes of contents.
fn needed(size: usize) -> Option<usize> {
    let size = size.checked_add(HEAD)?.checked_next_multiple_of(ALIGN)?;
    Some(size.max(LEAST))
}

fn list(size: usize) -> usize {
    let log = size.ilog2() as usize;
    (log - 5) * 4 + (size >> (log - 2) & 3)
}

struct State<R> {
    region: R,
    /// Header of size 0 at the end of the region; null before the first use.
    fence: Ptr,
    lists: [Ptr; LISTS],
    /// Which lists have blocks.
    full: [u64; LISTS.div_ceil(64)],
}

// The functions below share one contract: every header reachable from the
// lists or by walking sizes lies in the region and is well formed.
impl<R: Region> State<R> {
    unsafe fn insert(&mut self, b: Ptr) {
        // SAFETY: `b` is a free block in no list.
        unsafe {
            let at = list((*b).size & !FLAGS);
            let next = self.lists[at];
            (*b).next = next;
            (*b).back = ptr::null_mut();
            if !next.is_null() {
                (*next).back = b;
            }
            self.lists[at] = b;
            self.full[at / 64] |= 1 << (at % 64);
        }
    }

    unsafe fn unlink(&mut self, b: Ptr) {
        // SAFETY: `b` is in the list of its size.
        unsafe {
            let (next, back) = ((*b).next, (*b).back);
            if !next.is_null() {
                (*next).back = back;
            }
            if !back.is_null() {
                (*back).next = next;
                return;
            }
            let at = list((*b).size & !FLAGS);
            self.lists[at] = next;
            if next.is_null() {
                self.full[at / 64] &= !(1 << (at % 64));
            }
        }
    }

    /// Takes a free block of `size` bytes or more out of its list.
    unsafe fn find(&mut self, size: usize) -> Ptr {
        let own = list(size);
        // SAFETY: lists hold live free blocks.
        unsafe {
            let (mut b, mut best, mut least) = (self.lists[own], ptr::null_mut(), usize::MAX);
            for _ in 0..LOOKS {
                if b.is_null() {
                    break;
                }
                let has = (*b).size & !FLAGS;
                if has >= size && has < least {
                    (best, least) = (b, has);
                }
                b = (*b).next;
            }
            if best.is_null() {
                let from = own + 1;
                let mut word = from / 64;
                let mut bits = self.full.get(word).map_or(0, |w| w & (!0 << (from % 64)));
                while bits == 0 {
                    word += 1;
                    let Some(&next) = self.full.get(word) else {
                        return ptr::null_mut();
                    };
                    bits = next;
                }
                best = self.lists[word * 64 + bits.trailing_zeros() as usize];
            }
            self.unlink(best);
            best
        }
    }

    /// Makes `b` free, one with its free neighbours, and in no list.
    unsafe fn join(&mut self, mut b: Ptr) -> Ptr {
        // SAFETY: `b` is a block in use; its neighbours are live headers.
        unsafe {
            let mut size = (*b).size & !FLAGS;
            let next = after(b, size);
            if (*next).size & USED == 0 {
                self.unlink(next);
                size += (*next).size & !FLAGS;
            }
            if (*b).size & PREV_USED == 0 {
                size += (*b).prev;
                b = b.byte_sub((*b).prev);
                self.unlink(b);
            }
            // Two free blocks never touch.
            (*b).size = size | PREV_USED;
            let next = after(b, size);
            (*next).prev = size;
            (*next).size &= !PREV_USED;
            b
        }
    }

    /// Extends the region until its last block, free and in no list, has
    /// `size` bytes. Null without memory.
    unsafe fn grow(&mut self, size: usize) -> Ptr {
        // SAFETY: the fence is live once set; `[b, to)` is new memory of ours.
        unsafe {
            let (b, flag, have) = if self.fence.is_null() {
                let start = self.region.end(0).next_multiple_of(ALIGN);
                if start == 0 {
                    return ptr::null_mut();
                }
                (
                    ptr::with_exposed_provenance_mut::<Block>(start),
                    PREV_USED,
                    0,
                )
            } else {
                let flag = (*self.fence).size & PREV_USED;
                let have = if flag == 0 { (*self.fence).prev } else { 0 };
                (self.fence, flag, have)
            };
            let to = (b.addr() + HEAD)
                .checked_add(size.saturating_sub(have))
                .and_then(|to| to.checked_next_multiple_of(PAGE));
            let Some(to) = to.filter(|&to| self.region.end(to) >= to) else {
                return ptr::null_mut();
            };
            let size = to - HEAD - b.addr();
            (*b).size = size | USED | flag;
            self.fence = after(b, size);
            (*self.fence).size = USED | PREV_USED;
            self.join(b)
        }
    }

    /// Takes `size` bytes from `b`, free and in no list; the rest stays free.
    unsafe fn take(&mut self, b: Ptr, size: usize) {
        // SAFETY: `b` has at least `size` bytes.
        unsafe {
            let (all, flag) = ((*b).size & !FLAGS, (*b).size & PREV_USED);
            let next = after(b, all);
            if all - size < LEAST {
                (*b).size = all | USED | flag;
                (*next).size |= PREV_USED;
                return;
            }
            (*b).size = size | USED | flag;
            let rest = after(b, size);
            (*rest).size = (all - size) | PREV_USED;
            (*next).prev = all - size;
            // A block in use that shrinks had one in use before `next`.
            (*next).size &= !PREV_USED;
            self.insert(rest);
        }
    }

    unsafe fn alloc(&mut self, layout: Layout) -> *mut u8 {
        let align = layout.align();
        // Room to start later, leaving a whole free block before.
        let slack = if align > ALIGN { align + LEAST } else { 0 };
        let Some(size) = needed(layout.size()) else {
            return ptr::null_mut();
        };
        let Some(room) = size
            .checked_add(slack)
            .filter(|&r| r <= isize::MAX as usize)
        else {
            return ptr::null_mut();
        };
        // SAFETY: `b` is free, in no list and has `room` bytes.
        unsafe {
            let mut b = self.find(room);
            if b.is_null() {
                b = self.grow(room);
                if b.is_null() {
                    return b.cast();
                }
            }
            if align > ALIGN {
                let first = b.addr() + HEAD;
                let mut skip = first.next_multiple_of(align) - first;
                if skip != 0 && skip < LEAST {
                    skip += align;
                }
                if skip != 0 {
                    let all = (*b).size & !FLAGS;
                    let late = after(b, skip);
                    (*late).size = all - skip;
                    (*late).prev = skip;
                    (*b).size = skip | PREV_USED;
                    self.insert(b);
                    b = late;
                }
            }
            self.take(b, size);
            after(b, HEAD).cast()
        }
    }

    unsafe fn dealloc(&mut self, block: *mut u8) {
        // SAFETY: `block` is the contents of a block in use.
        unsafe {
            let b = self.join(block.sub(HEAD).cast());
            let size = (*b).size & !FLAGS;
            if size >= TRIM && after(b, size) == self.fence {
                let to = (b.addr() + KEEP).next_multiple_of(PAGE);
                if self.region.end(to) == to {
                    let size = to - HEAD - b.addr();
                    (*b).size = size | PREV_USED;
                    self.fence = after(b, size);
                    (*self.fence).prev = size;
                    (*self.fence).size = USED;
                }
            }
            self.insert(b);
        }
    }

    /// Resizes a block where it is; whether it could.
    unsafe fn resize(&mut self, block: *mut u8, size: usize) -> bool {
        // SAFETY: `block` is the contents of a block in use.
        unsafe {
            let b: Ptr = block.sub(HEAD).cast();
            let Some(size) = needed(size).filter(|&s| s <= isize::MAX as usize) else {
                return false;
            };
            let (has, flag) = ((*b).size & !FLAGS, (*b).size & PREV_USED);
            let next = after(b, has);
            let room = if (*next).size & USED == 0 {
                (*next).size & !FLAGS
            } else {
                0
            };
            let more = if size <= has {
                if has - size < LEAST {
                    return true;
                }
                if room != 0 {
                    self.unlink(next);
                }
                room
            } else if has + room >= size {
                self.unlink(next);
                room
            } else if after(next, room) == self.fence {
                let next = self.grow(size - has);
                if next.is_null() {
                    return false;
                }
                (*next).size & !FLAGS
            } else {
                return false;
            };
            (*b).size = (has + more) | flag;
            self.take(b, size);
            true
        }
    }
}

/// The heap of one region.
pub struct Heap<R>(Lock<State<R>>);

impl<R: Region> Heap<R> {
    pub const fn new(region: R) -> Self {
        Self(Lock::new(State {
            region,
            fence: ptr::null_mut(),
            lists: [ptr::null_mut(); LISTS],
            full: [0; LISTS.div_ceil(64)],
        }))
    }
}

// SAFETY: blocks are disjoint parts of the region with the bytes and the
// alignment asked for, and the lock covers every change.
unsafe impl<R: Region> GlobalAlloc for Heap<R> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the state is only changed through these functions.
        self.0.with(|heap| unsafe { heap.alloc(layout) })
    }

    unsafe fn dealloc(&self, block: *mut u8, _: Layout) {
        // SAFETY: the caller gives back a block of this heap.
        self.0.with(|heap| unsafe { heap.dealloc(block) });
    }

    unsafe fn realloc(&self, block: *mut u8, old: Layout, size: usize) -> *mut u8 {
        // SAFETY: the caller owns the block, and the new one is another.
        unsafe {
            if self.0.with(|heap| heap.resize(block, size)) {
                return block;
            }
            let to = self.alloc(Layout::from_size_align_unchecked(size, old.align()));
            if !to.is_null() {
                ptr::copy_nonoverlapping(block, to, old.size().min(size));
                self.dealloc(block, old);
            }
            to
        }
    }
}
