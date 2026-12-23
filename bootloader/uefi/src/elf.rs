//! Strict ELF64 validation: nothing is copied until every segment is checked.

pub const MAX_SEGMENTS: usize = 8;
const PAGE: u64 = 4096;

#[derive(Clone, Copy, Default, Debug)]
pub struct Segment {
    pub offset: usize,
    pub file_size: usize,
    pub address: u64,
    pub memory_size: u64,
}

#[derive(Debug)]
pub struct Image {
    pub entry: u64,
    pub segments: [Segment; MAX_SEGMENTS],
    pub count: usize,
    /// Page-aligned physical span covering every segment.
    pub start: u64,
    pub end: u64,
}

fn read(file: &[u8], at: usize, size: usize) -> Result<u64, &'static str> {
    let end = at.checked_add(size).ok_or("ELF offset overflow")?;
    let bytes = file.get(at..end).ok_or("ELF is truncated")?;
    Ok(bytes.iter().rev().fold(0, |v, &b| (v << 8) | u64::from(b)))
}

/// Accepts an ET_EXEC image for `machine` loading inside `allowed` (physical).
pub fn parse(
    file: &[u8],
    machine: u16,
    allowed: core::ops::Range<u64>,
) -> Result<Image, &'static str> {
    if file.get(..6) != Some(&[0x7f, b'E', b'L', b'F', 2, 1][..]) {
        return Err("not a little-endian ELF64 file");
    }
    if read(file, 16, 2)? != 2 || read(file, 18, 2)? != u64::from(machine) {
        return Err("not an executable for this machine");
    }
    let entry = read(file, 24, 8)?;
    let table = usize::try_from(read(file, 32, 8)?).map_err(|_| "ELF offset overflow")?;
    if read(file, 54, 2)? != 56 {
        return Err("unexpected program header size");
    }
    let mut image = Image {
        entry,
        segments: [Segment::default(); MAX_SEGMENTS],
        count: 0,
        start: u64::MAX,
        end: 0,
    };
    let mut entry_is_loaded = false;
    for index in 0..read(file, 56, 2)? as usize {
        let at = table.checked_add(index * 56).ok_or("ELF offset overflow")?;
        if read(file, at, 4)? != 1 {
            continue; // not PT_LOAD
        }
        let offset = read(file, at + 8, 8)?;
        let address = read(file, at + 24, 8)?;
        let file_size = read(file, at + 32, 8)?;
        let memory_size = read(file, at + 40, 8)?;
        if memory_size == 0 {
            continue;
        }
        let file_end = offset
            .checked_add(file_size)
            .ok_or("segment file range overflow")?;
        let end = address
            .checked_add(memory_size)
            .ok_or("segment address overflow")?;
        if file_size > memory_size || file_end > file.len() as u64 {
            return Err("segment exceeds the file");
        }
        if address < allowed.start || end > allowed.end {
            return Err("segment outside the allowed address range");
        }
        if image.segments[..image.count]
            .iter()
            .any(|s| address < s.address + s.memory_size && s.address < end)
        {
            return Err("segments overlap");
        }
        if image.count == MAX_SEGMENTS {
            return Err("too many segments");
        }
        image.segments[image.count] = Segment {
            offset: offset as usize,
            file_size: file_size as usize,
            address,
            memory_size,
        };
        image.count += 1;
        image.start = image.start.min(address & !(PAGE - 1));
        image.end = image.end.max(end.next_multiple_of(PAGE));
        entry_is_loaded |= (address..end).contains(&entry);
    }
    if !entry_is_loaded {
        return Err("entry point is not inside a loaded segment");
    }
    Ok(image)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn elf(segments: &[(u64, u64)]) -> [u8; 512] {
        let mut file = [0u8; 512];
        file[..6].copy_from_slice(&[0x7f, b'E', b'L', b'F', 2, 1]);
        file[16] = 2;
        file[18] = 62;
        file[24..32].copy_from_slice(&0x10_0000u64.to_le_bytes());
        file[32] = 64;
        file[54] = 56;
        file[56] = segments.len() as u8;
        for (i, &(address, size)) in segments.iter().enumerate() {
            let at = 64 + i * 56;
            file[at] = 1;
            file[at + 24..at + 32].copy_from_slice(&address.to_le_bytes());
            file[at + 40..at + 48].copy_from_slice(&size.to_le_bytes());
        }
        file
    }

    #[test]
    fn validates_segments() {
        let ok = |s: &[(u64, u64)]| parse(&elf(s), 62, 0x10_0000..0x4000_0000).is_ok();
        assert!(ok(&[(0x10_0000, 0x2000), (0x10_2000, 0x1000)]));
        assert!(!ok(&[(0x10_0000, 0x2000), (0x10_1000, 0x1000)])); // overlap
        assert!(!ok(&[(0x10_0000, u64::MAX)])); // overflow
        assert!(!ok(&[(0x1000, 0x100)])); // below the range
        assert!(!ok(&[(0x20_0000, 0x100)])); // entry not loaded
        assert!(parse(&elf(&[(0x10_0000, 1)])[..80], 62, 0..u64::MAX).is_err()); // truncated
    }
}
