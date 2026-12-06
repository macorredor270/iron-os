//! Architecture-independent memory self-test, shared by every architecture
//! that has physical memory management and a heap.

#[cfg(feature = "alloc")]
use crate::heap::KernelHeap;

/// What the architecture layer provides to the self-test.
pub trait PhysicalMemory {
    fn allocate_frame(&self) -> Option<u64>;
    fn free_frame(&self, physical: u64) -> bool;
    fn free_frame_bytes(&self) -> u64;
    /// Kernel pointer to a physical frame (direct map).
    fn phys_to_virt(&self, physical: u64) -> *mut u8;
    /// Physical address behind a kernel virtual address.
    fn translate(&self, virtual_address: u64) -> Option<u64>;
}

/// Frames are unique, writable through the direct map, and returned on free;
/// the direct map translates back to the same physical address.
pub fn frames<M: PhysicalMemory>(memory: &M) -> bool {
    let free_before = memory.free_frame_bytes();
    let mut frames = [0u64; 256];
    for slot in frames.iter_mut() {
        let Some(frame) = memory.allocate_frame() else {
            return false;
        };
        *slot = frame;
        let words = memory.phys_to_virt(frame).cast::<u32>();
        for index in 0..1024 {
            // SAFETY: the frame is ours and mapped by the direct map.
            unsafe { words.add(index).write_volatile(frame as u32 ^ index as u32) };
        }
    }
    for (position, &frame) in frames.iter().enumerate() {
        if frames[..position].contains(&frame) {
            return false;
        }
        let words = memory.phys_to_virt(frame).cast::<u32>();
        for index in 0..1024 {
            // SAFETY: as above.
            if unsafe { words.add(index).read_volatile() } != frame as u32 ^ index as u32 {
                return false;
            }
        }
        let pointer = memory.phys_to_virt(frame) as u64;
        if memory.translate(pointer) != Some(frame) {
            return false;
        }
    }
    for &frame in &frames {
        if !memory.free_frame(frame) {
            return false;
        }
    }
    // Double free must be refused.
    if memory.free_frame(frames[0]) {
        return false;
    }
    memory.free_frame_bytes() == free_before
}

/// A large vector (forces heap growth), UTF-8 strings and a B-tree; every
/// byte must be returned to the heap afterwards.
#[cfg(feature = "alloc")]
pub fn heap(heap: &KernelHeap, vector_elements: usize) -> bool {
    extern crate alloc;
    use alloc::collections::BTreeMap;
    use alloc::string::String;
    use alloc::vec::Vec;

    let (_, used_before, _) = heap.stats();
    {
        let mut numbers: Vec<u64> = Vec::new();
        for value in 0..vector_elements as u64 {
            numbers.push(value);
        }
        let count = vector_elements as u64;
        if numbers.iter().sum::<u64>() != count * (count - 1) / 2 {
            return false;
        }
        let mut text = String::new();
        for _ in 0..1000 {
            text.push_str("ñ€😀");
        }
        if text.len() != 9000 || text.chars().count() != 3000 {
            return false;
        }
        let mut tree = BTreeMap::new();
        for key in 0..10_000u32 {
            tree.insert(key.wrapping_mul(2_654_435_761), key);
        }
        if tree.len() != 10_000 || tree.values().map(|&v| v as u64).sum::<u64>() != 49_995_000 {
            return false;
        }
    }
    let (_, used_after, _) = heap.stats();
    used_after == used_before
}
