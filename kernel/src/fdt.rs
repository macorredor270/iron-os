//! Flattened Device Tree (devicetree.org specification v0.4) reader.
//!
//! Only what boot needs: header validation, the memory reservation block,
//! `/memory*` nodes, `/reserved-memory` children and `/chosen` properties.
//! Every offset is bounds-checked; a malformed blob yields an error, never
//! an out-of-bounds read.

pub const MAGIC: u32 = 0xd00d_feed;
const BEGIN_NODE: u32 = 1;
const END_NODE: u32 = 2;
const PROP: u32 = 3;
const NOP: u32 = 4;
const END: u32 = 9;
const MAX_DEPTH: usize = 16;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FdtError {
    BadMagic,
    BadHeader,
    Truncated,
    Malformed,
}

#[derive(Clone, Copy)]
pub struct Fdt<'a> {
    blob: &'a [u8],
    structure: &'a [u8],
    strings: &'a [u8],
    reservations: &'a [u8],
}

fn be32(bytes: &[u8], offset: usize) -> Result<u32, FdtError> {
    let slice = bytes.get(offset..offset + 4).ok_or(FdtError::Truncated)?;
    Ok(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn be64(bytes: &[u8], offset: usize) -> Result<u64, FdtError> {
    Ok(((be32(bytes, offset)? as u64) << 32) | be32(bytes, offset + 4)? as u64)
}

/// Reads the total size from a header in memory, before building a slice.
///
/// # Safety
/// `address` must point to at least 8 readable bytes.
pub unsafe fn total_size(address: *const u8) -> Option<usize> {
    // SAFETY: caller guarantees 8 readable bytes.
    let header = unsafe { core::slice::from_raw_parts(address, 8) };
    if be32(header, 0).ok()? != MAGIC {
        return None;
    }
    Some(be32(header, 4).ok()? as usize)
}

impl<'a> Fdt<'a> {
    pub fn new(blob: &'a [u8]) -> Result<Self, FdtError> {
        if be32(blob, 0)? != MAGIC {
            return Err(FdtError::BadMagic);
        }
        let total = be32(blob, 4)? as usize;
        let off_struct = be32(blob, 8)? as usize;
        let off_strings = be32(blob, 12)? as usize;
        let off_reservations = be32(blob, 16)? as usize;
        let version = be32(blob, 20)?;
        let strings_size = be32(blob, 32)? as usize;
        let struct_size = be32(blob, 36)? as usize;
        if version < 17 || total > blob.len() || total < 40 {
            return Err(FdtError::BadHeader);
        }
        let blob = &blob[..total];
        let structure = blob
            .get(
                off_struct
                    ..off_struct
                        .checked_add(struct_size)
                        .ok_or(FdtError::BadHeader)?,
            )
            .ok_or(FdtError::BadHeader)?;
        let strings = blob
            .get(
                off_strings
                    ..off_strings
                        .checked_add(strings_size)
                        .ok_or(FdtError::BadHeader)?,
            )
            .ok_or(FdtError::BadHeader)?;
        let reservations = blob.get(off_reservations..).ok_or(FdtError::BadHeader)?;
        Ok(Self {
            blob,
            structure,
            strings,
            reservations,
        })
    }

    pub fn total_size(&self) -> usize {
        self.blob.len()
    }

    /// Entries of the memory reservation block (`/memreserve/`).
    pub fn for_each_reservation(&self, mut visit: impl FnMut(u64, u64)) -> Result<(), FdtError> {
        let mut offset = 0;
        loop {
            let address = be64(self.reservations, offset)?;
            let size = be64(self.reservations, offset + 8)?;
            if address == 0 && size == 0 {
                return Ok(());
            }
            visit(address, size);
            offset += 16;
        }
    }

    fn string(&self, offset: usize) -> Result<&'a [u8], FdtError> {
        let tail = self.strings.get(offset..).ok_or(FdtError::Malformed)?;
        let end = tail
            .iter()
            .position(|&byte| byte == 0)
            .ok_or(FdtError::Malformed)?;
        Ok(&tail[..end])
    }

    /// Walks the structure block, calling `visit(path_depth, node_name,
    /// parent_name, property_name, value)` for every property. Node names are
    /// the full unit names (e.g. `memory@40000000`).
    fn walk(
        &self,
        mut visit: impl FnMut(usize, &'a [u8], &'a [u8], &'a [u8], &'a [u8]) -> Result<(), FdtError>,
    ) -> Result<(), FdtError> {
        self.walk_nodes(|_, depth, node, parent, property, value| {
            visit(depth, node, parent, property, value)
        })
    }

    /// Like `walk`, plus a per-node sequence number (unique node identity).
    fn walk_nodes(
        &self,
        mut visit: impl FnMut(
            usize,
            usize,
            &'a [u8],
            &'a [u8],
            &'a [u8],
            &'a [u8],
        ) -> Result<(), FdtError>,
    ) -> Result<(), FdtError> {
        let mut ids = [0usize; MAX_DEPTH];
        let mut next_id = 0usize;
        let mut names: [&[u8]; MAX_DEPTH] = [&[]; MAX_DEPTH];
        let mut depth = 0usize;
        let mut offset = 0usize;
        loop {
            let token = be32(self.structure, offset)?;
            offset += 4;
            match token {
                BEGIN_NODE => {
                    let tail = self.structure.get(offset..).ok_or(FdtError::Truncated)?;
                    let length = tail
                        .iter()
                        .position(|&byte| byte == 0)
                        .ok_or(FdtError::Malformed)?;
                    if depth >= MAX_DEPTH {
                        return Err(FdtError::Malformed);
                    }
                    names[depth] = &tail[..length];
                    ids[depth] = next_id;
                    next_id += 1;
                    depth += 1;
                    offset += (length + 1).next_multiple_of(4);
                }
                END_NODE => {
                    depth = depth.checked_sub(1).ok_or(FdtError::Malformed)?;
                }
                PROP => {
                    let length = be32(self.structure, offset)? as usize;
                    let name_offset = be32(self.structure, offset + 4)? as usize;
                    offset += 8;
                    let value = self
                        .structure
                        .get(offset..offset.checked_add(length).ok_or(FdtError::Malformed)?)
                        .ok_or(FdtError::Truncated)?;
                    offset += length.next_multiple_of(4);
                    if depth == 0 {
                        return Err(FdtError::Malformed);
                    }
                    let parent = if depth >= 2 { names[depth - 2] } else { &[] };
                    visit(
                        ids[depth - 1],
                        depth,
                        names[depth - 1],
                        parent,
                        self.string(name_offset)?,
                        value,
                    )?;
                }
                NOP => {}
                END => return Ok(()),
                _ => return Err(FdtError::Malformed),
            }
        }
    }

    /// Root `#address-cells` and `#size-cells` (defaults 2 and 1).
    fn root_cells(&self) -> Result<(usize, usize), FdtError> {
        let (mut address_cells, mut size_cells) = (2usize, 1usize);
        self.walk(|depth, _, _, property, value| {
            if depth == 1 {
                if property == b"#address-cells" {
                    address_cells = be32(value, 0)? as usize;
                } else if property == b"#size-cells" {
                    size_cells = be32(value, 0)? as usize;
                }
            }
            Ok(())
        })?;
        if !(1..=2).contains(&address_cells) || !(0..=2).contains(&size_cells) {
            return Err(FdtError::Malformed);
        }
        Ok((address_cells, size_cells))
    }

    fn for_each_reg(
        cells: (usize, usize),
        value: &[u8],
        visit: &mut impl FnMut(u64, u64),
    ) -> Result<(), FdtError> {
        let (address_cells, size_cells) = cells;
        let stride = (address_cells + size_cells) * 4;
        if stride == 0 || !value.len().is_multiple_of(stride) {
            return Err(FdtError::Malformed);
        }
        for entry in value.chunks_exact(stride) {
            let read = |offset: usize, count: usize| -> Result<u64, FdtError> {
                match count {
                    0 => Ok(0),
                    1 => Ok(be32(entry, offset)? as u64),
                    _ => be64(entry, offset),
                }
            };
            let address = read(0, address_cells)?;
            let size = read(address_cells * 4, size_cells)?;
            visit(address, size);
        }
        Ok(())
    }

    /// `reg` ranges of every top-level `memory` node (`device_type =
    /// "memory"` or a name starting with `memory`).
    pub fn for_each_memory(&self, mut visit: impl FnMut(u64, u64)) -> Result<(), FdtError> {
        let cells = self.root_cells()?;
        self.walk(|depth, node, _, property, value| {
            let is_memory_node = node == b"memory" || node.starts_with(b"memory@");
            if depth == 2 && is_memory_node && property == b"reg" {
                Self::for_each_reg(cells, value, &mut visit)?;
            }
            Ok(())
        })
    }

    /// `reg` ranges of the first top-level node whose `compatible` list
    /// contains one of `compatibles`. Returns the matching compatible string.
    pub fn find_compatible(
        &self,
        compatibles: &[&'static [u8]],
        mut visit: impl FnMut(u64, u64),
    ) -> Result<Option<&'static [u8]>, FdtError> {
        let cells = self.root_cells()?;
        let mut found: Option<(usize, &'static [u8])> = None;
        self.walk_nodes(|id, depth, _, _, property, value| {
            if found.is_none() && depth == 2 && property == b"compatible" {
                for entry in value.split(|&byte| byte == 0) {
                    if let Some(matched) = compatibles.iter().find(|wanted| **wanted == entry) {
                        found = Some((id, matched));
                        break;
                    }
                }
            }
            Ok(())
        })?;
        let Some((node, matched)) = found else {
            return Ok(None);
        };
        self.walk_nodes(|id, _, _, _, property, value| {
            if id == node && property == b"reg" {
                Self::for_each_reg(cells, value, &mut visit)?;
            }
            Ok(())
        })?;
        Ok(Some(matched))
    }

    /// Value of `property` in the first top-level node compatible with one
    /// of `compatibles` (for example the `interrupts` of a UART).
    pub fn node_property(
        &self,
        compatibles: &[&'static [u8]],
        property_name: &[u8],
    ) -> Result<Option<&'a [u8]>, FdtError> {
        let mut node = None;
        self.walk_nodes(|id, depth, _, _, property, value| {
            if node.is_none()
                && depth == 2
                && property == b"compatible"
                && value
                    .split(|&byte| byte == 0)
                    .any(|entry| compatibles.contains(&entry))
            {
                node = Some(id);
            }
            Ok(())
        })?;
        let Some(node) = node else {
            return Ok(None);
        };
        let mut found = None;
        self.walk_nodes(|id, _, _, _, property, value| {
            if id == node && property == property_name && found.is_none() {
                found = Some(value);
            }
            Ok(())
        })?;
        Ok(found)
    }

    /// Interrupt ID of the top-level node compatible with `compatible` whose
    /// `reg` starts at `address`. Only GIC SPI (type 0) and PPI (type 1)
    /// entries of the `interrupts` property are understood.
    pub fn interrupts_at(&self, compatible: &[u8], address: u64) -> Result<Option<u32>, FdtError> {
        let cells = self.root_cells()?;
        // Top-level nodes compatible with `compatible`, in tree order. The
        // fixed array keeps this reader free of allocation; a device tree with
        // more than 32 such nodes is not one we boot.
        let mut candidates = [usize::MAX; 32];
        let mut count = 0;
        self.walk_nodes(|id, depth, _, _, property, value| {
            if depth == 2
                && property == b"compatible"
                && count < candidates.len()
                && value
                    .split(|&byte| byte == 0)
                    .any(|entry| entry == compatible)
            {
                candidates[count] = id;
                count += 1;
            }
            Ok(())
        })?;
        for &node in candidates.iter().take(count) {
            let mut base = None;
            let mut irq = None;
            self.walk_nodes(|id, _, _, _, property, value| {
                if id != node {
                    return Ok(());
                }
                if property == b"reg" && base.is_none() {
                    Self::for_each_reg(cells, value, &mut |first, _| {
                        if base.is_none() {
                            base = Some(first);
                        }
                    })?;
                } else if property == b"interrupts" && value.len() >= 12 {
                    let cell = |index: usize| -> u32 {
                        u32::from_be_bytes(value[index * 4..index * 4 + 4].try_into().unwrap())
                    };
                    irq = match cell(0) {
                        0 => Some(32 + cell(1)), // SPI
                        1 => Some(16 + cell(1)), // PPI
                        _ => None,
                    };
                }
                Ok(())
            })?;
            if base == Some(address)
                && let Some(irq) = irq
                && irq < 1020
            {
                return Ok(Some(irq));
            }
        }
        Ok(None)
    }

    /// `reg` ranges of `/reserved-memory` children. Assumes the children use
    /// the root cell sizes, which the specification requires for this node.
    pub fn for_each_reserved_memory(
        &self,
        mut visit: impl FnMut(u64, u64),
    ) -> Result<(), FdtError> {
        let cells = self.root_cells()?;
        self.walk(|depth, _, parent, property, value| {
            if depth == 3 && parent == b"reserved-memory" && property == b"reg" {
                Self::for_each_reg(cells, value, &mut visit)?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::{Fdt, FdtError, MAGIC};
    use std::vec::Vec;

    /// Tiny FDT writer for tests.
    struct Builder {
        structure: Vec<u8>,
        strings: Vec<u8>,
    }

    impl Builder {
        fn new() -> Self {
            Self {
                structure: Vec::new(),
                strings: Vec::new(),
            }
        }
        fn word(&mut self, value: u32) {
            self.structure.extend_from_slice(&value.to_be_bytes());
        }
        fn pad(&mut self) {
            while !self.structure.len().is_multiple_of(4) {
                self.structure.push(0);
            }
        }
        fn begin(&mut self, name: &str) -> &mut Self {
            self.word(1);
            self.structure.extend_from_slice(name.as_bytes());
            self.structure.push(0);
            self.pad();
            self
        }
        fn end(&mut self) -> &mut Self {
            self.word(2);
            self
        }
        fn property(&mut self, name: &str, value: &[u8]) -> &mut Self {
            let offset = self.strings.len() as u32;
            self.strings.extend_from_slice(name.as_bytes());
            self.strings.push(0);
            self.word(3);
            self.word(value.len() as u32);
            self.word(offset);
            self.structure.extend_from_slice(value);
            self.pad();
            self
        }
        fn cells(values: &[u32]) -> Vec<u8> {
            values
                .iter()
                .flat_map(|value| value.to_be_bytes())
                .collect()
        }
        fn finish(&mut self, reservations: &[(u64, u64)]) -> Vec<u8> {
            self.word(9);
            let mut reserve = Vec::new();
            for &(address, size) in reservations {
                reserve.extend_from_slice(&address.to_be_bytes());
                reserve.extend_from_slice(&size.to_be_bytes());
            }
            reserve.extend_from_slice(&[0; 16]);
            let off_reserve = 40u32;
            let off_struct = off_reserve + reserve.len() as u32;
            let off_strings = off_struct + self.structure.len() as u32;
            let total = off_strings + self.strings.len() as u32;
            let mut blob = Vec::new();
            for value in [
                MAGIC,
                total,
                off_struct,
                off_strings,
                off_reserve,
                17,
                16,
                0,
                self.strings.len() as u32,
                self.structure.len() as u32,
            ] {
                blob.extend_from_slice(&value.to_be_bytes());
            }
            blob.extend_from_slice(&reserve);
            blob.extend_from_slice(&self.structure);
            blob.extend_from_slice(&self.strings);
            blob
        }
    }

    fn qemu_like_tree() -> Vec<u8> {
        let mut builder = Builder::new();
        builder
            .begin("")
            .property("#address-cells", &Builder::cells(&[2]))
            .property("#size-cells", &Builder::cells(&[2]))
            .property("compatible", b"linux,dummy-virt\0")
            .begin("memory@40000000")
            .property("device_type", b"memory\0")
            .property(
                "reg",
                &Builder::cells(&[0, 0x4000_0000, 0, 0x1000_0000, 1, 0, 0, 0x4000_0000]),
            )
            .end()
            .begin("reserved-memory")
            .property("#address-cells", &Builder::cells(&[2]))
            .begin("secmon@41000000")
            .property("reg", &Builder::cells(&[0, 0x4100_0000, 0, 0x10_0000]))
            .end()
            .end()
            .begin("intc@8000000")
            .property(
                "reg",
                &Builder::cells(&[0, 0x0800_0000, 0, 0x1_0000, 0, 0x0801_0000, 0, 0x1_0000]),
            )
            .property("compatible", b"arm,cortex-a15-gic\0")
            .end()
            .begin("pl011@9000000")
            .property("compatible", b"arm,pl011\0arm,primecell\0")
            .property("reg", &Builder::cells(&[0, 0x0900_0000, 0, 0x1000]))
            .end()
            .end();
        builder.finish(&[(0x4800_0000, 0x2000)])
    }

    #[test]
    fn reads_memory_reservations_and_reserved_memory() {
        let blob = qemu_like_tree();
        let fdt = Fdt::new(&blob).unwrap();
        let mut memory = Vec::new();
        fdt.for_each_memory(|address, size| memory.push((address, size)))
            .unwrap();
        assert_eq!(
            memory,
            [(0x4000_0000, 0x1000_0000), (0x1_0000_0000, 0x4000_0000)]
        );
        let mut reserved = Vec::new();
        fdt.for_each_reservation(|address, size| reserved.push((address, size)))
            .unwrap();
        assert_eq!(reserved, [(0x4800_0000, 0x2000)]);
        let mut reserved_memory = Vec::new();
        fdt.for_each_reserved_memory(|address, size| reserved_memory.push((address, size)))
            .unwrap();
        assert_eq!(reserved_memory, [(0x4100_0000, 0x10_0000)]);
        assert_eq!(fdt.total_size(), blob.len());

        // `reg` may come before `compatible`; secondary compatibles match too.
        let mut gic = Vec::new();
        let matched = fdt
            .find_compatible(&[b"arm,gic-400", b"arm,cortex-a15-gic"], |a, s| {
                gic.push((a, s))
            })
            .unwrap();
        assert_eq!(matched, Some(&b"arm,cortex-a15-gic"[..]));
        assert_eq!(gic, [(0x0800_0000, 0x1_0000), (0x0801_0000, 0x1_0000)]);
        let mut uart = Vec::new();
        assert!(
            fdt.find_compatible(&[b"arm,primecell"], |a, s| uart.push((a, s)))
                .unwrap()
                .is_some()
        );
        assert_eq!(uart, [(0x0900_0000, 0x1000)]);
        assert_eq!(
            fdt.find_compatible(&[b"arm,gic-v3"], |_, _| {}).unwrap(),
            None
        );
        assert_eq!(
            unsafe { super::total_size(blob.as_ptr()) },
            Some(blob.len())
        );
    }

    #[test]
    fn handles_32_bit_cells() {
        let mut builder = Builder::new();
        builder
            .begin("")
            .property("#address-cells", &Builder::cells(&[1]))
            .property("#size-cells", &Builder::cells(&[1]))
            .begin("memory")
            .property("reg", &Builder::cells(&[0, 0x3b40_0000]))
            .end()
            .end();
        let blob = builder.finish(&[]);
        let mut memory = Vec::new();
        Fdt::new(&blob)
            .unwrap()
            .for_each_memory(|a, s| memory.push((a, s)))
            .unwrap();
        assert_eq!(memory, [(0, 0x3b40_0000)]);
    }

    #[test]
    fn rejects_corrupt_blobs_without_panicking() {
        let blob = qemu_like_tree();
        assert_eq!(Fdt::new(&blob[..20]).err(), Some(FdtError::Truncated));
        let mut bad_magic = blob.clone();
        bad_magic[0] = 0;
        assert_eq!(Fdt::new(&bad_magic).err(), Some(FdtError::BadMagic));
        // Truncating or corrupting every byte must never panic.
        for cut in 0..blob.len() {
            let _ = Fdt::new(&blob[..cut]).map(|fdt| fdt.for_each_memory(|_, _| {}));
        }
        for index in 40..blob.len() {
            let mut corrupt = blob.clone();
            corrupt[index] ^= 0xff;
            if let Ok(fdt) = Fdt::new(&corrupt) {
                let _ = fdt.for_each_memory(|_, _| {});
                let _ = fdt.for_each_reserved_memory(|_, _| {});
                let _ = fdt.for_each_reservation(|_, _| {});
            }
        }
    }
}
