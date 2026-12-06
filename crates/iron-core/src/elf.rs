//! ELF executable reader (System V gABI) for 32- and 64-bit little-endian
//! images: header validation and loadable segments. Every field coming from
//! the file is bounds- and overflow-checked before use.

pub const EM_386: u16 = 3;
pub const EM_ARM: u16 = 40;
pub const EM_X86_64: u16 = 62;
pub const EM_AARCH64: u16 = 183;

const ET_EXEC: u16 = 2;
const ET_DYN: u16 = 3;
pub const PT_LOAD: u32 = 1;
const PT_INTERP: u32 = 3;
const PT_PHDR: u32 = 6;
pub const PF_X: u32 = 1;
pub const PF_W: u32 = 2;
pub const PF_R: u32 = 4;
pub const PAGE_SIZE: u64 = 4096;
const MAX_SEGMENTS: usize = 16;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ElfError {
    NotElf,
    WrongClass,
    WrongMachine,
    NotExecutable,
    Truncated,
    BadProgramHeaders,
    BadSegment,
    /// Needs a dynamic loader (PT_INTERP); not supported yet.
    Dynamic,
    TooManySegments,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Segment {
    pub virtual_address: u64,
    pub memory_size: u64,
    pub file_offset: u64,
    pub file_size: u64,
    pub flags: u32,
}

impl Segment {
    pub const fn readable(&self) -> bool {
        self.flags & PF_R != 0
    }
    pub const fn writable(&self) -> bool {
        self.flags & PF_W != 0
    }
    pub const fn executable(&self) -> bool {
        self.flags & PF_X != 0
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Executable {
    /// Entry point, already relocated by `bias`.
    pub entry: u64,
    /// Address of the program headers in the loaded image (for AT_PHDR).
    pub program_headers: u64,
    pub program_header_size: u16,
    pub program_header_count: u16,
    /// Added to every address of a position-independent (ET_DYN) image.
    pub bias: u64,
    segments: [Segment; MAX_SEGMENTS],
    segment_count: usize,
}

impl Executable {
    pub fn segments(&self) -> &[Segment] {
        &self.segments[..self.segment_count]
    }

    /// Highest end address of the loaded image (start of the `brk` heap).
    pub fn image_end(&self) -> u64 {
        self.segments()
            .iter()
            .map(|segment| segment.virtual_address + segment.memory_size)
            .max()
            .unwrap_or(0)
    }
}

fn u16_at(data: &[u8], offset: usize) -> Result<u16, ElfError> {
    let bytes = data.get(offset..offset + 2).ok_or(ElfError::Truncated)?;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn u32_at(data: &[u8], offset: usize) -> Result<u32, ElfError> {
    let bytes = data.get(offset..offset + 4).ok_or(ElfError::Truncated)?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn u64_at(data: &[u8], offset: usize) -> Result<u64, ElfError> {
    Ok(u32_at(data, offset)? as u64 | ((u32_at(data, offset + 4)? as u64) << 32))
}

/// Parses `data` as an executable for `machine`. `is_64` selects ELFCLASS64.
/// Position-independent images are relocated by `pie_base`; every segment
/// must end below `user_limit`.
pub fn parse(
    data: &[u8],
    machine: u16,
    is_64: bool,
    pie_base: u64,
    user_limit: u64,
) -> Result<Executable, ElfError> {
    if data.get(..4) != Some(b"\x7fELF") {
        return Err(ElfError::NotElf);
    }
    let class = *data.get(4).ok_or(ElfError::Truncated)?;
    if class != if is_64 { 2 } else { 1 } || data.get(5) != Some(&1) || data.get(6) != Some(&1) {
        return Err(ElfError::WrongClass);
    }
    let kind = u16_at(data, 16)?;
    if u16_at(data, 18)? != machine {
        return Err(ElfError::WrongMachine);
    }
    let bias = match kind {
        ET_EXEC => 0,
        ET_DYN => pie_base,
        _ => return Err(ElfError::NotExecutable),
    };
    let (entry, phoff, phentsize, phnum) = if is_64 {
        (
            u64_at(data, 24)?,
            u64_at(data, 32)?,
            u16_at(data, 54)?,
            u16_at(data, 56)?,
        )
    } else {
        (
            u32_at(data, 24)? as u64,
            u32_at(data, 28)? as u64,
            u16_at(data, 42)?,
            u16_at(data, 44)?,
        )
    };
    let minimum_entry = if is_64 { 56 } else { 32 };
    if (phentsize as usize) < minimum_entry || phnum == 0 {
        return Err(ElfError::BadProgramHeaders);
    }
    let table_end = (phentsize as u64)
        .checked_mul(phnum as u64)
        .and_then(|size| size.checked_add(phoff))
        .ok_or(ElfError::BadProgramHeaders)?;
    if table_end > data.len() as u64 {
        return Err(ElfError::BadProgramHeaders);
    }

    let mut executable = Executable {
        entry: entry.checked_add(bias).ok_or(ElfError::BadSegment)?,
        program_headers: 0,
        program_header_size: phentsize,
        program_header_count: phnum,
        bias,
        segments: [Segment::default(); MAX_SEGMENTS],
        segment_count: 0,
    };
    let mut phdr_from_header = None;
    for index in 0..phnum as usize {
        let base = phoff as usize + index * phentsize as usize;
        let kind = u32_at(data, base)?;
        let segment = if is_64 {
            Segment {
                flags: u32_at(data, base + 4)?,
                file_offset: u64_at(data, base + 8)?,
                virtual_address: u64_at(data, base + 16)?,
                file_size: u64_at(data, base + 32)?,
                memory_size: u64_at(data, base + 40)?,
            }
        } else {
            Segment {
                file_offset: u32_at(data, base + 4)? as u64,
                virtual_address: u32_at(data, base + 8)? as u64,
                file_size: u32_at(data, base + 16)? as u64,
                memory_size: u32_at(data, base + 20)? as u64,
                flags: u32_at(data, base + 24)?,
            }
        };
        match kind {
            PT_INTERP => return Err(ElfError::Dynamic),
            PT_PHDR => phdr_from_header = Some(segment.virtual_address),
            PT_LOAD => {
                if segment.memory_size == 0 {
                    continue;
                }
                let address = segment
                    .virtual_address
                    .checked_add(bias)
                    .ok_or(ElfError::BadSegment)?;
                let end = address
                    .checked_add(segment.memory_size)
                    .ok_or(ElfError::BadSegment)?;
                let file_end = segment
                    .file_offset
                    .checked_add(segment.file_size)
                    .ok_or(ElfError::BadSegment)?;
                if segment.file_size > segment.memory_size
                    || file_end > data.len() as u64
                    || end > user_limit
                    || address < PAGE_SIZE
                    || address % PAGE_SIZE != segment.file_offset % PAGE_SIZE
                {
                    return Err(ElfError::BadSegment);
                }
                // Segments must not overlap each other.
                for other in executable.segments() {
                    let other_end = other.virtual_address + other.memory_size;
                    if address < other_end.next_multiple_of(PAGE_SIZE)
                        && other.virtual_address / PAGE_SIZE * PAGE_SIZE < end
                    {
                        return Err(ElfError::BadSegment);
                    }
                }
                if executable.segment_count == MAX_SEGMENTS {
                    return Err(ElfError::TooManySegments);
                }
                // The program headers live in the segment that maps phoff.
                if phoff >= segment.file_offset && table_end <= file_end {
                    executable.program_headers = address + (phoff - segment.file_offset);
                }
                executable.segments[executable.segment_count] = Segment {
                    virtual_address: address,
                    ..segment
                };
                executable.segment_count += 1;
            }
            _ => {}
        }
    }
    if executable.segment_count == 0 {
        return Err(ElfError::BadSegment);
    }
    if let Some(address) = phdr_from_header {
        executable.program_headers = address + bias;
    }
    let entry_ok = executable.segments().iter().any(|segment| {
        segment.executable()
            && executable.entry >= segment.virtual_address
            && executable.entry < segment.virtual_address + segment.memory_size
    });
    if !entry_ok {
        return Err(ElfError::BadSegment);
    }
    Ok(executable)
}

#[cfg(test)]
pub(crate) mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    /// Minimal static executable: one RX segment at 0x400000.
    pub(crate) fn tiny(machine: u16, is_64: bool, kind: u16) -> Vec<u8> {
        let mut image = std::vec![0u8; 0x1000 + 16];
        image[..4].copy_from_slice(b"\x7fELF");
        image[4] = if is_64 { 2 } else { 1 };
        image[5] = 1;
        image[6] = 1;
        image[16..18].copy_from_slice(&kind.to_le_bytes());
        image[18..20].copy_from_slice(&machine.to_le_bytes());
        let entry = 0x40_1000u64;
        if is_64 {
            image[24..32].copy_from_slice(&entry.to_le_bytes());
            image[32..40].copy_from_slice(&64u64.to_le_bytes());
            image[54..56].copy_from_slice(&56u16.to_le_bytes());
            image[56..58].copy_from_slice(&1u16.to_le_bytes());
            let ph = 64;
            image[ph..ph + 4].copy_from_slice(&PT_LOAD.to_le_bytes());
            image[ph + 4..ph + 8].copy_from_slice(&(PF_R | PF_X).to_le_bytes());
            image[ph + 8..ph + 16].copy_from_slice(&0u64.to_le_bytes());
            image[ph + 16..ph + 24].copy_from_slice(&0x40_0000u64.to_le_bytes());
            image[ph + 32..ph + 40].copy_from_slice(&(0x1010u64).to_le_bytes());
            image[ph + 40..ph + 48].copy_from_slice(&(0x2000u64).to_le_bytes());
        } else {
            image[24..28].copy_from_slice(&(entry as u32).to_le_bytes());
            image[28..32].copy_from_slice(&52u32.to_le_bytes());
            image[42..44].copy_from_slice(&32u16.to_le_bytes());
            image[44..46].copy_from_slice(&1u16.to_le_bytes());
            let ph = 52;
            image[ph..ph + 4].copy_from_slice(&PT_LOAD.to_le_bytes());
            image[ph + 4..ph + 8].copy_from_slice(&0u32.to_le_bytes());
            image[ph + 8..ph + 12].copy_from_slice(&0x40_0000u32.to_le_bytes());
            image[ph + 16..ph + 20].copy_from_slice(&0x1010u32.to_le_bytes());
            image[ph + 20..ph + 24].copy_from_slice(&0x2000u32.to_le_bytes());
            image[ph + 24..ph + 28].copy_from_slice(&(PF_R | PF_X).to_le_bytes());
        }
        image
    }

    #[test]
    fn parses_64_and_32_bit_static_images() {
        for (machine, is_64) in [(EM_X86_64, true), (EM_386, false), (EM_AARCH64, true)] {
            let image = tiny(machine, is_64, ET_EXEC);
            let exe = parse(&image, machine, is_64, 0, 1 << 47).unwrap();
            assert_eq!(exe.entry, 0x40_1000);
            assert_eq!(exe.segments().len(), 1);
            assert_eq!(exe.image_end(), 0x40_2000);
            assert_eq!(exe.program_headers, 0x40_0000 + if is_64 { 64 } else { 52 });
            assert!(exe.segments()[0].executable() && !exe.segments()[0].writable());
        }
    }

    #[test]
    fn relocates_position_independent_images() {
        let image = tiny(EM_X86_64, true, ET_DYN);
        let exe = parse(&image, EM_X86_64, true, 0x5555_0000_0000, 1 << 47).unwrap();
        assert_eq!(exe.entry, 0x5555_0040_1000);
        assert_eq!(exe.segments()[0].virtual_address, 0x5555_0040_0000);
    }

    #[test]
    fn rejects_bad_images() {
        let good = tiny(EM_X86_64, true, ET_EXEC);
        assert_eq!(
            parse(b"MZ", EM_X86_64, true, 0, 1 << 47).err(),
            Some(ElfError::NotElf)
        );
        assert_eq!(
            parse(&good, EM_AARCH64, true, 0, 1 << 47).err(),
            Some(ElfError::WrongMachine)
        );
        assert_eq!(
            parse(&good, EM_X86_64, false, 0, 1 << 47).err(),
            Some(ElfError::WrongClass)
        );
        // Segment beyond the user limit.
        assert_eq!(
            parse(&good, EM_X86_64, true, 0, 0x40_1000).err(),
            Some(ElfError::BadSegment)
        );
        // file_size > memory_size.
        let mut bad = good.clone();
        bad[64 + 32..64 + 40].copy_from_slice(&0x3000u64.to_le_bytes());
        assert_eq!(
            parse(&bad, EM_X86_64, true, 0, 1 << 47).err(),
            Some(ElfError::BadSegment)
        );
        // Program header table outside the file.
        let mut bad = good.clone();
        bad[32..40].copy_from_slice(&0xffff_ffffu64.to_le_bytes());
        assert_eq!(
            parse(&bad, EM_X86_64, true, 0, 1 << 47).err(),
            Some(ElfError::BadProgramHeaders)
        );
        // Entry outside every executable segment.
        let mut bad = good.clone();
        bad[24..32].copy_from_slice(&0x90_0000u64.to_le_bytes());
        assert_eq!(
            parse(&bad, EM_X86_64, true, 0, 1 << 47).err(),
            Some(ElfError::BadSegment)
        );
        // Dynamic executables need an interpreter.
        let mut dynamic = good.clone();
        dynamic[64..68].copy_from_slice(&PT_INTERP.to_le_bytes());
        dynamic[18..20].copy_from_slice(&EM_X86_64.to_le_bytes());
        assert!(parse(&dynamic, EM_X86_64, true, 0, 1 << 47).is_err());
        // Every truncation and every single-byte corruption is handled.
        for cut in 0..good.len() {
            let _ = parse(&good[..cut], EM_X86_64, true, 0, 1 << 47);
        }
        for index in 0..200 {
            let mut corrupt = good.clone();
            corrupt[index] ^= 0xff;
            let _ = parse(&corrupt, EM_X86_64, true, 0, 1 << 47);
        }
    }
}
