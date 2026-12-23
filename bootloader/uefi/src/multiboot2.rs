//! Builds the Multiboot2 information structure the x86-64 kernel already reads.

pub const BOOTLOADER_MAGIC: u32 = 0x36d7_6289;

#[derive(Clone, Copy)]
pub struct Framebuffer {
    pub address: u64,
    pub pitch: u32,
    pub width: u32,
    pub height: u32,
    /// Red is in the low byte (RGBx) instead of blue (BGRx).
    pub rgb: bool,
}

pub struct Builder<'a> {
    buffer: &'a mut [u8],
    used: usize,
}

impl<'a> Builder<'a> {
    pub fn new(buffer: &'a mut [u8]) -> Self {
        buffer.fill(0);
        Self { buffer, used: 8 }
    }

    /// Appends one tag made of `parts`, padded to 8 bytes.
    pub fn tag(&mut self, kind: u32, parts: &[&[u8]]) -> Result<(), &'static str> {
        let size = 8 + parts.iter().map(|p| p.len()).sum::<usize>();
        // Room for this tag and the 8-byte end tag.
        if self.used + size.next_multiple_of(8) + 8 > self.buffer.len() {
            return Err("boot information buffer is too small");
        }
        let mut at = self.used;
        for part in [&kind.to_le_bytes()[..], &(size as u32).to_le_bytes()]
            .iter()
            .chain(parts)
        {
            self.buffer[at..at + part.len()].copy_from_slice(part);
            at += part.len();
        }
        self.used += size.next_multiple_of(8);
        Ok(())
    }

    pub fn framebuffer(&mut self, fb: Framebuffer) -> Result<(), &'static str> {
        let (red, blue) = if fb.rgb { (0, 16) } else { (16, 0) };
        self.tag(
            8,
            &[
                &fb.address.to_le_bytes(),
                &fb.pitch.to_le_bytes(),
                &fb.width.to_le_bytes(),
                &fb.height.to_le_bytes(),
                // bpp, type 1 (direct RGB), 2 reserved, then position/size per colour
                &[32, 1, 0, 0, red, 8, 8, 8, blue, 8],
            ],
        )
    }

    /// Memory map (tag 6) from `(base, length, Multiboot2 type)`, merging neighbours.
    pub fn memory_map(
        &mut self,
        regions: impl Iterator<Item = (u64, u64, u32)>,
    ) -> Result<(), &'static str> {
        let start = self.used;
        let mut at = start + 16;
        let mut last: Option<(u64, u64, u32)> = None;
        for region in regions.map(Some).chain([None]) {
            if let (Some(l), Some(r)) = (last.as_mut(), region)
                && l.0 + l.1 == r.0
                && l.2 == r.2
            {
                l.1 += r.1;
                continue;
            }
            if let Some((base, length, kind)) = last {
                if at + 24 + 8 > self.buffer.len() {
                    return Err("boot information buffer is too small");
                }
                self.buffer[at..at + 8].copy_from_slice(&base.to_le_bytes());
                self.buffer[at + 8..at + 16].copy_from_slice(&length.to_le_bytes());
                self.buffer[at + 16..at + 20].copy_from_slice(&kind.to_le_bytes());
                at += 24;
            }
            last = region;
        }
        for (i, value) in [6, (at - start) as u32, 24, 0].into_iter().enumerate() {
            self.buffer[start + i * 4..start + i * 4 + 4].copy_from_slice(&value.to_le_bytes());
        }
        self.used = at;
        Ok(())
    }

    pub fn finish(self) {
        let total = self.used + 8;
        self.buffer[self.used + 4] = 8;
        self.buffer[..4].copy_from_slice(&(total as u32).to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_is_aligned_and_merged() {
        let mut buffer = [0u8; 256];
        let mut b = Builder::new(&mut buffer);
        b.tag(2, &[b"x\0"]).unwrap();
        b.memory_map([(0, 4096, 1), (4096, 4096, 1), (8192, 4096, 2)].into_iter())
            .unwrap();
        b.finish();
        assert_eq!(buffer[0], 8 + 16 + 64 + 8);
        assert_eq!((buffer[24], buffer[28]), (6, 64));
        assert_eq!(buffer[24 + 16 + 8 + 1], 0x20); // first region grew to 8 KiB
    }
}
