//! Allocation of physical 4 KiB frames using a caller-owned bitmap.
//!
//! The bitmap starts fully reserved. Firmware memory-map entries explicitly
//! marked usable are released with `add_usable_region`; boot code must then
//! reserve the kernel, boot information, allocator storage, MMIO and all other
//! live ranges before allocating any frame.
//!
//! The order is enforced: once a range has been reserved or a frame has been
//! allocated, the allocator is sealed and no further usable region can be
//! added. Otherwise a later region could silently release a live range that
//! was reserved while it was still unmanaged.

use crate::memory::{MemoryKind, MemoryRegion};

pub const FRAME_SIZE: u64 = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrameError {
    EmptyBitmap,
    BitmapTooSmall,
    InvalidRegion,
    NotUsable,
    UnalignedAddress,
    AlreadyFree,
    OutOfMemory,
    /// A usable region was added after reservations or allocations started.
    Sealed,
}

pub struct FrameAllocator<'a> {
    base_frame: u64,
    frame_count: usize,
    allocated: &'a mut [u8],
    managed: &'a mut [u8],
    free_frames: usize,
    hint: usize,
    sealed: bool,
}

impl<'a> FrameAllocator<'a> {
    /// Creates an allocator for a contiguous physical address window.
    /// Every frame is reserved until an explicitly usable region is added.
    pub fn new(
        base_address: u64,
        frame_count: usize,
        allocated_bitmap: &'a mut [u8],
        managed_bitmap: &'a mut [u8],
    ) -> Result<Self, FrameError> {
        if frame_count == 0 {
            return Err(FrameError::EmptyBitmap);
        }
        let required = frame_count.div_ceil(8);
        if allocated_bitmap.len() < required || managed_bitmap.len() < required {
            return Err(FrameError::BitmapTooSmall);
        }
        if !base_address.is_multiple_of(FRAME_SIZE) {
            return Err(FrameError::UnalignedAddress);
        }
        if (frame_count as u64)
            .checked_mul(FRAME_SIZE)
            .and_then(|bytes| base_address.checked_add(bytes))
            .is_none()
        {
            return Err(FrameError::InvalidRegion);
        }

        allocated_bitmap[..required].fill(0xff);
        managed_bitmap[..required].fill(0);
        if !frame_count.is_multiple_of(8) {
            let valid = frame_count % 8;
            allocated_bitmap[required - 1] = (1u8 << valid) - 1;
        }

        Ok(Self {
            base_frame: base_address / FRAME_SIZE,
            frame_count,
            allocated: &mut allocated_bitmap[..required],
            managed: &mut managed_bitmap[..required],
            free_frames: 0,
            hint: 0,
            sealed: false,
        })
    }

    pub const fn free_frames(&self) -> usize {
        self.free_frames
    }

    pub const fn base_address(&self) -> u64 {
        self.base_frame * FRAME_SIZE
    }

    /// Releases the page-aligned portion of a firmware-usable region.
    /// Partial pages are deliberately excluded rather than rounded outward.
    pub fn add_usable_region(&mut self, region: MemoryRegion) -> Result<usize, FrameError> {
        if self.sealed {
            return Err(FrameError::Sealed);
        }
        if !region.is_usable() {
            return Err(FrameError::NotUsable);
        }
        let end = region.end().ok_or(FrameError::InvalidRegion)?;
        let start = align_up(region.base, FRAME_SIZE).ok_or(FrameError::InvalidRegion)?;
        let end = end & !(FRAME_SIZE - 1);
        if start >= end {
            return Ok(0);
        }

        let window_start = self.base_address();
        let window_end = window_start
            .checked_add((self.frame_count as u64) * FRAME_SIZE)
            .ok_or(FrameError::InvalidRegion)?;
        let clipped_start = start.max(window_start);
        let clipped_end = end.min(window_end);
        if clipped_start >= clipped_end {
            return Ok(0);
        }

        let first = ((clipped_start - window_start) / FRAME_SIZE) as usize;
        let last = ((clipped_end - window_start) / FRAME_SIZE) as usize;
        let mut released = 0;
        for index in first..last {
            if !self.is_managed(index) {
                self.set_managed(index);
                self.set_free(index);
                released += 1;
            }
        }
        self.free_frames += released;
        self.hint = self.hint.min(first);
        Ok(released)
    }

    /// Reserves every frame touched by a live physical range.
    pub fn reserve_range(&mut self, base: u64, length: u64) -> Result<usize, FrameError> {
        self.sealed = true;
        if length == 0 {
            return Ok(0);
        }
        let end = base.checked_add(length).ok_or(FrameError::InvalidRegion)?;
        let start = base & !(FRAME_SIZE - 1);
        let rounded_end = align_up(end, FRAME_SIZE).ok_or(FrameError::InvalidRegion)?;
        let window_start = self.base_address();
        let window_end = window_start
            .checked_add((self.frame_count as u64) * FRAME_SIZE)
            .ok_or(FrameError::InvalidRegion)?;
        let clipped_start = start.max(window_start);
        let clipped_end = rounded_end.min(window_end);
        if clipped_start >= clipped_end {
            return Ok(0);
        }
        let first = ((clipped_start - window_start) / FRAME_SIZE) as usize;
        let last = ((clipped_end - window_start) / FRAME_SIZE) as usize;
        let mut reserved = 0;
        for index in first..last {
            if self.is_managed(index) && !self.is_allocated(index) {
                self.set_allocated(index);
                self.free_frames -= 1;
                reserved += 1;
                self.hint = self.hint.min(index);
            }
        }
        Ok(reserved)
    }

    pub fn allocate(&mut self) -> Result<u64, FrameError> {
        self.sealed = true;
        if self.free_frames == 0 {
            return Err(FrameError::OutOfMemory);
        }
        let start = self.hint.min(self.frame_count - 1);
        for offset in 0..self.frame_count {
            let index = (start + offset) % self.frame_count;
            if self.is_managed(index) && !self.is_allocated(index) {
                self.set_allocated(index);
                self.free_frames -= 1;
                self.hint = (index + 1) % self.frame_count;
                return Ok((self.base_frame + index as u64) * FRAME_SIZE);
            }
        }
        Err(FrameError::OutOfMemory)
    }

    /// Allocates `count` physically adjacent frames; returns the first one.
    pub fn allocate_contiguous(&mut self, count: usize) -> Result<u64, FrameError> {
        self.sealed = true;
        let mut run = 0;
        for index in 0..self.frame_count {
            if !self.is_managed(index) || self.is_allocated(index) {
                run = 0;
                continue;
            }
            run += 1;
            if run == count {
                let first = index + 1 - count;
                (first..=index).for_each(|frame| self.set_allocated(frame));
                self.free_frames -= count;
                return Ok((self.base_frame + first as u64) * FRAME_SIZE);
            }
        }
        Err(FrameError::OutOfMemory)
    }

    /// Allocates a frame whose whole 4 KiB lies below `limit`. Used for early
    /// page tables, which must sit in memory that is already mapped.
    pub fn allocate_below(&mut self, limit: u64) -> Result<u64, FrameError> {
        self.sealed = true;
        let window_start = self.base_address();
        if limit <= window_start {
            return Err(FrameError::OutOfMemory);
        }
        let frames_below =
            ((limit - window_start) / FRAME_SIZE).min(self.frame_count as u64) as usize;
        for index in 0..frames_below {
            if self.is_managed(index) && !self.is_allocated(index) {
                self.set_allocated(index);
                self.free_frames -= 1;
                return Ok((self.base_frame + index as u64) * FRAME_SIZE);
            }
        }
        Err(FrameError::OutOfMemory)
    }

    /// Moves the bitmaps' virtual address by `offset` bytes, for example
    /// from the boot identity mapping to the higher-half direct map.
    ///
    /// # Safety
    /// The bitmaps must be readable and writable at their old address plus
    /// `offset` (same physical memory), for as long as the allocator lives.
    pub unsafe fn relocate(&mut self, offset: usize) {
        let length = self.allocated.len();
        // SAFETY: caller contract; both slices keep their length.
        unsafe {
            let allocated = (self.allocated.as_mut_ptr() as usize).wrapping_add(offset) as *mut u8;
            let managed = (self.managed.as_mut_ptr() as usize).wrapping_add(offset) as *mut u8;
            self.allocated = core::slice::from_raw_parts_mut(allocated, length);
            self.managed = core::slice::from_raw_parts_mut(managed, length);
        }
    }

    /// Bytes needed for each of the two bitmaps of `frame_count` frames.
    pub const fn bitmap_bytes(frame_count: usize) -> usize {
        frame_count.div_ceil(8)
    }

    pub fn free(&mut self, address: u64) -> Result<(), FrameError> {
        if !address.is_multiple_of(FRAME_SIZE) {
            return Err(FrameError::UnalignedAddress);
        }
        let frame = address / FRAME_SIZE;
        let index = frame
            .checked_sub(self.base_frame)
            .and_then(|value| usize::try_from(value).ok())
            .filter(|value| *value < self.frame_count)
            .ok_or(FrameError::InvalidRegion)?;
        if !self.is_managed(index) {
            return Err(FrameError::InvalidRegion);
        }
        if !self.is_allocated(index) {
            return Err(FrameError::AlreadyFree);
        }
        self.set_free(index);
        self.free_frames += 1;
        self.hint = self.hint.min(index);
        Ok(())
    }

    fn is_allocated(&self, index: usize) -> bool {
        self.allocated[index / 8] & (1 << (index % 8)) != 0
    }

    fn is_managed(&self, index: usize) -> bool {
        self.managed[index / 8] & (1 << (index % 8)) != 0
    }

    fn set_allocated(&mut self, index: usize) {
        self.allocated[index / 8] |= 1 << (index % 8);
    }

    fn set_managed(&mut self, index: usize) {
        self.managed[index / 8] |= 1 << (index % 8);
    }

    fn set_free(&mut self, index: usize) {
        self.allocated[index / 8] &= !(1 << (index % 8));
    }
}

fn align_up(value: u64, alignment: u64) -> Option<u64> {
    value
        .checked_add(alignment - 1)
        .map(|value| value & !(alignment - 1))
}

/// Maps firmware memory-map types into the core's conservative classification.
pub const fn multiboot_memory_kind(kind: u32) -> MemoryKind {
    match kind {
        1 => MemoryKind::Usable,
        3 => MemoryKind::AcpiReclaimable,
        4 => MemoryKind::AcpiNvs,
        5 => MemoryKind::Bad,
        _ => MemoryKind::Reserved,
    }
}

#[cfg(test)]
mod tests {
    use super::{FRAME_SIZE, FrameAllocator, FrameError, multiboot_memory_kind};
    use crate::memory::{MemoryKind, MemoryRegion};

    #[test]
    fn contiguous_runs_skip_holes() {
        let mut bitmap = [0u8; 2];
        let mut managed = [0u8; 2];
        let mut allocator = FrameAllocator::new(0, 10, &mut bitmap, &mut managed).unwrap();
        let usable = MemoryRegion::new(0, 10 * FRAME_SIZE, MemoryKind::Usable).unwrap();
        allocator.add_usable_region(usable).unwrap();
        for _ in 0..5 {
            allocator.allocate().unwrap();
        }
        // Free: 1, 3, 5..10.
        allocator.free(FRAME_SIZE).unwrap();
        allocator.free(3 * FRAME_SIZE).unwrap();
        assert_eq!(
            allocator.allocate_contiguous(6),
            Err(FrameError::OutOfMemory)
        );
        assert_eq!(allocator.free_frames(), 7);
        assert_eq!(allocator.allocate_contiguous(3), Ok(5 * FRAME_SIZE));
        assert_eq!(allocator.free_frames(), 4);
        assert_eq!(allocator.allocate(), Ok(FRAME_SIZE));
        assert_eq!(allocator.allocate(), Ok(3 * FRAME_SIZE));
        assert_eq!(allocator.allocate(), Ok(8 * FRAME_SIZE));
    }

    #[test]
    fn allocates_and_frees_frames_without_duplicates() {
        let mut bitmap = [0u8; 2];
        let mut managed = [0u8; 2];
        let mut allocator = FrameAllocator::new(0x1000, 10, &mut bitmap, &mut managed).unwrap();
        let usable = MemoryRegion::new(0x1000, 10 * FRAME_SIZE, MemoryKind::Usable).unwrap();
        assert_eq!(allocator.add_usable_region(usable), Ok(10));
        assert_eq!(allocator.free_frames(), 10);

        let first = allocator.allocate().unwrap();
        let second = allocator.allocate().unwrap();
        assert_ne!(first, second);
        assert_eq!(allocator.free_frames(), 8);
        assert_eq!(allocator.free(first), Ok(()));
        assert_eq!(allocator.free(first), Err(FrameError::AlreadyFree));
        assert_eq!(allocator.allocate(), Ok(first));
    }

    #[test]
    fn reserved_ranges_are_not_returned() {
        let mut bitmap = [0u8; 2];
        let mut managed = [0u8; 2];
        let mut allocator = FrameAllocator::new(0x1000, 8, &mut bitmap, &mut managed).unwrap();
        let usable = MemoryRegion::new(0x1000, 8 * FRAME_SIZE, MemoryKind::Usable).unwrap();
        allocator.add_usable_region(usable).unwrap();
        assert_eq!(allocator.reserve_range(0x3001, 1), Ok(1));
        assert_eq!(allocator.free_frames(), 7);
        for _ in 0..7 {
            assert_ne!(allocator.allocate().unwrap(), 0x3000);
        }
        assert_eq!(allocator.allocate(), Err(FrameError::OutOfMemory));
    }

    #[test]
    fn clips_usable_regions_and_excludes_partial_pages() {
        let mut bitmap = [0u8; 2];
        let mut managed = [0u8; 2];
        let mut allocator = FrameAllocator::new(0x2000, 4, &mut bitmap, &mut managed).unwrap();
        let usable = MemoryRegion::new(0x1001, 0x5000, MemoryKind::Usable).unwrap();
        assert_eq!(allocator.add_usable_region(usable), Ok(4));
        assert_eq!(allocator.free_frames(), 4);
        assert_eq!(allocator.allocate(), Ok(0x2000));
        assert_eq!(allocator.add_usable_region(usable), Err(FrameError::Sealed));
        assert_eq!(allocator.free_frames(), 3);
    }

    #[test]
    fn rejects_non_usable_regions_and_invalid_configuration() {
        let mut bitmap = [0u8; 1];
        let mut managed = [0u8; 1];
        assert_eq!(
            FrameAllocator::new(0x1000, 0, &mut bitmap, &mut managed).err(),
            Some(FrameError::EmptyBitmap)
        );
        assert_eq!(
            FrameAllocator::new(0x1000, 9, &mut bitmap, &mut managed).err(),
            Some(FrameError::BitmapTooSmall)
        );
        assert_eq!(
            FrameAllocator::new(0x1001, 1, &mut bitmap, &mut managed).err(),
            Some(FrameError::UnalignedAddress)
        );
        let mut allocator = FrameAllocator::new(0x1000, 8, &mut bitmap, &mut managed).unwrap();
        let reserved = MemoryRegion::new(0x1000, FRAME_SIZE, MemoryKind::Reserved).unwrap();
        assert_eq!(
            allocator.add_usable_region(reserved),
            Err(FrameError::NotUsable)
        );
    }

    #[test]
    fn usable_regions_cannot_be_added_after_reservations() {
        let mut bitmap = [0u8; 1];
        let mut managed = [0u8; 1];
        let mut allocator = FrameAllocator::new(0x1000, 8, &mut bitmap, &mut managed).unwrap();
        // Reserving the kernel before the RAM is known must not be lost silently.
        assert_eq!(allocator.reserve_range(0x2000, FRAME_SIZE), Ok(0));
        let usable = MemoryRegion::new(0x1000, 8 * FRAME_SIZE, MemoryKind::Usable).unwrap();
        assert_eq!(allocator.add_usable_region(usable), Err(FrameError::Sealed));
        assert_eq!(allocator.free_frames(), 0);
        assert_eq!(allocator.allocate(), Err(FrameError::OutOfMemory));
    }

    #[test]
    fn usable_regions_cannot_be_added_after_allocation() {
        let mut bitmap = [0u8; 1];
        let mut managed = [0u8; 1];
        let mut allocator = FrameAllocator::new(0x1000, 4, &mut bitmap, &mut managed).unwrap();
        let low = MemoryRegion::new(0x1000, 2 * FRAME_SIZE, MemoryKind::Usable).unwrap();
        let high = MemoryRegion::new(0x3000, 2 * FRAME_SIZE, MemoryKind::Usable).unwrap();
        assert_eq!(allocator.add_usable_region(low), Ok(2));
        assert_eq!(allocator.allocate(), Ok(0x1000));
        assert_eq!(allocator.add_usable_region(high), Err(FrameError::Sealed));
    }

    #[test]
    fn exhausts_wraps_hint_and_reuses_freed_frames() {
        let mut bitmap = [0u8; 1];
        let mut managed = [0u8; 1];
        let mut allocator = FrameAllocator::new(0, 3, &mut bitmap, &mut managed).unwrap();
        let usable = MemoryRegion::new(0, 3 * FRAME_SIZE, MemoryKind::Usable).unwrap();
        assert_eq!(allocator.add_usable_region(usable), Ok(3));
        let frames = [
            allocator.allocate().unwrap(),
            allocator.allocate().unwrap(),
            allocator.allocate().unwrap(),
        ];
        assert_eq!(frames, [0, FRAME_SIZE, 2 * FRAME_SIZE]);
        assert_eq!(allocator.allocate(), Err(FrameError::OutOfMemory));
        assert_eq!(allocator.free(0), Ok(()));
        assert_eq!(allocator.allocate(), Ok(0));
        assert_eq!(allocator.free_frames(), 0);
    }

    #[test]
    fn free_rejects_foreign_unaligned_and_unmanaged_frames() {
        let mut bitmap = [0u8; 1];
        let mut managed = [0u8; 1];
        let mut allocator = FrameAllocator::new(0x10000, 4, &mut bitmap, &mut managed).unwrap();
        let usable = MemoryRegion::new(0x10000, 2 * FRAME_SIZE, MemoryKind::Usable).unwrap();
        allocator.add_usable_region(usable).unwrap();
        assert_eq!(allocator.free(0x10001), Err(FrameError::UnalignedAddress));
        assert_eq!(allocator.free(0xf000), Err(FrameError::InvalidRegion));
        assert_eq!(allocator.free(0x14000), Err(FrameError::InvalidRegion));
        // Inside the window, but never released as usable RAM.
        assert_eq!(allocator.free(0x12000), Err(FrameError::InvalidRegion));
        assert_eq!(allocator.free(0x10000), Err(FrameError::AlreadyFree));
        assert_eq!(allocator.free_frames(), 2);
    }

    #[test]
    fn partial_last_bitmap_byte_never_yields_frames_outside_window() {
        let mut bitmap = [0u8; 2];
        let mut managed = [0u8; 2];
        let mut allocator = FrameAllocator::new(0, 9, &mut bitmap, &mut managed).unwrap();
        let usable = MemoryRegion::new(0, 64 * FRAME_SIZE, MemoryKind::Usable).unwrap();
        assert_eq!(allocator.add_usable_region(usable), Ok(9));
        for expected in 0..9 {
            assert_eq!(allocator.allocate(), Ok(expected * FRAME_SIZE));
        }
        assert_eq!(allocator.allocate(), Err(FrameError::OutOfMemory));
    }

    #[test]
    fn handles_high_addresses_without_overflow() {
        let top = !(FRAME_SIZE - 1);
        let mut bitmap = [0u8; 1];
        let mut managed = [0u8; 1];
        // The window would end past u64::MAX.
        assert_eq!(
            FrameAllocator::new(top, 2, &mut bitmap, &mut managed).err(),
            Some(FrameError::InvalidRegion)
        );
        let base = top - 4 * FRAME_SIZE;
        let mut allocator = FrameAllocator::new(base, 4, &mut bitmap, &mut managed).unwrap();
        let usable = MemoryRegion::new(base, 4 * FRAME_SIZE, MemoryKind::Usable).unwrap();
        assert_eq!(allocator.add_usable_region(usable), Ok(4));
        assert_eq!(
            allocator.reserve_range(u64::MAX - 2, 8),
            Err(FrameError::InvalidRegion)
        );
        assert_eq!(allocator.reserve_range(top - 1, 1), Ok(1));
        assert_eq!(allocator.free_frames(), 3);
    }

    #[test]
    fn reservations_spanning_several_regions_count_only_free_managed_frames() {
        let mut bitmap = [0u8; 2];
        let mut managed = [0u8; 2];
        let mut allocator = FrameAllocator::new(0, 16, &mut bitmap, &mut managed).unwrap();
        let low = MemoryRegion::new(0, 4 * FRAME_SIZE, MemoryKind::Usable).unwrap();
        let high = MemoryRegion::new(8 * FRAME_SIZE, 4 * FRAME_SIZE, MemoryKind::Usable).unwrap();
        assert_eq!(allocator.add_usable_region(low), Ok(4));
        assert_eq!(allocator.add_usable_region(high), Ok(4));
        // Covers frames 2..10: four managed (2, 3, 8, 9) and four holes.
        assert_eq!(
            allocator.reserve_range(2 * FRAME_SIZE, 8 * FRAME_SIZE),
            Ok(4)
        );
        assert_eq!(
            allocator.reserve_range(2 * FRAME_SIZE, 8 * FRAME_SIZE),
            Ok(0)
        );
        assert_eq!(allocator.free_frames(), 4);
        let mut seen = [false; 16];
        while let Ok(address) = allocator.allocate() {
            seen[(address / FRAME_SIZE) as usize] = true;
        }
        let expected: [bool; 16] = core::array::from_fn(|i| matches!(i, 0 | 1 | 10 | 11));
        assert_eq!(seen, expected);
    }

    #[test]
    fn allocate_below_respects_the_limit() {
        let mut bitmap = [0u8; 2];
        let mut managed = [0u8; 2];
        let mut allocator = FrameAllocator::new(0, 16, &mut bitmap, &mut managed).unwrap();
        let usable = MemoryRegion::new(8 * FRAME_SIZE, 8 * FRAME_SIZE, MemoryKind::Usable).unwrap();
        allocator.add_usable_region(usable).unwrap();
        assert_eq!(
            allocator.allocate_below(8 * FRAME_SIZE),
            Err(FrameError::OutOfMemory)
        );
        assert_eq!(
            allocator.allocate_below(10 * FRAME_SIZE),
            Ok(8 * FRAME_SIZE)
        );
        assert_eq!(
            allocator.allocate_below(10 * FRAME_SIZE),
            Ok(9 * FRAME_SIZE)
        );
        assert_eq!(
            allocator.allocate_below(10 * FRAME_SIZE),
            Err(FrameError::OutOfMemory)
        );
        // A partial last frame below the limit does not count.
        assert_eq!(
            allocator.allocate_below(11 * FRAME_SIZE - 1),
            Err(FrameError::OutOfMemory)
        );
        assert_eq!(allocator.free_frames(), 6);
        assert_eq!(FrameAllocator::bitmap_bytes(9), 2);
    }

    #[test]
    fn multiboot_types_map_conservatively() {
        assert_eq!(multiboot_memory_kind(1), MemoryKind::Usable);
        assert_eq!(multiboot_memory_kind(2), MemoryKind::Reserved);
        assert_eq!(multiboot_memory_kind(3), MemoryKind::AcpiReclaimable);
        assert_eq!(multiboot_memory_kind(4), MemoryKind::AcpiNvs);
        assert_eq!(multiboot_memory_kind(5), MemoryKind::Bad);
        assert_eq!(multiboot_memory_kind(0), MemoryKind::Reserved);
        assert_eq!(multiboot_memory_kind(0xffff_ffff), MemoryKind::Reserved);
    }
}
