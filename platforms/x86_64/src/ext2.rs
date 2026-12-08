//! Minimal ext2 reader and in-place file writer over the VirtIO block device.
//!
//! This ext2 stage supports the classic 32-bit block map, linear directory
//! entries, direct through triple-indirect allocation and a conservative feature subset. It refuses
//! unsupported on-disk features rather than interpreting ext4 metadata as ext2.

use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

const SUPERBLOCK_OFFSET: u64 = 1024;
const SUPERBLOCK_SIZE: usize = 1024;
const EXT2_MAGIC: u16 = 0xef53;
const EXT2_FEATURE_INCOMPAT_FILETYPE: u32 = 0x0002;
const EXT2_FEATURE_RO_COMPAT_SUPPORTED: u32 = 0x0003; // sparse_super | large_file
const EXT2_FEATURE_COMPAT_SUPPORTED: u32 = 0;
const EXT2_S_IFMT: u16 = 0xf000;
const EXT2_S_IFDIR: u16 = 0x4000;
const EXT2_S_IFREG: u16 = 0x8000;
const EXT2_S_IFLNK: u16 = 0xa000;
const DIRECT_BLOCKS: usize = 12;
const INODE_BLOCKS_OFFSET: usize = 40;
const DIRECTORY_HEADER_SIZE: usize = 8;

static MOUNTED_EXT2: iron_core::sync::SpinLock<Option<Ext2>> = iron_core::sync::SpinLock::new(None);

pub fn mount_vfs() -> Result<usize, &'static str> {
    let filesystem = Ext2::mount()?;
    let imported = filesystem.import_to_vfs()?;
    *MOUNTED_EXT2.lock() = Some(filesystem);
    Ok(imported)
}

pub fn sync_mounted_vfs() -> Result<usize, &'static str> {
    let guard = MOUNTED_EXT2.lock();
    let filesystem = guard.as_ref().ok_or("ext2 is not mounted")?;
    filesystem.sync_vfs_files()
}

pub fn unmount_vfs() -> Result<(), &'static str> {
    let mut guard = MOUNTED_EXT2.lock();
    let filesystem = guard.as_ref().ok_or("ext2 is not mounted")?;
    filesystem.flush()?;
    *guard = None;
    Ok(())
}

fn u16_at(bytes: &[u8], offset: usize) -> Result<u16, &'static str> {
    let raw = bytes
        .get(offset..offset + 2)
        .ok_or("ext2 field outside buffer")?;
    Ok(u16::from_le_bytes([raw[0], raw[1]]))
}

fn put_u16(bytes: &mut [u8], offset: usize, value: u16) -> Result<(), &'static str> {
    let target = bytes
        .get_mut(offset..offset + 2)
        .ok_or("ext2 field outside buffer")?;
    target.copy_from_slice(&value.to_le_bytes());
    Ok(())
}

fn put_u32(bytes: &mut [u8], offset: usize, value: u32) -> Result<(), &'static str> {
    let target = bytes
        .get_mut(offset..offset + 4)
        .ok_or("ext2 field outside buffer")?;
    target.copy_from_slice(&value.to_le_bytes());
    Ok(())
}

fn u32_at(bytes: &[u8], offset: usize) -> Result<u32, &'static str> {
    let raw = bytes
        .get(offset..offset + 4)
        .ok_or("ext2 field outside buffer")?;
    Ok(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
}

#[derive(Clone, Debug)]
struct Inode {
    number: u32,
    mode: u16,
    size: u64,
    blocks: [u32; 15],
    raw: Vec<u8>,
}

pub struct Ext2 {
    block_size: usize,
    inode_size: usize,
    blocks_count: u32,
    inodes_count: u32,
    blocks_per_group: u32,
    inodes_per_group: u32,
    first_data_block: u32,
    first_inode: u32,
    groups_count: u32,
    has_file_type: bool,
}

impl Ext2 {
    pub fn mount() -> Result<Self, &'static str> {
        let mut superblock = [0u8; SUPERBLOCK_SIZE];
        crate::block_cache::read(SUPERBLOCK_OFFSET, &mut superblock)?;
        if u16_at(&superblock, 56)? != EXT2_MAGIC {
            return Err("ext2 superblock magic mismatch");
        }
        let log_block_size = u32_at(&superblock, 24)?;
        if log_block_size > 2 {
            return Err("ext2 block size is not 1, 2 or 4 KiB");
        }
        let block_size = 1024usize
            .checked_shl(log_block_size)
            .ok_or("ext2 block size overflow")?;
        let blocks_count = u32_at(&superblock, 4)?;
        let inodes_count = u32_at(&superblock, 0)?;
        let first_data_block = u32_at(&superblock, 20)?;
        let blocks_per_group = u32_at(&superblock, 32)?;
        let inodes_per_group = u32_at(&superblock, 40)?;
        let revision = u32_at(&superblock, 76)?;
        let inode_size = if revision == 0 {
            128
        } else {
            u16_at(&superblock, 88)? as usize
        };
        let feature_compat = u32_at(&superblock, 92)?;
        let feature_incompat = u32_at(&superblock, 96)?;
        let feature_ro_compat = u32_at(&superblock, 100)?;

        if blocks_count == 0 || inodes_count < 2 || blocks_per_group == 0 || inodes_per_group == 0 {
            return Err("ext2 superblock contains zero geometry");
        }
        if !(128..=block_size).contains(&inode_size) || block_size % inode_size != 0 {
            return Err("ext2 inode size is invalid");
        }
        if feature_compat & !EXT2_FEATURE_COMPAT_SUPPORTED != 0
            || feature_incompat & !EXT2_FEATURE_INCOMPAT_FILETYPE != 0
            || feature_ro_compat & !EXT2_FEATURE_RO_COMPAT_SUPPORTED != 0
        {
            return Err("ext2 image enables unsupported filesystem features");
        }
        let groups_by_blocks = blocks_count
            .saturating_sub(first_data_block)
            .div_ceil(blocks_per_group);
        let groups_by_inodes = inodes_count.div_ceil(inodes_per_group);
        if groups_by_blocks == 0 || groups_by_inodes == 0 || groups_by_blocks != groups_by_inodes {
            return Err("ext2 block and inode group counts disagree");
        }
        let groups_count = groups_by_blocks;
        let volume_bytes = (blocks_count as u64)
            .checked_mul(block_size as u64)
            .ok_or("ext2 volume size overflow")?;
        let (device_sectors, _, _) = crate::virtio_blk::info().ok_or("no VirtIO block device")?;
        if volume_bytes > device_sectors.saturating_mul(512) {
            return Err("ext2 volume exceeds block device capacity");
        }
        Ok(Self {
            block_size,
            inode_size,
            blocks_count,
            inodes_count,
            blocks_per_group,
            inodes_per_group,
            first_data_block,
            first_inode: if revision == 0 {
                11
            } else {
                u32_at(&superblock, 84)?
            },
            groups_count,
            has_file_type: feature_incompat & EXT2_FEATURE_INCOMPAT_FILETYPE != 0,
        })
    }

    fn read_block(&self, block: u32) -> Result<Vec<u8>, &'static str> {
        if block == 0 || block >= self.blocks_count {
            return Err("ext2 block number is invalid");
        }
        let offset = (block as u64)
            .checked_mul(self.block_size as u64)
            .ok_or("ext2 block offset overflow")?;
        let mut data = vec![0u8; self.block_size];
        crate::block_cache::read(offset, &mut data)?;
        Ok(data)
    }

    fn write_block(&self, block: u32, data: &[u8]) -> Result<(), &'static str> {
        if block == 0 || block >= self.blocks_count || data.len() != self.block_size {
            return Err("ext2 block write is invalid");
        }
        let offset = (block as u64)
            .checked_mul(self.block_size as u64)
            .ok_or("ext2 block offset overflow")?;
        crate::block_cache::write(offset, data)
    }

    fn read_inode(&self, number: u32) -> Result<Inode, &'static str> {
        if number == 0 || number > self.inodes_count {
            return Err("ext2 inode number is invalid");
        }
        let zero_based = number - 1;
        let group = zero_based / self.inodes_per_group;
        let index = zero_based % self.inodes_per_group;
        if group >= self.groups_count {
            return Err("ext2 inode group is invalid");
        }
        let descriptor_table = if self.block_size == 1024 {
            2 * self.block_size as u64
        } else {
            self.block_size as u64
        };
        let descriptor_offset = descriptor_table + (group as u64) * 32;
        let mut descriptor = [0u8; 32];
        crate::block_cache::read(descriptor_offset, &mut descriptor)?;
        let inode_table = u32_at(&descriptor, 8)?;
        if inode_table == 0 || inode_table >= self.blocks_count {
            return Err("ext2 inode table block is invalid");
        }
        let inode_offset = (inode_table as u64)
            .checked_mul(self.block_size as u64)
            .and_then(|base| base.checked_add(index as u64 * self.inode_size as u64))
            .ok_or("ext2 inode offset overflow")?;
        let mut raw = vec![0u8; self.inode_size];
        crate::block_cache::read(inode_offset, &mut raw)?;
        let mode = u16_at(&raw, 0)?;
        let size_low = u32_at(&raw, 4)? as u64;
        let size_high = if mode & EXT2_S_IFMT == EXT2_S_IFREG && raw.len() >= 112 {
            u32_at(&raw, 108)? as u64
        } else {
            0
        };
        let mut blocks = [0u32; 15];
        for (index, block) in blocks.iter_mut().enumerate() {
            *block = u32_at(&raw, INODE_BLOCKS_OFFSET + index * 4)?;
        }
        Ok(Inode {
            number,
            mode,
            size: size_low | (size_high << 32),
            blocks,
            raw,
        })
    }

    fn group_descriptor_offset(&self, group: u32) -> Result<u64, &'static str> {
        if group >= self.groups_count {
            return Err("ext2 block group is out of range");
        }
        let table = if self.block_size == 1024 { 2 } else { 1 };
        (table as u64)
            .checked_mul(self.block_size as u64)
            .and_then(|offset| offset.checked_add(group as u64 * 32))
            .ok_or("ext2 group descriptor offset overflow")
    }

    fn read_group_descriptor(&self, group: u32) -> Result<[u8; 32], &'static str> {
        let mut descriptor = [0u8; 32];
        crate::block_cache::read(self.group_descriptor_offset(group)?, &mut descriptor)?;
        Ok(descriptor)
    }

    fn write_group_descriptor(
        &self,
        group: u32,
        descriptor: &[u8; 32],
    ) -> Result<(), &'static str> {
        crate::block_cache::write(self.group_descriptor_offset(group)?, descriptor)
    }

    fn adjust_super_counter(&self, offset: usize, delta: i32) -> Result<(), &'static str> {
        let mut raw = [0u8; 4];
        let position = SUPERBLOCK_OFFSET + offset as u64;
        crate::block_cache::read(position, &mut raw)?;
        let current = u32::from_le_bytes(raw);
        let updated = if delta < 0 {
            current
                .checked_sub(delta.unsigned_abs())
                .ok_or("ext2 superblock counter underflow")?
        } else {
            current
                .checked_add(delta as u32)
                .ok_or("ext2 superblock counter overflow")?
        };
        crate::block_cache::write(position, &updated.to_le_bytes())
    }

    fn allocate_block(&self) -> Result<u32, &'static str> {
        for group in 0..self.groups_count {
            let mut descriptor = self.read_group_descriptor(group)?;
            if u16_at(&descriptor, 12)? == 0 {
                continue;
            }
            let bitmap_block = u32_at(&descriptor, 0)?;
            let mut bitmap = self.read_block(bitmap_block)?;
            let first = self.first_data_block + group * self.blocks_per_group;
            let count = self
                .blocks_per_group
                .min(self.blocks_count.saturating_sub(first));
            for bit in 0..count as usize {
                let mask = 1u8 << (bit & 7);
                if bitmap[bit >> 3] & mask != 0 {
                    continue;
                }
                let block = first + bit as u32;
                if block == 0 || block >= self.blocks_count {
                    continue;
                }
                bitmap[bit >> 3] |= mask;
                self.write_block(bitmap_block, &bitmap)?;
                let free = u16_at(&descriptor, 12)?;
                if free == 0 {
                    return Err("ext2 group free-block counter underflow");
                }
                put_u16(&mut descriptor, 12, free - 1)?;
                self.write_group_descriptor(group, &descriptor)?;
                self.adjust_super_counter(12, -1)?;
                return Ok(block);
            }
        }
        Err("ext2 volume has no free blocks")
    }

    fn allocate_inode(&self, directory: bool) -> Result<u32, &'static str> {
        for group in 0..self.groups_count {
            let mut descriptor = self.read_group_descriptor(group)?;
            if u16_at(&descriptor, 14)? == 0 {
                continue;
            }
            let bitmap_block = u32_at(&descriptor, 4)?;
            let mut bitmap = self.read_block(bitmap_block)?;
            let first = group * self.inodes_per_group + 1;
            let count = self
                .inodes_per_group
                .min(self.inodes_count.saturating_sub(first - 1));
            for bit in 0..count as usize {
                let number = first + bit as u32;
                if number < self.first_inode {
                    continue;
                }
                let mask = 1u8 << (bit & 7);
                if bitmap[bit >> 3] & mask != 0 {
                    continue;
                }
                bitmap[bit >> 3] |= mask;
                self.write_block(bitmap_block, &bitmap)?;
                let free = u16_at(&descriptor, 14)?;
                if free == 0 {
                    return Err("ext2 group free-inode counter underflow");
                }
                put_u16(&mut descriptor, 14, free - 1)?;
                if directory {
                    let used = u16_at(&descriptor, 16)?;
                    put_u16(&mut descriptor, 16, used.saturating_add(1))?;
                }
                self.write_group_descriptor(group, &descriptor)?;
                self.adjust_super_counter(16, -1)?;
                return Ok(number);
            }
        }
        Err("ext2 volume has no free inodes")
    }

    fn inode_disk_offset(&self, number: u32) -> Result<u64, &'static str> {
        if number == 0 || number > self.inodes_count {
            return Err("ext2 inode number is invalid");
        }
        let zero_based = number - 1;
        let group = zero_based / self.inodes_per_group;
        let index = zero_based % self.inodes_per_group;
        let descriptor = self.read_group_descriptor(group)?;
        let inode_table = u32_at(&descriptor, 8)?;
        if inode_table == 0 || inode_table >= self.blocks_count {
            return Err("ext2 inode table block is invalid");
        }
        (inode_table as u64)
            .checked_mul(self.block_size as u64)
            .and_then(|base| base.checked_add(index as u64 * self.inode_size as u64))
            .ok_or("ext2 inode offset overflow")
    }

    fn write_inode(&self, inode: &Inode) -> Result<(), &'static str> {
        if inode.raw.len() != self.inode_size {
            return Err("ext2 inode image has an invalid size");
        }
        crate::block_cache::write(self.inode_disk_offset(inode.number)?, &inode.raw)
    }

    fn add_inode_sectors(&self, inode: &mut Inode, blocks: u32) -> Result<(), &'static str> {
        let current = u32_at(&inode.raw, 28)?;
        let sectors = blocks
            .checked_mul((self.block_size / 512) as u32)
            .and_then(|amount| current.checked_add(amount))
            .ok_or("ext2 inode block count overflow")?;
        put_u32(&mut inode.raw, 28, sectors)
    }

    fn allocate_data_block(&self, inode: &mut Inode, logical: usize) -> Result<u32, &'static str> {
        if logical < DIRECT_BLOCKS {
            if inode.blocks[logical] != 0 {
                return Ok(inode.blocks[logical]);
            }
            let block = self.allocate_block()?;
            inode.blocks[logical] = block;
            put_u32(&mut inode.raw, INODE_BLOCKS_OFFSET + logical * 4, block)?;
            self.add_inode_sectors(inode, 1)?;
            return Ok(block);
        }

        let per_block = self.block_size / 4;
        let mut index = logical - DIRECT_BLOCKS;
        let (root_slot, indices): (usize, Vec<usize>) = if index < per_block {
            (12, vec![index])
        } else {
            index -= per_block;
            let double_capacity = per_block * per_block;
            if index < double_capacity {
                (13, vec![index / per_block, index % per_block])
            } else {
                index -= double_capacity;
                let triple_capacity = double_capacity * per_block;
                if index >= triple_capacity {
                    return Err("ext2 logical block exceeds triple indirect capacity");
                }
                (
                    14,
                    vec![
                        index / double_capacity,
                        (index / per_block) % per_block,
                        index % per_block,
                    ],
                )
            }
        };
        let mut pointer_block = inode.blocks[root_slot];
        if pointer_block == 0 {
            pointer_block = self.allocate_block()?;
            self.write_block(pointer_block, &vec![0u8; self.block_size])?;
            inode.blocks[root_slot] = pointer_block;
            put_u32(
                &mut inode.raw,
                INODE_BLOCKS_OFFSET + root_slot * 4,
                pointer_block,
            )?;
            self.add_inode_sectors(inode, 1)?;
        }
        for (depth, entry_index) in indices.iter().copied().enumerate() {
            let mut table = self.read_block(pointer_block)?;
            let child = u32_at(&table, entry_index * 4)?;
            let last = depth + 1 == indices.len();
            if last {
                if child != 0 {
                    return Ok(child);
                }
                let block = self.allocate_block()?;
                put_u32(&mut table, entry_index * 4, block)?;
                self.write_block(pointer_block, &table)?;
                self.add_inode_sectors(inode, 1)?;
                return Ok(block);
            }
            if child == 0 {
                let allocated = self.allocate_block()?;
                self.write_block(allocated, &vec![0u8; self.block_size])?;
                put_u32(&mut table, entry_index * 4, allocated)?;
                self.write_block(pointer_block, &table)?;
                self.add_inode_sectors(inode, 1)?;
                pointer_block = allocated;
            } else {
                if child >= self.blocks_count {
                    return Err("ext2 indirect pointer exceeds volume size");
                }
                pointer_block = child;
            }
        }
        Err("ext2 indirect block allocation failed")
    }

    fn write_inode_data(&self, inode: &mut Inode, data: &[u8]) -> Result<(), &'static str> {
        let mut written = 0usize;
        while written < data.len() {
            let logical = written / self.block_size;
            let within = written % self.block_size;
            let count = (self.block_size - within).min(data.len() - written);
            let existing = self.existing_data_block(inode, logical)?;
            let block_number = self.allocate_data_block(inode, logical)?;
            let mut block = match existing {
                Some(_) => self.read_block(block_number)?,
                None => vec![0u8; self.block_size],
            };
            block[within..within + count].copy_from_slice(&data[written..written + count]);
            self.write_block(block_number, &block)?;
            written += count;
        }
        inode.size = data.len() as u64;
        put_u32(&mut inode.raw, 4, data.len() as u32)?;
        if inode.raw.len() >= 112 && inode.mode & EXT2_S_IFMT == EXT2_S_IFREG {
            put_u32(&mut inode.raw, 108, (data.len() as u64 >> 32) as u32)?;
        }
        Ok(())
    }

    fn append_directory_entry(
        &self,
        directory: &mut Inode,
        number: u32,
        name: &str,
        file_type: u8,
    ) -> Result<(), &'static str> {
        if name.is_empty() || name.len() > 255 || name.contains('/') {
            return Err("ext2 directory entry name is invalid");
        }
        let required = (DIRECTORY_HEADER_SIZE + name.len() + 3) & !3;
        let block_count = directory.size.div_ceil(self.block_size as u64) as usize;
        for logical in 0..block_count {
            let block_number = self.block_for_inode(directory, logical)?;
            let mut block = self.read_block(block_number)?;
            let mut offset = 0usize;
            while offset < self.block_size {
                let record_length = u16_at(&block, offset + 4)? as usize;
                let name_length = if self.has_file_type {
                    block[offset + 6] as usize
                } else {
                    u16_at(&block, offset + 6)? as usize
                };
                if record_length < DIRECTORY_HEADER_SIZE || offset + record_length > self.block_size
                {
                    return Err("ext2 directory entry has invalid record length");
                }
                let ideal = (DIRECTORY_HEADER_SIZE + name_length + 3) & !3;
                let slack = record_length.saturating_sub(ideal);
                if slack >= required {
                    put_u16(&mut block, offset + 4, ideal as u16)?;
                    let at = offset + ideal;
                    put_u32(&mut block, at, number)?;
                    put_u16(&mut block, at + 4, (record_length - ideal) as u16)?;
                    if self.has_file_type {
                        block[at + 6] = name.len() as u8;
                        block[at + 7] = file_type;
                    } else {
                        put_u16(&mut block, at + 6, name.len() as u16)?;
                    }
                    block[at + DIRECTORY_HEADER_SIZE..at + DIRECTORY_HEADER_SIZE + name.len()]
                        .copy_from_slice(name.as_bytes());
                    self.write_block(block_number, &block)?;
                    return Ok(());
                }
                offset += record_length;
            }
        }

        let block_number = self.allocate_data_block(directory, block_count)?;
        let mut block = vec![0u8; self.block_size];
        put_u32(&mut block, 0, number)?;
        put_u16(&mut block, 4, self.block_size as u16)?;
        if self.has_file_type {
            block[6] = name.len() as u8;
            block[7] = file_type;
        } else {
            put_u16(&mut block, 6, name.len() as u16)?;
        }
        block[DIRECTORY_HEADER_SIZE..DIRECTORY_HEADER_SIZE + name.len()]
            .copy_from_slice(name.as_bytes());
        self.write_block(block_number, &block)?;
        directory.size = directory.size.saturating_add(self.block_size as u64);
        put_u32(&mut directory.raw, 4, directory.size as u32)?;
        Ok(())
    }

    fn free_block(&self, block: u32) -> Result<(), &'static str> {
        if block < self.first_data_block || block >= self.blocks_count {
            return Err("ext2 free block number is invalid");
        }
        let relative = block - self.first_data_block;
        let group = relative / self.blocks_per_group;
        let bit = (relative % self.blocks_per_group) as usize;
        let mut descriptor = self.read_group_descriptor(group)?;
        let bitmap_block = u32_at(&descriptor, 0)?;
        let mut bitmap = self.read_block(bitmap_block)?;
        let byte = bitmap
            .get_mut(bit >> 3)
            .ok_or("ext2 block bitmap is too small")?;
        let mask = 1u8 << (bit & 7);
        if *byte & mask == 0 {
            return Err("ext2 block is already free");
        }
        *byte &= !mask;
        self.write_block(bitmap_block, &bitmap)?;
        let free = u16_at(&descriptor, 12)?
            .checked_add(1)
            .ok_or("ext2 group free-block counter overflow")?;
        put_u16(&mut descriptor, 12, free)?;
        self.write_group_descriptor(group, &descriptor)?;
        self.adjust_super_counter(12, 1)
    }

    fn free_inode(&self, number: u32, directory: bool) -> Result<(), &'static str> {
        if number < self.first_inode || number == 0 || number > self.inodes_count {
            return Err("ext2 free inode number is invalid or reserved");
        }
        let zero_based = number - 1;
        let group = zero_based / self.inodes_per_group;
        let bit = (zero_based % self.inodes_per_group) as usize;
        let mut descriptor = self.read_group_descriptor(group)?;
        let bitmap_block = u32_at(&descriptor, 4)?;
        let mut bitmap = self.read_block(bitmap_block)?;
        let byte = bitmap
            .get_mut(bit >> 3)
            .ok_or("ext2 inode bitmap is too small")?;
        let mask = 1u8 << (bit & 7);
        if *byte & mask == 0 {
            return Err("ext2 inode is already free");
        }
        *byte &= !mask;
        self.write_block(bitmap_block, &bitmap)?;
        let free = u16_at(&descriptor, 14)?
            .checked_add(1)
            .ok_or("ext2 group free-inode counter overflow")?;
        put_u16(&mut descriptor, 14, free)?;
        if directory {
            let used = u16_at(&descriptor, 16)?
                .checked_sub(1)
                .ok_or("ext2 used-directory counter underflow")?;
            put_u16(&mut descriptor, 16, used)?;
        }
        self.write_group_descriptor(group, &descriptor)?;
        self.adjust_super_counter(16, 1)
    }

    fn free_indirect_tree(&self, block: u32, depth: usize) -> Result<(), &'static str> {
        if block == 0 {
            return Ok(());
        }
        if depth == 0 || depth > 3 {
            return Err("ext2 indirect tree depth is invalid");
        }
        let table = self.read_block(block)?;
        let entries = self.block_size / 4;
        for index in 0..entries {
            let child = u32_at(&table, index * 4)?;
            if child == 0 {
                continue;
            }
            if depth == 1 {
                self.free_block(child)?;
            } else {
                self.free_indirect_tree(child, depth - 1)?;
            }
        }
        self.free_block(block)
    }

    fn free_inode_blocks(&self, inode: &mut Inode) -> Result<(), &'static str> {
        // Fast symlinks store their target inline in i_block (60 bytes), not
        // as block pointers. Their i_blocks field is zero.
        let fast_symlink = inode.mode & EXT2_S_IFMT == EXT2_S_IFLNK && u32_at(&inode.raw, 28)? == 0;
        if fast_symlink {
            inode.raw[INODE_BLOCKS_OFFSET..INODE_BLOCKS_OFFSET + 60].fill(0);
            inode.blocks = [0; 15];
        } else {
            for slot in 0..DIRECT_BLOCKS {
                let block = inode.blocks[slot];
                if block != 0 {
                    self.free_block(block)?;
                    inode.blocks[slot] = 0;
                    put_u32(&mut inode.raw, INODE_BLOCKS_OFFSET + slot * 4, 0)?;
                }
            }
            for (slot, depth) in [(12usize, 1usize), (13, 2), (14, 3)] {
                let block = inode.blocks[slot];
                if block != 0 {
                    self.free_indirect_tree(block, depth)?;
                    inode.blocks[slot] = 0;
                    put_u32(&mut inode.raw, INODE_BLOCKS_OFFSET + slot * 4, 0)?;
                }
            }
        }
        put_u32(&mut inode.raw, 28, 0)?;
        inode.size = 0;
        put_u32(&mut inode.raw, 4, 0)?;
        if inode.raw.len() >= 112 && inode.mode & EXT2_S_IFMT == EXT2_S_IFREG {
            put_u32(&mut inode.raw, 108, 0)?;
        }
        Ok(())
    }

    fn lookup_parent<'a>(&self, path: &'a str) -> Result<(Inode, &'a str), &'static str> {
        let trimmed = path.trim_matches('/');
        if trimmed.is_empty() || trimmed.len() > 1024 {
            return Err("ext2 path is invalid");
        }
        let (parent_path, name) = match trimmed.rsplit_once('/') {
            Some((parent, name)) => (parent, name),
            None => ("", trimmed),
        };
        if name.is_empty() || name == "." || name == ".." || name.len() > 255 {
            return Err("ext2 final path component is invalid");
        }
        let parent = if parent_path.is_empty() {
            self.read_inode(2)?
        } else {
            self.lookup(parent_path)?
        };
        if parent.mode & EXT2_S_IFMT != EXT2_S_IFDIR {
            return Err("ext2 parent is not a directory");
        }
        Ok((parent, name))
    }

    fn remove_directory_entry(
        &self,
        directory: &Inode,
        name: &str,
        expected: u32,
    ) -> Result<(), &'static str> {
        let block_count = directory.size.div_ceil(self.block_size as u64) as usize;
        for logical in 0..block_count {
            let block_number = self.block_for_inode(directory, logical)?;
            let mut block = self.read_block(block_number)?;
            let mut offset = 0usize;
            let mut previous: Option<(usize, usize)> = None;
            while offset < self.block_size {
                let record_length = u16_at(&block, offset + 4)? as usize;
                if record_length < DIRECTORY_HEADER_SIZE
                    || record_length & 3 != 0
                    || offset + record_length > self.block_size
                {
                    return Err("ext2 directory entry has invalid record length");
                }
                let inode_number = u32_at(&block, offset)?;
                let name_length = if self.has_file_type {
                    block[offset + 6] as usize
                } else {
                    u16_at(&block, offset + 6)? as usize
                };
                if name_length > record_length - DIRECTORY_HEADER_SIZE {
                    return Err("ext2 directory entry name exceeds record");
                }
                let entry_name = &block
                    [offset + DIRECTORY_HEADER_SIZE..offset + DIRECTORY_HEADER_SIZE + name_length];
                if inode_number == expected && entry_name == name.as_bytes() {
                    if let Some((previous_offset, previous_length)) = previous {
                        let combined = previous_length
                            .checked_add(record_length)
                            .filter(|length| *length <= self.block_size)
                            .ok_or("ext2 merged directory record is too large")?;
                        put_u16(&mut block, previous_offset + 4, combined as u16)?;
                    } else {
                        put_u32(&mut block, offset, 0)?;
                    }
                    self.write_block(block_number, &block)?;
                    return Ok(());
                }
                previous = Some((offset, record_length));
                offset += record_length;
            }
        }
        Err("ext2 directory entry to remove was not found")
    }

    /// Removes a regular file, symlink or empty directory and reclaims its
    /// data, indirect blocks, inode bitmap entry and group/superblock counters.
    pub fn remove_path(&self, path: &str) -> Result<(), &'static str> {
        let (mut parent, name) = self.lookup_parent(path)?;
        let number = self.find_in_directory(&parent, name)?;
        if number == 2 {
            return Err("ext2 root directory cannot be removed");
        }
        let mut inode = self.read_inode(number)?;
        let kind = inode.mode & EXT2_S_IFMT;
        let directory = kind == EXT2_S_IFDIR;
        if !directory && kind != EXT2_S_IFREG && kind != EXT2_S_IFLNK {
            return Err("ext2 cannot remove this inode type");
        }
        if directory && !self.directory_entries(&inode)?.is_empty() {
            return Err("ext2 directory is not empty");
        }

        self.remove_directory_entry(&parent, name, number)?;
        if directory {
            let parent_links = u16_at(&parent.raw, 26)?
                .checked_sub(1)
                .ok_or("ext2 parent link count underflow")?;
            put_u16(&mut parent.raw, 26, parent_links)?;
            self.free_inode_blocks(&mut inode)?;
            inode.raw.fill(0);
            inode.mode = 0;
            inode.size = 0;
            inode.blocks = [0; 15];
            self.write_inode(&parent)?;
            self.write_inode(&inode)?;
            self.free_inode(number, true)?;
        } else {
            let links = u16_at(&inode.raw, 26)?
                .checked_sub(1)
                .ok_or("ext2 inode link count underflow")?;
            put_u16(&mut inode.raw, 26, links)?;
            if links == 0 {
                self.free_inode_blocks(&mut inode)?;
                inode.raw.fill(0);
                inode.mode = 0;
                inode.size = 0;
                inode.blocks = [0; 15];
                self.write_inode(&inode)?;
                self.free_inode(number, false)?;
            } else {
                self.write_inode(&inode)?;
            }
        }
        Ok(())
    }

    fn read_symlink_target(&self, inode: &Inode) -> Result<String, &'static str> {
        if inode.mode & EXT2_S_IFMT != EXT2_S_IFLNK {
            return Err("ext2 inode is not a symbolic link");
        }
        let size = usize::try_from(inode.size).map_err(|_| "ext2 symlink target is too long")?;
        if size == 0 || size > 1024 {
            return Err("ext2 symlink target length is invalid");
        }
        let sectors = u32_at(&inode.raw, 28)?;
        let bytes = if sectors == 0 && size <= 60 {
            inode
                .raw
                .get(40..40 + size)
                .ok_or("ext2 fast symlink is truncated")?
                .to_vec()
        } else {
            self.read_inode_bytes(inode)?
        };
        core::str::from_utf8(&bytes).map_err(|_| "ext2 symlink target is not UTF-8")?;
        String::from_utf8(bytes).map_err(|_| "ext2 symlink target is not UTF-8")
    }

    pub fn create_symlink(&self, path: &str, target: &str) -> Result<u32, &'static str> {
        if target.is_empty() || target.len() > 1024 {
            return Err("ext2 symlink target length is invalid");
        }
        let (mut parent, name) = self.lookup_parent(path)?;
        if self.find_in_directory(&parent, name).is_ok() {
            return Err("ext2 symlink path already exists");
        }
        let number = self.allocate_inode(false)?;
        let mut raw = vec![0u8; self.inode_size];
        put_u16(&mut raw, 0, EXT2_S_IFLNK | 0o777)?;
        put_u16(&mut raw, 26, 1)?;
        put_u32(&mut raw, 4, target.len() as u32)?;
        let mut inode = Inode {
            number,
            mode: EXT2_S_IFLNK | 0o777,
            size: target.len() as u64,
            blocks: [0; 15],
            raw,
        };
        if target.len() <= 60 {
            inode.raw[40..40 + target.len()].copy_from_slice(target.as_bytes());
        } else {
            self.write_inode_data(&mut inode, target.as_bytes())?;
        }
        self.write_inode(&inode)?;
        self.append_directory_entry(&mut parent, number, name, 7)?;
        self.write_inode(&parent)?;
        Ok(number)
    }

    fn replace_symlink(&self, path: &str, target: &str) -> Result<(), &'static str> {
        if target.is_empty() || target.len() > 1024 {
            return Err("ext2 symlink target length is invalid");
        }
        let mut inode = self.lookup(path)?;
        if inode.mode & EXT2_S_IFMT != EXT2_S_IFLNK {
            return Err("ext2 path is not a symbolic link");
        }
        self.free_inode_blocks(&mut inode)?;
        inode.size = target.len() as u64;
        put_u32(&mut inode.raw, 4, target.len() as u32)?;
        if target.len() <= 60 {
            inode.raw[40..100].fill(0);
            inode.raw[40..40 + target.len()].copy_from_slice(target.as_bytes());
        } else {
            self.write_inode_data(&mut inode, target.as_bytes())?;
        }
        self.write_inode(&inode)
    }

    pub fn create_directory(&self, path: &str, permissions: u16) -> Result<u32, &'static str> {
        let trimmed = path.trim_matches('/');
        if trimmed.is_empty() || trimmed.len() > 1024 {
            return Err("ext2 mkdir path is invalid");
        }
        let (parent_path, name) = match trimmed.rsplit_once('/') {
            Some((parent, name)) => (parent, name),
            None => ("", trimmed),
        };
        if name.is_empty() || name == "." || name == ".." || name.len() > 255 {
            return Err("ext2 mkdir name is invalid");
        }
        let mut parent = if parent_path.is_empty() {
            self.read_inode(2)?
        } else {
            self.lookup(parent_path)?
        };
        if self.find_in_directory(&parent, name).is_ok() {
            return Err("ext2 directory already exists");
        }
        if parent.mode & EXT2_S_IFMT != EXT2_S_IFDIR {
            return Err("ext2 parent is not a directory");
        }
        let number = self.allocate_inode(true)?;
        let mode = EXT2_S_IFDIR | (permissions & 0o777);
        let mut raw = vec![0u8; self.inode_size];
        put_u16(&mut raw, 0, mode)?;
        put_u16(&mut raw, 26, 2)?;
        put_u32(&mut raw, 4, self.block_size as u32)?;
        let mut inode = Inode {
            number,
            mode,
            size: self.block_size as u64,
            blocks: [0; 15],
            raw,
        };
        let data_block = self.allocate_data_block(&mut inode, 0)?;
        let mut block = vec![0u8; self.block_size];
        // '.' points to this inode; '..' points to the parent directory.
        put_u32(&mut block, 0, number)?;
        put_u16(&mut block, 4, 12)?;
        if self.has_file_type {
            block[6] = 1;
            block[7] = 2;
        } else {
            put_u16(&mut block, 6, 1)?;
        }
        block[8] = b'.';
        put_u32(&mut block, 12, parent.number)?;
        put_u16(&mut block, 16, (self.block_size - 12) as u16)?;
        if self.has_file_type {
            block[18] = 2;
            block[19] = 2;
        } else {
            put_u16(&mut block, 18, 2)?;
        }
        block[20..22].copy_from_slice(b"..");
        self.write_block(data_block, &block)?;
        self.write_inode(&inode)?;

        let links = u16_at(&parent.raw, 26)?
            .checked_add(1)
            .ok_or("ext2 parent link count overflow")?;
        put_u16(&mut parent.raw, 26, links)?;
        self.append_directory_entry(&mut parent, number, name, 2)?;
        self.write_inode(&parent)?;
        Ok(number)
    }

    pub fn create_file(
        &self,
        path: &str,
        permissions: u16,
        data: &[u8],
    ) -> Result<u32, &'static str> {
        let trimmed = path.trim_matches('/');
        if trimmed.is_empty() || trimmed.len() > 1024 {
            return Err("ext2 create path is invalid");
        }
        let (parent_path, name) = match trimmed.rsplit_once('/') {
            Some((parent, name)) => (parent, name),
            None => ("", trimmed),
        };
        if name.is_empty() || name == "." || name == ".." || name.len() > 255 {
            return Err("ext2 create name is invalid");
        }
        let mut parent = if parent_path.is_empty() {
            self.read_inode(2)?
        } else {
            self.lookup(parent_path)?
        };
        if self.find_in_directory(&parent, name).is_ok() {
            return Err("ext2 path already exists");
        }
        if parent.mode & EXT2_S_IFMT != EXT2_S_IFDIR {
            return Err("ext2 parent is not a directory");
        }
        let number = self.allocate_inode(false)?;
        let mut raw = vec![0u8; self.inode_size];
        put_u16(&mut raw, 0, EXT2_S_IFREG | (permissions & 0o777))?;
        put_u16(&mut raw, 24, 0)?;
        put_u16(&mut raw, 26, 1)?;
        let mut inode = Inode {
            number,
            mode: EXT2_S_IFREG | (permissions & 0o777),
            size: 0,
            blocks: [0; 15],
            raw,
        };
        self.write_inode_data(&mut inode, data)?;
        self.write_inode(&inode)?;
        self.append_directory_entry(&mut parent, number, name, 1)?;
        self.write_inode(&parent)?;
        Ok(number)
    }

    fn existing_data_block(
        &self,
        inode: &Inode,
        logical: usize,
    ) -> Result<Option<u32>, &'static str> {
        if logical < DIRECT_BLOCKS {
            let block = inode.blocks[logical];
            if block == 0 {
                return Ok(None);
            }
            if block >= self.blocks_count {
                return Err("ext2 file references an invalid direct block");
            }
            return Ok(Some(block));
        }
        let per_block = self.block_size / 4;
        let mut index = logical - DIRECT_BLOCKS;
        let (root_slot, indices): (usize, Vec<usize>) = if index < per_block {
            (12, vec![index])
        } else {
            index -= per_block;
            let double_capacity = per_block * per_block;
            if index < double_capacity {
                (13, vec![index / per_block, index % per_block])
            } else {
                index -= double_capacity;
                let triple_capacity = double_capacity * per_block;
                if index >= triple_capacity {
                    return Err("ext2 logical block exceeds triple indirect capacity");
                }
                (
                    14,
                    vec![
                        index / double_capacity,
                        (index / per_block) % per_block,
                        index % per_block,
                    ],
                )
            }
        };
        let mut pointer_block = inode.blocks[root_slot];
        if pointer_block == 0 {
            return Ok(None);
        }
        if pointer_block >= self.blocks_count {
            return Err("ext2 indirect block pointer is out of range");
        }
        for (depth, entry_index) in indices.iter().copied().enumerate() {
            let table = self.read_block(pointer_block)?;
            let child = u32_at(&table, entry_index * 4)?;
            if child == 0 {
                return Ok(None);
            }
            if child >= self.blocks_count {
                return Err("ext2 indirect data pointer is out of range");
            }
            if depth + 1 == indices.len() {
                return Ok(Some(child));
            }
            pointer_block = child;
        }
        Err("ext2 indirect block lookup failed")
    }

    fn block_for_inode(&self, inode: &Inode, logical: usize) -> Result<u32, &'static str> {
        self.existing_data_block(inode, logical)?
            .ok_or("ext2 file contains a hole")
    }

    fn find_in_directory(&self, directory: &Inode, name: &str) -> Result<u32, &'static str> {
        if directory.mode & EXT2_S_IFMT != EXT2_S_IFDIR {
            return Err("ext2 path component is not a directory");
        }
        let block_count = directory.size.div_ceil(self.block_size as u64) as usize;
        for logical in 0..block_count {
            let block = self.block_for_inode(directory, logical)?;
            let data = self.read_block(block)?;
            let mut offset = 0usize;
            while offset < data.len() {
                if data.len() - offset < DIRECTORY_HEADER_SIZE {
                    return Err("ext2 directory entry header is truncated");
                }
                let ino = u32_at(&data, offset)?;
                let record_length = u16_at(&data, offset + 4)? as usize;
                let name_length = if self.has_file_type {
                    data[offset + 6] as usize
                } else {
                    u16_at(&data, offset + 6)? as usize
                };
                if record_length < DIRECTORY_HEADER_SIZE
                    || record_length & 3 != 0
                    || offset + record_length > data.len()
                    || name_length > record_length - DIRECTORY_HEADER_SIZE
                {
                    return Err("ext2 directory entry has invalid lengths");
                }
                let entry_name = &data
                    [offset + DIRECTORY_HEADER_SIZE..offset + DIRECTORY_HEADER_SIZE + name_length];
                if ino != 0 && entry_name == name.as_bytes() {
                    if ino > self.inodes_count {
                        return Err("ext2 directory entry inode is out of range");
                    }
                    return Ok(ino);
                }
                offset += record_length;
            }
        }
        Err("ext2 path does not exist")
    }

    fn directory_entries(&self, directory: &Inode) -> Result<Vec<(u32, String)>, &'static str> {
        if directory.mode & EXT2_S_IFMT != EXT2_S_IFDIR {
            return Err("ext2 path is not a directory");
        }
        let block_count = directory.size.div_ceil(self.block_size as u64) as usize;
        let mut entries = Vec::new();
        for logical in 0..block_count {
            let block = self.block_for_inode(directory, logical)?;
            let data = self.read_block(block)?;
            let mut offset = 0usize;
            while offset < self.block_size {
                if self.block_size - offset < DIRECTORY_HEADER_SIZE {
                    return Err("ext2 directory entry header is truncated");
                }
                let number = u32_at(&data, offset)?;
                let record_length = u16_at(&data, offset + 4)? as usize;
                let name_length = if self.has_file_type {
                    data[offset + 6] as usize
                } else {
                    u16_at(&data, offset + 6)? as usize
                };
                if record_length < DIRECTORY_HEADER_SIZE
                    || record_length & 3 != 0
                    || offset + record_length > self.block_size
                    || name_length > record_length - DIRECTORY_HEADER_SIZE
                {
                    return Err("ext2 directory entry has invalid lengths");
                }
                if number != 0 {
                    if number > self.inodes_count {
                        return Err("ext2 directory entry inode is out of range");
                    }
                    let name = core::str::from_utf8(
                        &data[offset + DIRECTORY_HEADER_SIZE
                            ..offset + DIRECTORY_HEADER_SIZE + name_length],
                    )
                    .map_err(|_| "ext2 filename is not UTF-8")?
                    .to_string();
                    if name != "." && name != ".." {
                        entries.push((number, name));
                    }
                }
                offset += record_length;
            }
        }
        Ok(entries)
    }

    fn lookup(&self, path: &str) -> Result<Inode, &'static str> {
        if path.is_empty() || path.len() > 1024 {
            return Err("ext2 path is empty or too long");
        }
        let mut inode = self.read_inode(2)?;
        for component in path
            .split('/')
            .filter(|part| !part.is_empty() && *part != ".")
        {
            if component == ".." {
                let parent = self.find_in_directory(&inode, "..")?;
                inode = self.read_inode(parent)?;
                continue;
            }
            let number = self.find_in_directory(&inode, component)?;
            inode = self.read_inode(number)?;
        }
        Ok(inode)
    }

    fn read_inode_bytes(&self, inode: &Inode) -> Result<Vec<u8>, &'static str> {
        let size = usize::try_from(inode.size).map_err(|_| "ext2 file too large")?;
        let mut result = vec![0u8; size];
        let mut copied = 0usize;
        while copied < size {
            let logical = copied / self.block_size;
            let within = copied % self.block_size;
            let count = (self.block_size - within).min(size - copied);
            let block = self.read_block(self.block_for_inode(inode, logical)?)?;
            result[copied..copied + count].copy_from_slice(&block[within..within + count]);
            copied += count;
        }
        Ok(result)
    }

    fn read_inode_file(&self, inode: &Inode) -> Result<Vec<u8>, &'static str> {
        if inode.mode & EXT2_S_IFMT != EXT2_S_IFREG {
            return Err("ext2 path is not a regular file");
        }
        self.read_inode_bytes(inode)
    }

    pub fn read_file(&self, path: &str) -> Result<Vec<u8>, &'static str> {
        self.read_inode_file(&self.lookup(path)?)
    }

    fn import_directory(
        &self,
        number: u32,
        destination: &str,
        depth: usize,
        visited: &mut Vec<u32>,
    ) -> Result<usize, &'static str> {
        if depth > 32 || visited.contains(&number) {
            return Err("ext2 directory tree is too deep or contains a cycle");
        }
        visited.push(number);
        let directory = self.read_inode(number)?;
        let entries = self.directory_entries(&directory)?;
        let mut imported = 0usize;
        for (child_number, name) in entries {
            if name.contains('/') || name.is_empty() {
                return Err("ext2 directory contains an invalid name");
            }
            let child = self.read_inode(child_number)?;
            let path = alloc::format!("{}/{}", destination.trim_end_matches('/'), name);
            match child.mode & EXT2_S_IFMT {
                EXT2_S_IFDIR => {
                    iron_core::vfs::with(|tree| {
                        tree.mkdir_all(&path, (child.mode & 0o7777) as u32)
                    })
                    .ok_or("VFS is not initialized")?
                    .map_err(|_| "could not create imported directory in VFS")?;
                    imported += self.import_directory(child_number, &path, depth + 1, visited)?;
                }
                EXT2_S_IFREG => {
                    let bytes = self.read_inode_file(&child)?;
                    iron_core::vfs::with(|tree| {
                        tree.write_file(&path, &bytes, (child.mode & 0o7777) as u32)
                    })
                    .ok_or("VFS is not initialized")?
                    .map_err(|_| "could not import file into VFS")?;
                    imported += 1;
                }
                EXT2_S_IFLNK => {
                    let target = self.read_symlink_target(&child)?;
                    iron_core::vfs::with(|tree| tree.symlink(iron_core::vfs::ROOT, &target, &path))
                        .ok_or("VFS is not initialized")?
                        .map_err(|_| "could not import symbolic link into VFS")?;
                    imported += 1;
                }
                _ => {}
            }
        }
        visited.pop();
        Ok(imported)
    }

    /// Copies the ext2 namespace to `/mnt` in the in-memory VFS. This is a
    /// deliberate snapshot import, not a live mount: callers must explicitly
    /// call `sync_vfs_files` to persist regular-file changes back to ext2.
    pub fn import_to_vfs(&self) -> Result<usize, &'static str> {
        iron_core::vfs::with(|tree| tree.mkdir_all("/mnt", 0o755))
            .ok_or("VFS is not initialized")?
            .map_err(|_| "could not create /mnt in VFS")?;
        self.import_directory(2, "/mnt", 0, &mut Vec::new())
    }

    /// Persists regular files and directories below `/mnt` into ext2. New
    /// directories/files are allocated; existing files are overwritten. Name
    /// creation, replacement, symlinks, renames and deletion are persisted; this is not a live mount.
    fn collect_ext2_paths(
        &self,
        directory_number: u32,
        prefix: &str,
        depth: usize,
        visited: &mut Vec<u32>,
        paths: &mut Vec<String>,
    ) -> Result<(), &'static str> {
        if depth > 32 || visited.contains(&directory_number) {
            return Err("ext2 directory tree is too deep or contains a cycle");
        }
        visited.push(directory_number);
        let directory = self.read_inode(directory_number)?;
        for (number, name) in self.directory_entries(&directory)? {
            if name.is_empty() || name.contains('/') {
                return Err("ext2 directory contains an invalid name");
            }
            let path = if prefix.is_empty() {
                name
            } else {
                alloc::format!("{prefix}/{name}")
            };
            let child = self.read_inode(number)?;
            paths.push(path.clone());
            if child.mode & EXT2_S_IFMT == EXT2_S_IFDIR {
                self.collect_ext2_paths(number, &path, depth + 1, visited, paths)?;
            }
        }
        visited.pop();
        Ok(())
    }

    pub fn sync_vfs_files(&self) -> Result<usize, &'static str> {
        enum Item {
            Directory(String, u16),
            File(String, u16, Vec<u8>),
            Symlink(String, String),
        }
        let items = iron_core::vfs::with(|tree| {
            let root = tree.lookup(iron_core::vfs::ROOT, "/mnt", true).ok()?;
            let mut queue = vec![(root, String::new(), 0usize)];
            let mut items = Vec::new();
            while let Some((directory, prefix, depth)) = queue.pop() {
                if depth > 32 {
                    return None;
                }
                for entry in tree.entries(directory).ok()? {
                    if entry.name == "." || entry.name == ".." {
                        continue;
                    }
                    let stat = tree.stat(entry.ino).ok()?;
                    let path = if prefix.is_empty() {
                        entry.name.clone()
                    } else {
                        alloc::format!("{prefix}/{}", entry.name)
                    };
                    let permissions = (stat.mode & 0o7777) as u16;
                    match stat.mode & iron_core::vfs::S_IFMT {
                        iron_core::vfs::S_IFDIR => {
                            items.push(Item::Directory(path.clone(), permissions));
                            queue.push((entry.ino, path, depth + 1));
                        }
                        iron_core::vfs::S_IFREG => {
                            let mut bytes = vec![0u8; stat.size as usize];
                            let count = tree.read(entry.ino, 0, &mut bytes).ok()?;
                            bytes.truncate(count);
                            items.push(Item::File(path, permissions, bytes));
                        }
                        iron_core::vfs::S_IFLNK => {
                            items.push(Item::Symlink(
                                path,
                                tree.readlink(entry.ino).ok()?.to_string(),
                            ));
                        }
                        _ => {}
                    }
                }
            }
            Some(items)
        })
        .ok_or("VFS is not initialized")?
        .ok_or("/mnt tree is invalid or too deep")?;

        let mut synced = 0usize;

        // Remove names deleted from the VFS, children before parents.
        let mut existing_paths = Vec::new();
        self.collect_ext2_paths(2, "", 0, &mut Vec::new(), &mut existing_paths)?;
        existing_paths.sort_by(|left, right| {
            let left_depth = left.bytes().filter(|byte| *byte == b'/').count();
            let right_depth = right.bytes().filter(|byte| *byte == b'/').count();
            right_depth.cmp(&left_depth).then_with(|| right.cmp(left))
        });
        for path in existing_paths {
            let vfs_path = alloc::format!("/mnt/{path}");
            let present = iron_core::vfs::with(|tree| {
                tree.lookup(iron_core::vfs::ROOT, &vfs_path, false).is_ok()
            })
            .ok_or("VFS is not initialized")?;
            if !present {
                self.remove_path(&alloc::format!("/{path}"))?;
                synced += 1;
            }
        }

        // Parent directories must exist before files or symlinks are created.
        for item in &items {
            if let Item::Directory(path, permissions) = item {
                let full = alloc::format!("/{path}");
                match self.lookup(&full) {
                    Ok(inode) if inode.mode & EXT2_S_IFMT == EXT2_S_IFDIR => {}
                    Ok(_) => {
                        self.remove_path(&full)?;
                        self.create_directory(&full, *permissions)?;
                    }
                    Err(_) => {
                        self.create_directory(&full, *permissions)?;
                    }
                }
                synced += 1;
            }
        }
        for item in &items {
            if let Item::File(path, permissions, bytes) = item {
                let full = alloc::format!("/{path}");
                match self.lookup(&full) {
                    Ok(inode) if inode.mode & EXT2_S_IFMT == EXT2_S_IFREG => {
                        self.write_existing_file(&full, bytes)?;
                    }
                    Ok(_) => {
                        self.remove_path(&full)?;
                        self.create_file(&full, *permissions, bytes)?;
                    }
                    Err(_) => {
                        self.create_file(&full, *permissions, bytes)?;
                    }
                }
                synced += 1;
            }
        }
        for item in &items {
            if let Item::Symlink(path, target) = item {
                let full = alloc::format!("/{path}");
                match self.lookup(&full) {
                    Ok(inode) if inode.mode & EXT2_S_IFMT == EXT2_S_IFLNK => {
                        self.replace_symlink(&full, target)?;
                    }
                    Ok(_) => {
                        self.remove_path(&full)?;
                        self.create_symlink(&full, target)?;
                    }
                    Err(_) => {
                        self.create_symlink(&full, target)?;
                    }
                }
                synced += 1;
            }
        }
        self.flush()?;
        Ok(synced)
    }

    /// Writes a regular file, allocating any missing direct/indirect data and
    /// pointer blocks before updating its size. Existing trailing blocks are
    /// retained on shrink; no allocator bitmap is silently cleared.
    pub fn write_existing_file(&self, path: &str, data: &[u8]) -> Result<(), &'static str> {
        let mut inode = self.lookup(path)?;
        if inode.mode & EXT2_S_IFMT != EXT2_S_IFREG {
            return Err("ext2 path is not a regular file");
        }
        self.free_inode_blocks(&mut inode)?;
        self.write_inode_data(&mut inode, data)?;
        self.write_inode(&inode)
    }

    pub fn flush(&self) -> Result<(), &'static str> {
        crate::block_cache::flush()
    }
}

/// Explicit destructive test command. The first run transforms a seeded
/// fixture file; the next boot verifies the changed ext2 file contents.
pub fn persistence_test() -> Result<bool, &'static str> {
    const INITIAL: &[u8] = b"IRON-EXT2-STATE-0001\n";
    const UPDATED: &[u8] = b"IRON-EXT2-STATE-0002\n";
    const VFS_UPDATED: &[u8] = b"IRON-EXT2-VFS-SYNC-v1\n";
    const NODE_UPDATED: &[u8] = b"IRON-NODE-STAGED-v0.2\n";
    const CREATED: &[u8] = b"IRON-EXT2-CREATE-AND-ALLOCATE-v1\n";
    const LONG_LINK_TARGET: &str =
        "/a/long/symbolic/target/that/exceeds/the/ext2/fast-link/inline/storage/limit/for/testing";
    let fs = Ext2::mount()?;
    let contents = fs.read_file("/hello.txt")?;
    let large = fs.read_file("/large.bin")?;
    if large.len() != 24_576
        || large
            .iter()
            .enumerate()
            .any(|(index, byte)| *byte != ((index * 37 + 11) & 0xff) as u8)
    {
        return Err("ext2 single-indirect file contents are invalid");
    }
    let (hits, _, _, resident) = crate::block_cache::stats();
    if hits == 0 || resident == 0 {
        return Err("ext2 did not reuse resident block-cache pages");
    }
    if contents == VFS_UPDATED {
        let imported = fs.import_to_vfs()?;
        if imported < 5 {
            return Err("ext2 VFS import omitted fixture files, symlinks or nested directories");
        }
        let links_ok = iron_core::vfs::with(|tree| {
            let fast = tree
                .lookup(iron_core::vfs::ROOT, "/mnt/node-link", false)
                .ok()?;
            let long = tree
                .lookup(iron_core::vfs::ROOT, "/mnt/long-link", false)
                .ok()?;
            Some(
                tree.readlink(fast).ok()? == "app/renamed-node"
                    && tree.readlink(long).ok()? == LONG_LINK_TARGET,
            )
        })
        .flatten()
        .unwrap_or(false);
        if !links_ok {
            return Err("ext2 symbolic links were not imported with their targets");
        }
        let absent = iron_core::vfs::with(|tree| {
            tree.lookup(iron_core::vfs::ROOT, "/mnt/created.txt", false)
                .is_err()
                && tree
                    .lookup(iron_core::vfs::ROOT, "/mnt/app/bin", false)
                    .is_err()
                && tree
                    .lookup(iron_core::vfs::ROOT, "/mnt/app/bin/node", false)
                    .is_err()
        })
        .unwrap_or(false);
        if !absent {
            return Err("ext2 deleted or renamed names reappeared after reboot");
        }

        let synced = fs.sync_vfs_files()?;
        if synced < 6 {
            return Err("ext2 VFS sync omitted files or symbolic links");
        }
        let created = fs.read_file("/created.bin")?;
        if created.len() != 1024
            || created
                .iter()
                .enumerate()
                .any(|(index, byte)| *byte != ((index * 19 + 7) & 0xff) as u8)
        {
            return Err("ext2 truncated file contents are invalid after reboot");
        }
        if fs.read_file("/created.txt").is_ok()
            || fs.lookup("/app/bin").is_ok()
            || fs.lookup("/app/bin/node").is_ok()
        {
            return Err("ext2 stale names remained after VFS deletion or rename");
        }
        if fs.read_file("/app/renamed-node")? != NODE_UPDATED {
            return Err("ext2 renamed nested file did not persist");
        }
        if fs.read_symlink_target(&fs.lookup("/node-link")?)? != "app/renamed-node"
            || fs.read_symlink_target(&fs.lookup("/long-link")?)? != LONG_LINK_TARGET
        {
            return Err("ext2 fast or block-backed symlink target is invalid");
        }
        return Ok(true);
    }
    if contents != INITIAL {
        return Err("ext2 fixture content is unexpected");
    }
    fs.write_existing_file("/hello.txt", UPDATED)?;
    fs.create_file("/created.txt", 0o644, CREATED)?;
    fs.create_directory("/app", 0o755)?;
    fs.create_directory("/app/bin", 0o755)?;
    fs.create_file("/app/bin/node", 0o755, b"IRON-NODE-STAGED-v0.1\n")?;
    let mut created_data = vec![0u8; 512 * 1024];
    for (index, byte) in created_data.iter_mut().enumerate() {
        *byte = ((index * 19 + 7) & 0xff) as u8;
    }
    fs.create_file("/created.bin", 0o644, &created_data)?;
    let large_inode = fs.lookup("/created.bin")?;
    if large_inode.blocks[13] == 0 {
        return Err("ext2 stress file did not allocate a double-indirect tree");
    }
    fs.flush()?;
    let imported = fs.import_to_vfs()?;
    if imported < 5 {
        return Err("ext2 VFS import omitted fixture files or nested directories");
    }
    iron_core::vfs::with(|tree| tree.write_file("/mnt/hello.txt", VFS_UPDATED, 0o644))
        .ok_or("VFS is not initialized")?
        .map_err(|_| "could not modify imported VFS file")?;
    iron_core::vfs::with(|tree| -> Result<(), &'static str> {
        tree.write_file("/mnt/app/bin/node", NODE_UPDATED, 0o755)
            .map_err(|_| "could not modify imported nested file")?;
        let large = tree
            .lookup(iron_core::vfs::ROOT, "/mnt/created.bin", true)
            .map_err(|_| "could not find large file for truncate test")?;
        tree.truncate(large, 1024)
            .map_err(|_| "could not truncate imported large file")?;
        tree.unlink(iron_core::vfs::ROOT, "/mnt/created.txt")
            .map_err(|_| "could not delete imported file")?;
        tree.rename(
            iron_core::vfs::ROOT,
            "/mnt/app/bin/node",
            "/mnt/app/renamed-node",
        )
        .map_err(|_| "could not rename imported nested file")?;
        tree.rmdir(iron_core::vfs::ROOT, "/mnt/app/bin")
            .map_err(|_| "could not remove empty imported directory")?;
        tree.symlink(iron_core::vfs::ROOT, "app/renamed-node", "/mnt/node-link")
            .map_err(|_| "could not create fast symlink")?;
        tree.symlink(iron_core::vfs::ROOT, LONG_LINK_TARGET, "/mnt/long-link")
            .map_err(|_| "could not create block-backed symlink")?;
        Ok(())
    })
    .ok_or("VFS is not initialized")??;
    let synced = fs.sync_vfs_files()?;
    if synced < 7 {
        return Err("ext2 VFS sync omitted fixture files or nested directories");
    }
    let (_, _, writebacks, _) = crate::block_cache::stats();
    if writebacks == 0 {
        return Err("ext2 write did not pass through the dirty block cache");
    }
    let truncated_inode = fs.lookup("/created.bin")?;
    if truncated_inode.blocks[12..].iter().any(|block| *block != 0)
        || u32_at(&truncated_inode.raw, 28)? != 2
    {
        return Err("ext2 truncate did not reclaim indirect blocks and update i_blocks");
    }
    let expected_shrunk = &created_data[..1024];
    if fs.read_file("/hello.txt")? != VFS_UPDATED
        || fs.read_file("/created.bin")? != expected_shrunk
        || fs.read_file("/created.txt").is_ok()
        || fs.lookup("/app/bin").is_ok()
        || fs.lookup("/app/bin/node").is_ok()
        || fs.read_file("/app/renamed-node")? != NODE_UPDATED
        || fs.read_symlink_target(&fs.lookup("/node-link")?)? != "app/renamed-node"
        || fs.read_symlink_target(&fs.lookup("/long-link")?)? != LONG_LINK_TARGET
    {
        return Err("ext2 read-after-write/delete/rename/symlink verification failed");
    }
    Ok(false)
}
