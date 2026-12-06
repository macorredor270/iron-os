//! Architecture-neutral physical memory map primitives.
//! Architecture boot code is responsible for translating firmware data into
//! these checked regions before the allocator is enabled.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum MemoryKind {
    Usable = 1,
    Reserved = 2,
    AcpiReclaimable = 3,
    AcpiNvs = 4,
    Bad = 5,
    BootloaderReclaimable = 0x100,
    Kernel = 0x101,
    Mmio = 0x102,
}

impl MemoryKind {
    /// Restrictiveness used to resolve overlapping firmware entries: when two
    /// entries cover the same byte, the higher rank wins. Usable RAM always
    /// loses, so an overlap can never turn reserved memory into free memory.
    pub const fn rank(self) -> u8 {
        match self {
            MemoryKind::Usable => 0,
            MemoryKind::BootloaderReclaimable => 1,
            MemoryKind::AcpiReclaimable => 2,
            MemoryKind::Kernel => 3,
            MemoryKind::Reserved => 4,
            MemoryKind::AcpiNvs => 5,
            MemoryKind::Mmio => 6,
            MemoryKind::Bad => 7,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            MemoryKind::Usable => "usable",
            MemoryKind::Reserved => "reserved",
            MemoryKind::AcpiReclaimable => "ACPI reclaimable",
            MemoryKind::AcpiNvs => "ACPI NVS",
            MemoryKind::Bad => "bad",
            MemoryKind::BootloaderReclaimable => "bootloader",
            MemoryKind::Kernel => "kernel",
            MemoryKind::Mmio => "MMIO",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MemoryRegion {
    pub base: u64,
    pub length: u64,
    pub kind: MemoryKind,
}

impl MemoryRegion {
    pub const fn new(base: u64, length: u64, kind: MemoryKind) -> Option<Self> {
        if length == 0 || base.checked_add(length).is_none() {
            None
        } else {
            Some(Self { base, length, kind })
        }
    }

    pub const fn end(self) -> Option<u64> {
        self.base.checked_add(self.length)
    }

    pub const fn contains(self, address: u64) -> bool {
        match self.end() {
            Some(end) => address >= self.base && address < end,
            None => false,
        }
    }

    pub const fn is_usable(self) -> bool {
        matches!(self.kind, MemoryKind::Usable)
    }
}

#[derive(Clone, Copy)]
pub struct MemoryMap<'a> {
    regions: &'a [MemoryRegion],
}

impl<'a> MemoryMap<'a> {
    pub const fn new(regions: &'a [MemoryRegion]) -> Self {
        Self { regions }
    }

    pub const fn regions(&self) -> &'a [MemoryRegion] {
        self.regions
    }

    pub fn usable_bytes(&self) -> u64 {
        self.regions
            .iter()
            .filter(|region| region.is_usable())
            .fold(0u64, |total, region| total.saturating_add(region.length))
    }

    pub fn usable_region_containing(&self, address: u64) -> Option<MemoryRegion> {
        self.regions
            .iter()
            .copied()
            .find(|region| region.is_usable() && region.contains(address))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MapError {
    /// More input regions than the builder can hold.
    TooManyRegions,
}

/// Collects raw firmware entries plus explicit reservations and produces a
/// sorted, non-overlapping, merged map. No heap: capacity is a const generic.
pub struct MemoryMapBuilder<const N: usize> {
    input: [MemoryRegion; N],
    input_count: usize,
    output: [MemoryRegion; N],
    output_count: usize,
}

const EMPTY_REGION: MemoryRegion = MemoryRegion {
    base: 0,
    length: 1,
    kind: MemoryKind::Reserved,
};

impl<const N: usize> Default for MemoryMapBuilder<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> MemoryMapBuilder<N> {
    pub const fn new() -> Self {
        Self {
            input: [EMPTY_REGION; N],
            input_count: 0,
            output: [EMPTY_REGION; N],
            output_count: 0,
        }
    }

    /// Adds a region; zero-length or overflowing entries are ignored.
    pub fn add(&mut self, base: u64, length: u64, kind: MemoryKind) -> Result<(), MapError> {
        let Some(region) = MemoryRegion::new(base, length, kind) else {
            return Ok(());
        };
        if self.input_count == N {
            return Err(MapError::TooManyRegions);
        }
        self.input[self.input_count] = region;
        self.input_count += 1;
        Ok(())
    }

    /// Builds the normalized map. Every byte covered by an input region gets
    /// the most restrictive kind among the regions that cover it; adjacent
    /// pieces of the same kind are merged.
    pub fn build(&mut self) -> Result<MemoryMap<'_>, MapError> {
        self.output_count = 0;
        // Walk the elementary intervals between consecutive region boundaries.
        let mut start = self.next_boundary(0, true);
        while let Some(begin) = start {
            let Some(end) = self.next_boundary(begin, false) else {
                break;
            };
            if let Some(kind) = self.kind_at(begin) {
                self.push(begin, end - begin, kind)?;
            }
            start = Some(end);
        }
        Ok(MemoryMap::new(&self.output[..self.output_count]))
    }

    /// Smallest region boundary strictly greater than `after` (or >= when
    /// `inclusive`).
    fn next_boundary(&self, after: u64, inclusive: bool) -> Option<u64> {
        let mut best: Option<u64> = None;
        for region in &self.input[..self.input_count] {
            let end = region.base + region.length;
            for point in [region.base, end] {
                let candidate = if inclusive {
                    point >= after
                } else {
                    point > after
                };
                if candidate && best.is_none_or(|current| point < current) {
                    best = Some(point);
                }
            }
        }
        best
    }

    fn kind_at(&self, address: u64) -> Option<MemoryKind> {
        let mut best: Option<MemoryKind> = None;
        for region in &self.input[..self.input_count] {
            if region.contains(address) && best.is_none_or(|kind| region.kind.rank() > kind.rank())
            {
                best = Some(region.kind);
            }
        }
        best
    }

    fn push(&mut self, base: u64, length: u64, kind: MemoryKind) -> Result<(), MapError> {
        if let Some(last) = self.output[..self.output_count].last_mut()
            && last.kind == kind
            && last.base + last.length == base
        {
            last.length += length;
            return Ok(());
        }
        if self.output_count == N {
            return Err(MapError::TooManyRegions);
        }
        self.output[self.output_count] = MemoryRegion { base, length, kind };
        self.output_count += 1;
        Ok(())
    }
}

impl MemoryMap<'_> {
    /// Highest end address of any usable region.
    pub fn usable_end(&self) -> u64 {
        self.regions
            .iter()
            .filter(|region| region.is_usable())
            .filter_map(|region| region.end())
            .max()
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::{MemoryKind, MemoryMap, MemoryMapBuilder, MemoryRegion};

    fn region(base: u64, length: u64, kind: MemoryKind) -> MemoryRegion {
        MemoryRegion::new(base, length, kind).unwrap()
    }

    #[test]
    fn normalizes_overlaps_with_the_most_restrictive_kind() {
        let mut builder = MemoryMapBuilder::<16>::new();
        builder.add(0x0, 0x9fc00, MemoryKind::Usable).unwrap();
        builder
            .add(0x100000, 0x7f00000, MemoryKind::Usable)
            .unwrap();
        // Firmware bug: a reserved hole overlapping usable RAM.
        builder.add(0x200000, 0x1000, MemoryKind::Reserved).unwrap();
        // Our own reservations on top.
        builder.add(0x0, 0x100000, MemoryKind::Reserved).unwrap();
        builder
            .add(0x7000000, 0x2000000, MemoryKind::Usable)
            .unwrap(); // overlaps + extends
        let map = builder.build().unwrap();
        assert_eq!(
            map.regions(),
            &[
                region(0x0, 0x100000, MemoryKind::Reserved),
                region(0x100000, 0x100000, MemoryKind::Usable),
                region(0x200000, 0x1000, MemoryKind::Reserved),
                region(0x201000, 0x8dff000, MemoryKind::Usable),
            ]
        );
        assert_eq!(map.usable_end(), 0x9000000);
    }

    #[test]
    fn unsorted_input_with_gaps_and_adjacent_merges() {
        let mut builder = MemoryMapBuilder::<8>::new();
        builder.add(0x5000, 0x1000, MemoryKind::Usable).unwrap();
        builder.add(0x1000, 0x1000, MemoryKind::Usable).unwrap();
        builder.add(0x2000, 0x1000, MemoryKind::Usable).unwrap();
        builder.add(0x0, 0, MemoryKind::Usable).unwrap(); // ignored
        builder.add(0xf000, 0x1000, MemoryKind::Bad).unwrap();
        builder.add(0xf800, 0x1000, MemoryKind::Usable).unwrap();
        let map = builder.build().unwrap();
        assert_eq!(
            map.regions(),
            &[
                region(0x1000, 0x2000, MemoryKind::Usable),
                region(0x5000, 0x1000, MemoryKind::Usable),
                region(0xf000, 0x1000, MemoryKind::Bad),
                region(0x10000, 0x800, MemoryKind::Usable),
            ]
        );
    }

    #[test]
    fn capacity_is_reported() {
        let mut builder = MemoryMapBuilder::<2>::new();
        builder.add(0, 0x1000, MemoryKind::Usable).unwrap();
        builder.add(0x2000, 0x1000, MemoryKind::Usable).unwrap();
        assert!(builder.add(0x4000, 0x1000, MemoryKind::Usable).is_err());
        // Two inputs that split into three output pieces exceed capacity.
        let mut builder = MemoryMapBuilder::<2>::new();
        builder.add(0, 0x3000, MemoryKind::Usable).unwrap();
        builder.add(0x1000, 0x1000, MemoryKind::Reserved).unwrap();
        assert!(builder.build().is_err());
    }

    #[test]
    fn rejects_empty_and_overflowing_regions() {
        assert!(MemoryRegion::new(0x1000, 0, MemoryKind::Usable).is_none());
        assert!(MemoryRegion::new(u64::MAX - 3, 8, MemoryKind::Usable).is_none());
    }

    #[test]
    fn sums_only_usable_regions() {
        let regions = [
            MemoryRegion::new(0x1000, 0x2000, MemoryKind::Usable).unwrap(),
            MemoryRegion::new(0x4000, 0x1000, MemoryKind::Reserved).unwrap(),
            MemoryRegion::new(0x5000, 0x3000, MemoryKind::Usable).unwrap(),
        ];
        assert_eq!(MemoryMap::new(&regions).usable_bytes(), 0x5000);
    }

    #[test]
    fn finds_only_usable_containing_region() {
        let regions = [
            MemoryRegion::new(0x1000, 0x1000, MemoryKind::Reserved).unwrap(),
            MemoryRegion::new(0x2000, 0x1000, MemoryKind::Usable).unwrap(),
        ];
        let map = MemoryMap::new(&regions);
        assert!(map.usable_region_containing(0x1800).is_none());
        assert_eq!(map.usable_region_containing(0x2fff).unwrap().base, 0x2000);
        assert!(map.usable_region_containing(0x3000).is_none());
    }
}
