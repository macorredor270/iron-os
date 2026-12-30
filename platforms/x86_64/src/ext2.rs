//! Minimal ext2/ext4 reader and in-place file writer over the block device.
//!
//! The driver mounts ext2 and ext4 volumes (extent trees, 64-bit group
//! descriptors, metadata checksums, directory hash indexes) and refuses the
//! features it cannot write correctly instead of guessing. Every structure it
//! modifies is sealed again with its checksum, so `e2fsck` stays clean.

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

const SUPERBLOCK_OFFSET: u64 = 1024;
const SUPERBLOCK_SIZE: usize = 1024;
const EXT2_MAGIC: u16 = 0xef53;
const EXT2_FEATURE_INCOMPAT_FILETYPE: u32 = 0x0002;
const EXT4_FEATURE_INCOMPAT_EXTENTS: u32 = 0x0040;
const EXT4_FEATURE_INCOMPAT_64BIT: u32 = 0x0080;
const EXT4_FEATURE_INCOMPAT_FLEX_BG: u32 = 0x0200;
const EXT4_FEATURE_INCOMPAT_CSUM_SEED: u32 = 0x2000;
const EXT4_FEATURE_INCOMPAT_RECOVER: u32 = 0x0004;
const EXT4_FEATURE_INCOMPAT_JOURNAL_DEV: u32 = 0x0008;
const EXT2_FEATURE_COMPAT_HAS_JOURNAL: u32 = 0x0004;
const EXT2_FEATURE_COMPAT_DIR_INDEX: u32 = 0x0020;
const EXT2_FEATURE_COMPAT_ORPHAN_FILE: u32 = 0x1000;
const EXT2_FEATURE_INCOMPAT_SUPPORTED: u32 = EXT2_FEATURE_INCOMPAT_FILETYPE
    | EXT4_FEATURE_INCOMPAT_EXTENTS
    | EXT4_FEATURE_INCOMPAT_64BIT
    | EXT4_FEATURE_INCOMPAT_FLEX_BG
    | EXT4_FEATURE_INCOMPAT_CSUM_SEED
    | EXT4_FEATURE_INCOMPAT_RECOVER;
// sparse_super | large_file | huge_file | gdt_csum | dir_nlink | extra_isize | metadata_csum
const EXT2_FEATURE_RO_COMPAT_SUPPORTED: u32 =
    0x0001 | 0x0002 | 0x0008 | 0x0010 | 0x0020 | 0x0040 | 0x0400;
const EXT2_FEATURE_RO_COMPAT_SPARSE_SUPER: u32 = 0x0001;
const EXT2_FEATURE_RO_COMPAT_GDT_CSUM: u32 = 0x0010;
const EXT4_FEATURE_RO_COMPAT_METADATA_CSUM: u32 = 0x0400;
const EXT4_EXTENTS_FL: u32 = 0x0008_0000;
const EXT4_INDEX_FL: u32 = 0x0000_1000;
const EXT4_DIR_ENTRY_TAIL: usize = 12;
const EXTENT_TAIL_BYTES: usize = 4;
const EXT4_JOURNAL_MAGIC: u32 = 0xc03b_3998;
const EXT4_JOURNAL_SUPERBLOCK_V2: u32 = 4;
const EXT4_JOURNAL_DESCRIPTOR: u32 = 1;
const EXT4_JOURNAL_COMMIT: u32 = 2;
const EXT4_JOURNAL_REVOKE: u32 = 5;
const EXT4_JOURNAL_FLAG_ESCAPE: u32 = 1;
const EXT4_JOURNAL_FLAG_SAME_UUID: u32 = 2;
const EXT4_JOURNAL_FLAG_LAST_TAG: u32 = 8;
const EXTENT_MAGIC: u16 = 0xf30a;
const EXTENT_HEADER_BYTES: usize = 12;
const EXTENT_ENTRY_BYTES: usize = 12;
const EXTENT_MAX_LENGTH: u32 = 32768;
const EXTENT_MAX_DEPTH: u16 = 5;
// ext_attr | has_journal | resize_inode | dir_index | orphan_file
const EXT2_FEATURE_COMPAT_SUPPORTED: u32 = 0x0008
    | EXT2_FEATURE_COMPAT_HAS_JOURNAL
    | 0x0010
    | EXT2_FEATURE_COMPAT_DIR_INDEX
    | EXT2_FEATURE_COMPAT_ORPHAN_FILE;
const EXT2_S_IFMT: u16 = 0xf000;
const EXT2_S_IFDIR: u16 = 0x4000;
const EXT2_S_IFREG: u16 = 0x8000;
const EXT2_S_IFLNK: u16 = 0xa000;
const DIRECT_BLOCKS: usize = 12;
const INODE_BLOCKS_OFFSET: usize = 40;
const DIRECTORY_HEADER_SIZE: usize = 8;

static MOUNTED_EXT2: iron_core::sync::SpinLock<Option<Ext2>> = iron_core::sync::SpinLock::new(None);

/// Snapshot of `/mnt` taken by the live mount. Every
/// [`LIVE_SYNC_INTERVAL_MS`] the sync thread compares the tree with it and
/// rewrites only the paths that differ, so ordinary VFS writes reach the disk
/// without an explicit `sync-ext2`.
static LIVE_SHADOW: iron_core::sync::SpinLock<Option<BTreeMap<String, LiveSignature>>> =
    iron_core::sync::SpinLock::new(None);

/// Bumped on every mount and unmount; a thread left over from an older mount
/// notices the change and returns.
static LIVE_GENERATION: AtomicU64 = AtomicU64::new(0);

/// How often the mounted file system is compared with the VFS.
const LIVE_SYNC_INTERVAL_MS: u64 = 200;

/// Hidden file that holds the redo journal of the live mount. It is created on
/// the first mount, never imported into `/mnt` and never rewritten by the
/// normal writer, so its block list stays stable.
const JOURNAL_NAME: &str = ".iron-journal";
const JOURNAL_BLOCKS: usize = 64;
const JOURNAL_MAGIC: &[u8; 8] = b"IRONJRN1";
const JOURNAL_EMPTY: u8 = 0;
const JOURNAL_COMMITTED: u8 = 1;
const JOURNAL_WRITE: u8 = 1;
const JOURNAL_REMOVE: u8 = 2;

pub fn mount_vfs() -> Result<usize, &'static str> {
    let filesystem = Ext2::mount()?;
    // Replays a committed record left by a crash and creates the journal the
    // first time the volume is mounted live. A failure here only disables the
    // journal; the mount keeps working.
    let _ = filesystem.prepare_journal();
    let imported = filesystem.import_to_vfs()?;
    *LIVE_SHADOW.lock() = Some(snapshot_mnt()?);
    *MOUNTED_EXT2.lock() = Some(filesystem);
    iron_core::power::DISK_AT_MNT.store(true, Ordering::Release);
    let generation = LIVE_GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
    iron_core::sched::spawn("ext2-sync", live_sync_thread, generation as usize);
    Ok(imported)
}

/// Kind and label of the volume a mount would take, from its superblock.
pub fn volume() -> Option<(&'static str, String)> {
    let device_bytes = crate::block::info()?.0.checked_mul(512)?;
    let base = match mounted_base() {
        Some(base) => base,
        None => locate_filesystem(device_bytes).ok()?,
    };
    let mut superblock = [0u8; SUPERBLOCK_SIZE];
    crate::block_cache::read(base + SUPERBLOCK_OFFSET, &mut superblock).ok()?;
    let extents = u32_at(&superblock, 96).ok()? & EXT4_FEATURE_INCOMPAT_EXTENTS != 0;
    Some((
        if extents { "ext4" } else { "ext2" },
        volume_label(&superblock),
    ))
}

fn volume_label(superblock: &[u8]) -> String {
    let label = superblock.get(120..136).unwrap_or(&[]);
    let end = label
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(label.len());
    String::from_utf8_lossy(&label[..end]).into_owned()
}

/// All and free bytes of the mounted volume.
pub fn space() -> Option<(u64, u64)> {
    let guard = MOUNTED_EXT2.lock();
    let filesystem = guard.as_ref()?;
    let position = filesystem.base + SUPERBLOCK_OFFSET;
    let mut raw = [0u8; 4];
    crate::block_cache::read(position + 12, &mut raw).ok()?;
    let block = filesystem.block_size as u64;
    let free = u64::from(u32::from_le_bytes(raw)) * block;
    Some((u64::from(filesystem.blocks_count) * block, free))
}

/// Byte offset of the mounted volume inside the device (0 for whole-disk).
pub fn mounted_base() -> Option<u64> {
    MOUNTED_EXT2
        .lock()
        .as_ref()
        .map(|filesystem| filesystem.base)
}

/// Full explicit pass: rewrites the whole `/mnt` namespace and refreshes the
/// live snapshot. The background thread already does this incrementally.
pub fn sync_mounted_vfs() -> Result<usize, &'static str> {
    let synced = {
        let guard = MOUNTED_EXT2.lock();
        guard
            .as_ref()
            .ok_or("ext2 is not mounted")?
            .sync_vfs_files()?
    };
    *LIVE_SHADOW.lock() = Some(snapshot_mnt()?);
    Ok(synced)
}

pub fn unmount_vfs() -> Result<(), &'static str> {
    LIVE_GENERATION.fetch_add(1, Ordering::Relaxed);
    {
        let mut guard = MOUNTED_EXT2.lock();
        let filesystem = guard.as_ref().ok_or("ext2 is not mounted")?;
        filesystem.flush()?;
        *guard = None;
    }
    iron_core::power::DISK_AT_MNT.store(false, Ordering::Release);
    *LIVE_SHADOW.lock() = None;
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
    has_extents: bool,
    has_64bit: bool,
    desc_size: usize,
    has_metadata_csum: bool,
    has_gdt_csum: bool,
    has_sparse_super: bool,
    csum_seed: u32,
    uuid: [u8; 16],
    has_journal: bool,
    journal_inode: u32,
    /// Byte offset of the volume inside the device (0 for a whole-disk image).
    base: u64,
}

/// Reads a little-endian 64-bit field.
fn u64_at(bytes: &[u8], offset: usize) -> Result<u64, &'static str> {
    let raw = bytes
        .get(offset..offset + 8)
        .ok_or("ext2 field outside buffer")?;
    let mut value = [0u8; 8];
    value.copy_from_slice(raw);
    Ok(u64::from_le_bytes(value))
}

/// Linux filesystem data GUID, little-endian as stored on disk.
const GPT_LINUX_FILESYSTEM: [u8; 16] = [
    0xaf, 0x3d, 0xc6, 0x0f, 0x83, 0x84, 0x72, 0x47, 0x8e, 0x79, 0x3d, 0x69, 0xd8, 0x47, 0x7d, 0xe4,
];

/// Locates the ext2 volume: the whole device first, then the first usable
/// partition of a GPT or MBR table. Only the byte offset is returned; the
/// caller validates the superblock that lives there.
fn locate_filesystem(device_bytes: u64) -> Result<u64, &'static str> {
    let mut probe = [0u8; SUPERBLOCK_SIZE];
    crate::block_cache::read(SUPERBLOCK_OFFSET, &mut probe)?;
    if u16_at(&probe, 56)? == EXT2_MAGIC {
        return Ok(0);
    }

    let mut sector = [0u8; 512];
    crate::block_cache::read(0, &mut sector)?;
    if sector[510] != 0x55 || sector[511] != 0xaa {
        return Err("no ext2 superblock and no partition table");
    }
    // 0xEE is the protective entry that marks a GPT layout.
    if sector[446 + 4] == 0xee {
        return gpt_first_partition(device_bytes);
    }
    for index in 0..4usize {
        let entry = &sector[446 + index * 16..446 + index * 16 + 16];
        let kind = entry[4];
        if kind == 0 || kind == 0x05 || kind == 0x0f || kind == 0x85 {
            continue;
        }
        let start = u32_at(entry, 8)? as u64;
        let base = start
            .checked_mul(512)
            .ok_or("MBR partition offset overflow")?;
        if base == 0 || base + SUPERBLOCK_OFFSET + SUPERBLOCK_SIZE as u64 > device_bytes {
            continue;
        }
        let mut probe = [0u8; SUPERBLOCK_SIZE];
        crate::block_cache::read(base + SUPERBLOCK_OFFSET, &mut probe)?;
        if u16_at(&probe, 56)? == EXT2_MAGIC {
            return Ok(base);
        }
    }
    Err("partition table has no ext2 filesystem")
}

/// Reads the GPT header at LBA 1 and returns the first Linux partition (or the
/// first non-empty one when no entry carries the Linux GUID).
fn gpt_first_partition(device_bytes: u64) -> Result<u64, &'static str> {
    let mut header = [0u8; 512];
    crate::block_cache::read(512, &mut header)?;
    if &header[..8] != b"EFI PART" {
        return Err("GPT header signature mismatch");
    }
    let entries_lba = u64_at(&header, 72)?;
    let count = u32_at(&header, 80)?;
    let entry_size = u32_at(&header, 84)?;
    if count == 0 || !(128..=512).contains(&entry_size) {
        return Err("GPT entry geometry is invalid");
    }
    let entries = (count as u64)
        .checked_mul(entry_size as u64)
        .ok_or("GPT entry table overflow")?
        .min(128 * entry_size as u64) as usize;
    let table = entries_lba
        .checked_mul(512)
        .ok_or("GPT table offset overflow")?;
    if table + entries as u64 > device_bytes {
        return Err("GPT entry table is outside the device");
    }
    let mut buffer = vec![0u8; entries];
    crate::block_cache::read(table, &mut buffer)?;
    let mut fallback = None;
    for index in 0..(buffer.len() / entry_size as usize) {
        let entry = &buffer[index * entry_size as usize..(index + 1) * entry_size as usize];
        if entry[..16].iter().all(|byte| *byte == 0) {
            continue;
        }
        let first = u64_at(entry, 32)?;
        if first == 0 {
            continue;
        }
        let base = first
            .checked_mul(512)
            .ok_or("GPT partition offset overflow")?;
        if base + SUPERBLOCK_OFFSET + SUPERBLOCK_SIZE as u64 > device_bytes {
            continue;
        }
        if entry[..16] == GPT_LINUX_FILESYSTEM {
            return Ok(base);
        }
        fallback.get_or_insert(base);
    }
    fallback.ok_or("GPT has no usable partition")
}

fn be16_at(bytes: &[u8], offset: usize) -> Result<u16, &'static str> {
    let raw = bytes
        .get(offset..offset + 2)
        .ok_or("field outside buffer")?;
    Ok(u16::from_be_bytes([raw[0], raw[1]]))
}

fn be32_at(bytes: &[u8], offset: usize) -> Result<u32, &'static str> {
    let raw = bytes
        .get(offset..offset + 4)
        .ok_or("field outside buffer")?;
    Ok(u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]))
}

fn put_be32(bytes: &mut [u8], offset: usize, value: u32) -> Result<(), &'static str> {
    let target = bytes
        .get_mut(offset..offset + 4)
        .ok_or("field outside buffer")?;
    target.copy_from_slice(&value.to_be_bytes());
    Ok(())
}

/// Castagnoli CRC-32 as ext4 uses it: the raw reflected register, without a
/// final inversion. `crc32c(0xffff_ffff, bytes)` is what the superblock stores.
fn crc32c(mut crc: u32, data: &[u8]) -> u32 {
    for byte in data {
        crc ^= *byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0x82f6_3b78 & mask);
        }
    }
    crc
}

/// CRC-16/IBM used by the older `uninit_bg` group descriptor checksum.
fn crc16(mut crc: u16, data: &[u8]) -> u16 {
    for byte in data {
        crc ^= *byte as u16;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xa001 & mask);
        }
    }
    crc
}

/// Gives an imported entry the owner and mode it has on disk. `chown` drops
/// set-id bits, so the mode goes last.
fn import_owner(path: &str, raw: &[u8], mode: u16) -> Result<(), &'static str> {
    let id = |low: usize, high: usize| {
        let half = |at: usize| u16_at(raw, at).map(u32::from).unwrap_or(0);
        half(low) | (half(high) << 16)
    };
    let (uid, gid) = (id(2, 120), id(24, 122));
    iron_core::vfs::with(|tree| {
        let ino = tree.lookup(iron_core::vfs::ROOT, path, false)?;
        tree.chown(ino, uid, gid)?;
        tree.chmod(ino, u32::from(mode & 0o7777))
    })
    .ok_or("VFS is not initialized")?
    .map_err(|_| "could not set imported ownership")
}

impl Ext2 {
    fn generation(&self, inode: &Inode) -> u32 {
        u32_at(&inode.raw, 100).unwrap_or(0)
    }

    fn descriptor_u32(
        &self,
        descriptor: &[u8; 64],
        low: usize,
        high: usize,
    ) -> Result<u32, &'static str> {
        if self.desc_size >= high + 4 {
            let upper = u32_at(descriptor, high)?;
            if upper != 0 {
                return Err("ext4 block number above 2^32 is not supported");
            }
        }
        u32_at(descriptor, low)
    }

    fn descriptor_u16(
        &self,
        descriptor: &[u8; 64],
        low: usize,
        high: usize,
    ) -> Result<u32, &'static str> {
        let mut value = u16_at(descriptor, low)? as u32;
        if self.desc_size >= high + 2 {
            value |= (u16_at(descriptor, high)? as u32) << 16;
        }
        Ok(value)
    }

    fn group_block_bitmap(&self, descriptor: &[u8; 64]) -> Result<u32, &'static str> {
        self.descriptor_u32(descriptor, 0, 0x20)
    }

    fn group_inode_bitmap(&self, descriptor: &[u8; 64]) -> Result<u32, &'static str> {
        self.descriptor_u32(descriptor, 4, 0x24)
    }

    fn group_inode_table(&self, descriptor: &[u8; 64]) -> Result<u32, &'static str> {
        self.descriptor_u32(descriptor, 8, 0x28)
    }

    fn group_free_blocks(&self, descriptor: &[u8; 64]) -> Result<u32, &'static str> {
        self.descriptor_u16(descriptor, 12, 0x2c)
    }

    fn group_free_inodes(&self, descriptor: &[u8; 64]) -> Result<u32, &'static str> {
        self.descriptor_u16(descriptor, 14, 0x2e)
    }

    fn group_used_dirs(&self, descriptor: &[u8; 64]) -> Result<u32, &'static str> {
        self.descriptor_u16(descriptor, 16, 0x30)
    }

    fn set_group_free_blocks(
        &self,
        descriptor: &mut [u8; 64],
        free: u32,
    ) -> Result<(), &'static str> {
        put_u16(descriptor, 12, free as u16)?;
        if self.desc_size >= 0x2e {
            put_u16(descriptor, 0x2c, (free >> 16) as u16)?;
        }
        Ok(())
    }

    fn set_group_free_inodes(
        &self,
        descriptor: &mut [u8; 64],
        free: u32,
    ) -> Result<(), &'static str> {
        put_u16(descriptor, 14, free as u16)?;
        if self.desc_size >= 0x30 {
            put_u16(descriptor, 0x2e, (free >> 16) as u16)?;
        }
        Ok(())
    }

    fn set_group_used_dirs(
        &self,
        descriptor: &mut [u8; 64],
        used: u32,
    ) -> Result<(), &'static str> {
        put_u16(descriptor, 16, used as u16)?;
        if self.desc_size >= 0x32 {
            put_u16(descriptor, 0x30, (used >> 16) as u16)?;
        }
        Ok(())
    }

    fn group_checksum(&self, group: u32, descriptor: &[u8; 64]) -> u16 {
        let mut copy = *descriptor;
        let _ = put_u16(&mut copy, 0x1e, 0);
        if self.has_metadata_csum {
            let mut crc = self.csum_seed;
            crc = crc32c(crc, &group.to_le_bytes());
            crc = crc32c(crc, &copy[..self.desc_size]);
            crc as u16
        } else {
            let mut crc = crc16(0xffff, &self.uuid);
            crc = crc16(crc, &group.to_le_bytes());
            crc16(crc, &copy[..self.desc_size])
        }
    }

    fn block_bitmap_checksum(&self, bitmap: &[u8]) -> u32 {
        let length = (self.blocks_per_group as usize).div_ceil(8);
        crc32c(self.csum_seed, &bitmap[..length.min(bitmap.len())])
    }

    fn inode_bitmap_checksum(&self, bitmap: &[u8]) -> u32 {
        let length = (self.inodes_per_group as usize).div_ceil(8);
        crc32c(self.csum_seed, &bitmap[..length.min(bitmap.len())])
    }

    fn store_block_bitmap(
        &self,
        descriptor: &mut [u8; 64],
        block: u32,
        bitmap: &[u8],
    ) -> Result<(), &'static str> {
        self.write_block(block, bitmap)?;
        if self.has_metadata_csum {
            let crc = self.block_bitmap_checksum(bitmap);
            put_u16(descriptor, 0x18, crc as u16)?;
            if self.desc_size >= 0x3a {
                put_u16(descriptor, 0x38, (crc >> 16) as u16)?;
            }
        }
        Ok(())
    }

    fn store_inode_bitmap(
        &self,
        descriptor: &mut [u8; 64],
        block: u32,
        bitmap: &[u8],
    ) -> Result<(), &'static str> {
        self.write_block(block, bitmap)?;
        if self.has_metadata_csum {
            let crc = self.inode_bitmap_checksum(bitmap);
            put_u16(descriptor, 0x1a, crc as u16)?;
            if self.desc_size >= 0x3c {
                put_u16(descriptor, 0x3a, (crc >> 16) as u16)?;
            }
        }
        Ok(())
    }

    fn inode_checksum(&self, number: u32, raw: &[u8]) -> u32 {
        let mut copy = raw.to_vec();
        if copy.len() >= 126 {
            copy[124..126].fill(0);
        }
        if copy.len() >= 132 {
            copy[130..132].fill(0);
        }
        let generation = u32_at(raw, 100).unwrap_or(0);
        let mut crc = self.csum_seed;
        crc = crc32c(crc, &number.to_le_bytes());
        crc = crc32c(crc, &generation.to_le_bytes());
        crc32c(crc, &copy)
    }

    fn seal_inode(&self, number: u32, raw: &mut [u8]) {
        if !self.has_metadata_csum {
            return;
        }
        let crc = self.inode_checksum(number, raw);
        let _ = put_u16(raw, 124, crc as u16);
        let extra = u16_at(raw, 128).unwrap_or(0) as usize;
        if raw.len() >= 132 && extra >= 4 {
            let _ = put_u16(raw, 130, (crc >> 16) as u16);
        }
    }

    fn verify_inode(&self, number: u32, raw: &[u8]) -> Result<(), &'static str> {
        if !self.has_metadata_csum {
            return Ok(());
        }
        let expected = self.inode_checksum(number, raw);
        let stored = u16_at(raw, 124)? as u32;
        if stored != expected & 0xffff {
            return Err("ext4 inode checksum mismatch");
        }
        let extra = u16_at(raw, 128).unwrap_or(0) as usize;
        if raw.len() >= 132 && extra >= 4 {
            let high = u16_at(raw, 130)? as u32;
            if high != expected >> 16 {
                return Err("ext4 inode checksum mismatch");
            }
        }
        Ok(())
    }

    fn update_superblock_checksum(&self) -> Result<(), &'static str> {
        if !self.has_metadata_csum {
            return Ok(());
        }
        let mut superblock = [0u8; SUPERBLOCK_SIZE];
        crate::block_cache::read(self.base + SUPERBLOCK_OFFSET, &mut superblock)?;
        let crc = crc32c(0xffff_ffff, &superblock[..SUPERBLOCK_SIZE - 4]);
        put_u32(&mut superblock, SUPERBLOCK_SIZE - 4, crc)?;
        crate::block_cache::write(self.base + SUPERBLOCK_OFFSET, &superblock)
    }

    fn set_superblock_free_blocks(&self, free: u64) -> Result<(), &'static str> {
        let position = self.base + SUPERBLOCK_OFFSET;
        let mut raw = [0u8; 8];
        crate::block_cache::read(position + 12, &mut raw[..4])?;
        raw[..4].copy_from_slice(&(free as u32).to_le_bytes());
        crate::block_cache::write(position + 12, &raw[..4])?;
        if self.has_64bit {
            crate::block_cache::write(position + 0x158, &((free >> 32) as u32).to_le_bytes())?;
        }
        self.update_superblock_checksum()
    }

    fn set_superblock_free_inodes(&self, free: u32) -> Result<(), &'static str> {
        let position = self.base + SUPERBLOCK_OFFSET + 16;
        crate::block_cache::write(position, &free.to_le_bytes())?;
        self.update_superblock_checksum()
    }

    /// Crease the tail of an extent tree block with its metadata checksum.
    fn seal_extent_block(&self, inode: &Inode, block: &mut [u8]) -> Result<(), &'static str> {
        if !self.has_metadata_csum {
            return Ok(());
        }
        let tail = self.block_size - EXTENT_TAIL_BYTES;
        put_u32(block, tail, 0)?;
        let mut crc = self.csum_seed;
        crc = crc32c(crc, &inode.number.to_le_bytes());
        crc = crc32c(crc, &self.generation(inode).to_le_bytes());
        crc = crc32c(crc, block);
        put_u32(block, tail, crc)
    }

    fn directory_tail(&self) -> usize {
        if self.has_metadata_csum {
            EXT4_DIR_ENTRY_TAIL
        } else {
            0
        }
    }

    /// Writes the `ext4_dir_entry_tail` and its checksum at the end of a
    /// directory block. The last real entry must already end at the tail.
    fn seal_directory_block(
        &self,
        directory: &Inode,
        block: &mut [u8],
    ) -> Result<(), &'static str> {
        let tail = self.directory_tail();
        if tail == 0 {
            return Ok(());
        }
        let at = self.block_size - tail;
        let mut offset = 0usize;
        while offset < at {
            let record_length = u16_at(block, offset + 4)? as usize;
            if record_length < DIRECTORY_HEADER_SIZE || offset + record_length > at {
                return Err("ext2 directory block is malformed before its tail");
            }
            offset += record_length;
        }
        if offset != at {
            return Err("ext2 directory block does not end at its tail");
        }
        block[at..].fill(0);
        put_u16(block, at + 4, EXT4_DIR_ENTRY_TAIL as u16)?;
        block[at + 7] = 0xde;
        // ext4 hashes the directory entries only: the tail is appended after
        // the checksum, not included in it.
        let mut crc = self.csum_seed;
        crc = crc32c(crc, &directory.number.to_le_bytes());
        crc = crc32c(crc, &self.generation(directory).to_le_bytes());
        crc = crc32c(crc, &block[..at]);
        put_u32(block, at + 8, crc)
    }

    /// Called before the first mutation of a hash-indexed directory: turns the
    /// htree root back into a plain leaf and clears `EXT4_INDEX_FL`, so the
    /// linear reader/writer stays authoritative. The other leaf blocks remain
    /// valid directory blocks and are still reachable through `i_block`.
    fn linearize_directory(&self, directory: &mut Inode) -> Result<(), &'static str> {
        let flags = u32_at(&directory.raw, 32)?;
        if flags & EXT4_INDEX_FL == 0 {
            return Ok(());
        }
        let first = self.block_for_inode(directory, 0)?;
        let existing = self.read_block(first)?;
        let parent = u32_at(&existing, 12)?;
        let limit = self.block_size - self.directory_tail();
        let mut block = vec![0u8; self.block_size];
        put_u32(&mut block, 0, directory.number)?;
        put_u16(&mut block, 4, 12)?;
        if self.has_file_type {
            block[6] = 1;
            block[7] = 2;
        } else {
            put_u16(&mut block, 6, 1)?;
        }
        block[8] = b'.';
        put_u32(&mut block, 12, parent)?;
        put_u16(&mut block, 16, (limit - 12) as u16)?;
        if self.has_file_type {
            block[18] = 2;
            block[19] = 2;
        } else {
            put_u16(&mut block, 18, 2)?;
        }
        block[20..22].copy_from_slice(b"..");
        self.seal_directory_block(directory, &mut block)?;
        self.write_block(first, &block)?;
        put_u32(&mut directory.raw, 32, flags & !EXT4_INDEX_FL)?;
        self.write_inode(directory)
    }

    /// Initialises the block and inode bitmaps of groups marked `uninit` by
    /// `mke2fs` (the `uninit_bg` feature): a never-used group has no bitmap on
    /// disk, so writing one and clearing the flag is what `e2fsck` expects.
    fn initialize_groups(&self) -> Result<(), &'static str> {
        let gdt_blocks = ((self.groups_count as u64) * self.desc_size as u64)
            .div_ceil(self.block_size as u64) as u32;
        let reserved_gdt = {
            let mut raw = [0u8; 2];
            crate::block_cache::read(self.base + SUPERBLOCK_OFFSET + 0xce, &mut raw)?;
            u16::from_le_bytes(raw) as u32
        };
        let mut free_blocks = 0u64;
        let mut free_inodes = 0u32;
        for group in 0..self.groups_count {
            let mut descriptor = self.read_group_descriptor(group)?;
            let mut changed = false;
            let first = self.first_data_block + group * self.blocks_per_group;
            let count = self
                .blocks_per_group
                .min(self.blocks_count.saturating_sub(first));
            let inode_first = group * self.inodes_per_group;
            let inode_count = self
                .inodes_per_group
                .min(self.inodes_count.saturating_sub(inode_first));
            let flags = u16_at(&descriptor, 0x12)?;
            if flags & 0x2 != 0 {
                let bitmap_block = self.group_block_bitmap(&descriptor)?;
                let mut bitmap = vec![0u8; self.block_size];
                let mark = |bitmap: &mut [u8], block: u32| {
                    if block >= first && block < first.saturating_add(count) {
                        let bit = (block - first) as usize;
                        if bit / 8 < bitmap.len() {
                            bitmap[bit / 8] |= 1u8 << (bit & 7);
                        }
                    }
                };
                // Metadata of every group may live in this group under flex_bg.
                for other in 0..self.groups_count {
                    let other_descriptor = self.read_group_descriptor(other)?;
                    mark(&mut bitmap, self.group_block_bitmap(&other_descriptor)?);
                    mark(&mut bitmap, self.group_inode_bitmap(&other_descriptor)?);
                    let table = self.group_inode_table(&other_descriptor)?;
                    let table_blocks = ((self.inodes_per_group as usize) * self.inode_size)
                        .div_ceil(self.block_size) as u32;
                    for index in 0..table_blocks {
                        mark(&mut bitmap, table.saturating_add(index));
                    }
                }
                // Backup superblock, group descriptor table and reserved GDT blocks.
                for other in 0..self.groups_count {
                    if !self.has_superblock(other) || other == 0 {
                        continue;
                    }
                    let start = self.first_data_block + other * self.blocks_per_group;
                    for index in 0..(1 + gdt_blocks + reserved_gdt) {
                        mark(&mut bitmap, start.saturating_add(index));
                    }
                }
                let mut used = 0u32;
                for bit in 0..count as usize {
                    if bitmap[bit / 8] & (1u8 << (bit & 7)) != 0 {
                        used += 1;
                    }
                }
                self.store_block_bitmap(&mut descriptor, bitmap_block, &bitmap)?;
                self.set_group_free_blocks(&mut descriptor, count - used)?;
                put_u16(&mut descriptor, 0x12, flags & !0x2)?;
                changed = true;
            }
            let flags = u16_at(&descriptor, 0x12)?;
            if flags & 0x1 != 0 {
                let bitmap_block = self.group_inode_bitmap(&descriptor)?;
                let mut bitmap = vec![0u8; self.block_size];
                // Bits past the group's last inode are padding and must be set.
                for bit in inode_count as usize..self.block_size * 8 {
                    bitmap[bit / 8] |= 1u8 << (bit & 7);
                }
                self.store_inode_bitmap(&mut descriptor, bitmap_block, &bitmap)?;
                self.set_group_free_inodes(&mut descriptor, inode_count)?;
                self.set_group_used_dirs(&mut descriptor, 0)?;
                put_u16(&mut descriptor, 0x1c, inode_count as u16)?;
                if self.desc_size >= 0x34 {
                    put_u16(&mut descriptor, 0x32, (inode_count >> 16) as u16)?;
                }
                put_u16(&mut descriptor, 0x12, flags & !0x1)?;
                changed = true;
            }
            free_blocks += self.group_free_blocks(&descriptor)? as u64;
            free_inodes += self.group_free_inodes(&descriptor)?;
            if changed {
                self.write_group_descriptor(group, &descriptor)?;
            }
        }
        // The totals are derived from the descriptors so a partially
        // initialised volume cannot leave the superblock disagreeing.
        self.set_superblock_free_blocks(free_blocks)?;
        self.set_superblock_free_inodes(free_inodes)?;
        Ok(())
    }

    /// Maps one logical block of the ext4 journal inode.
    fn journal_data_block(&self, inode: &Inode, logical: u32) -> Result<Option<u32>, &'static str> {
        if self.inode_uses_extents(inode) {
            Ok(self.extent_map(inode, logical)?.map(|(block, _)| block))
        } else {
            self.existing_data_block(inode, logical as usize)
        }
    }

    fn read_journal_block(&self, inode: &Inode, logical: u32) -> Result<Vec<u8>, &'static str> {
        let block = self
            .journal_data_block(inode, logical)?
            .ok_or("ext4 journal block is missing")?;
        self.read_block(block)
    }

    /// Replays a committed jbd2 transaction left by a crash. Only journals
    /// without checksum/64-bit journal features are replayed; a clean journal
    /// (the normal case after an unmount) needs no interpretation at all.
    fn replay_journal(&self) -> Result<(), &'static str> {
        if !self.has_journal {
            return Ok(());
        }
        if self.journal_inode == 0 || self.journal_inode > self.inodes_count {
            return Err("ext4 journal inode number is invalid");
        }
        let inode = self.read_inode(self.journal_inode)?;
        if inode.mode & EXT2_S_IFMT != EXT2_S_IFREG {
            return Err("ext4 journal inode is not a regular file");
        }
        let superblock = self.read_journal_block(&inode, 0)?;
        if be32_at(&superblock, 0)? != EXT4_JOURNAL_MAGIC
            || be32_at(&superblock, 4)? != EXT4_JOURNAL_SUPERBLOCK_V2
        {
            return Err("ext4 journal superblock magic mismatch");
        }
        let journal_block_size = be32_at(&superblock, 12)? as usize;
        let maxlen = be32_at(&superblock, 16)?;
        let first = be32_at(&superblock, 20)?;
        let mut sequence = be32_at(&superblock, 24)?;
        let start = be32_at(&superblock, 28)?;
        let incompat = be32_at(&superblock, 40)?;
        let ro_compat = be32_at(&superblock, 44)?;
        if journal_block_size != self.block_size
            || maxlen < 2
            || maxlen as u64 * self.block_size as u64 > inode.size
            || first < 1
            || first >= maxlen
            || (start != 0 && !(first..maxlen).contains(&start))
        {
            return Err("ext4 journal geometry is invalid");
        }
        if start == 0 {
            return self.clear_recover_flag();
        }
        if incompat != 0 || ro_compat != 0 {
            return Err("ext4 journal uses features this driver cannot replay");
        }
        let wrap = |logical: u32| -> u32 {
            if logical >= maxlen {
                first + (logical - maxlen) % (maxlen - first)
            } else {
                logical
            }
        };
        let mut cursor = start;
        let mut pending: Vec<(u32, Vec<u8>)> = Vec::new();
        let mut revoked: Vec<u32> = Vec::new();
        // One pass over the log at most, which also bounds `pending` and `revoked`.
        let mut consumed = 0u32;
        while consumed < maxlen {
            consumed += 1;
            let header = self.read_journal_block(&inode, cursor)?;
            if be32_at(&header, 0)? != EXT4_JOURNAL_MAGIC {
                break;
            }
            let kind = be32_at(&header, 4)?;
            let block_sequence = be32_at(&header, 8)?;
            if block_sequence != sequence {
                break;
            }
            match kind {
                EXT4_JOURNAL_DESCRIPTOR => {
                    let mut offset = 12usize;
                    let mut tags = Vec::new();
                    loop {
                        if offset + 8 > self.block_size {
                            return Err("ext4 journal descriptor tags are truncated");
                        }
                        let destination = be32_at(&header, offset)?;
                        let flags = be16_at(&header, offset + 6)? as u32;
                        if destination == 0 || destination >= self.blocks_count {
                            return Err("ext4 journal descriptor points outside the volume");
                        }
                        tags.push((destination, flags));
                        offset += 8;
                        if flags & EXT4_JOURNAL_FLAG_SAME_UUID == 0 {
                            offset += 16;
                        }
                        if flags & EXT4_JOURNAL_FLAG_LAST_TAG != 0 {
                            break;
                        }
                    }
                    let mut data_cursor = wrap(cursor + 1);
                    for (destination, flags) in tags {
                        consumed += 1;
                        if consumed > maxlen {
                            return Err("ext4 journal transaction is longer than the log");
                        }
                        let mut data = self.read_journal_block(&inode, data_cursor)?;
                        if flags & EXT4_JOURNAL_FLAG_ESCAPE != 0 {
                            put_be32(&mut data, 0, EXT4_JOURNAL_MAGIC)?;
                        }
                        pending.push((destination, data));
                        data_cursor = wrap(data_cursor + 1);
                    }
                    cursor = data_cursor;
                }
                EXT4_JOURNAL_COMMIT => {
                    for (destination, data) in &pending {
                        if revoked.contains(destination) {
                            continue;
                        }
                        let offset = self
                            .base
                            .checked_add(*destination as u64 * self.block_size as u64)
                            .ok_or("ext4 journal destination offset overflow")?;
                        crate::block_cache::write(offset, data)?;
                    }
                    crate::block_cache::flush()?;
                    pending.clear();
                    revoked.clear();
                    sequence += 1;
                    cursor = wrap(cursor + 1);
                }
                EXT4_JOURNAL_REVOKE => {
                    let mut offset = 12usize;
                    while offset + 4 <= self.block_size {
                        let destination = be32_at(&header, offset)?;
                        if destination == 0 {
                            break;
                        }
                        revoked.push(destination);
                        offset += 4;
                    }
                    cursor = wrap(cursor + 1);
                }
                _ => break,
            }
        }
        // Mark the journal clean: no transaction starts at the next mount.
        let journal_block = self
            .journal_data_block(&inode, 0)?
            .ok_or("ext4 journal superblock is missing")?;
        let mut clean = self.read_block(journal_block)?;
        put_be32(&mut clean, 24, sequence)?;
        put_be32(&mut clean, 28, 0)?;
        self.write_block(journal_block, &clean)?;
        self.flush()?;
        self.clear_recover_flag()
    }

    fn clear_recover_flag(&self) -> Result<(), &'static str> {
        let position = self.base + SUPERBLOCK_OFFSET + 96;
        let mut raw = [0u8; 4];
        crate::block_cache::read(position, &mut raw)?;
        let flags = u32::from_le_bytes(raw);
        if flags & EXT4_FEATURE_INCOMPAT_RECOVER != 0 {
            crate::block_cache::write(
                position,
                &(flags & !EXT4_FEATURE_INCOMPAT_RECOVER).to_le_bytes(),
            )?;
            self.update_superblock_checksum()?;
        }
        Ok(())
    }

    fn has_superblock(&self, group: u32) -> bool {
        if !self.has_sparse_super {
            return true;
        }
        fn power_of(mut value: u32, base: u32) -> bool {
            if value < 1 {
                return false;
            }
            while value.is_multiple_of(base) {
                value /= base;
            }
            value == 1
        }
        group == 0 || group == 1 || power_of(group, 3) || power_of(group, 5) || power_of(group, 7)
    }

    pub fn mount() -> Result<Self, &'static str> {
        let (device_bytes, _, _) = crate::block::info()
            .ok_or("no block device")?
            .0
            .checked_mul(512)
            .map(|bytes| (bytes, false, false))
            .ok_or("block device capacity overflow")?;
        let base = locate_filesystem(device_bytes)?;
        Ext2::mount_at(base)
    }

    fn mount_at(base: u64) -> Result<Self, &'static str> {
        let mut superblock = [0u8; SUPERBLOCK_SIZE];
        crate::block_cache::read(base + SUPERBLOCK_OFFSET, &mut superblock)?;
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
        let has_metadata_csum = feature_ro_compat & EXT4_FEATURE_RO_COMPAT_METADATA_CSUM != 0;
        if has_metadata_csum {
            if superblock[0x175] != 1 {
                return Err("ext4 checksum type is not crc32c");
            }
            let stored = u32_at(&superblock, SUPERBLOCK_SIZE - 4)?;
            if stored != crc32c(0xffff_ffff, &superblock[..SUPERBLOCK_SIZE - 4]) {
                return Err("ext4 superblock checksum mismatch");
            }
        }
        let has_64bit = feature_incompat & EXT4_FEATURE_INCOMPAT_64BIT != 0;
        let desc_size = if has_64bit {
            u16_at(&superblock, 254)? as usize
        } else {
            32
        };
        if !(32..=64).contains(&desc_size) || desc_size & 3 != 0 {
            return Err("ext4 group descriptor size is invalid");
        }
        let blocks_high = if has_64bit {
            u32_at(&superblock, 0x150)?
        } else {
            0
        };
        if blocks_high != 0 {
            return Err("ext4 volumes above 2^32 blocks are not supported");
        }
        let mut uuid = [0u8; 16];
        uuid.copy_from_slice(
            superblock
                .get(104..120)
                .ok_or("ext4 superblock UUID is truncated")?,
        );
        let has_journal = feature_compat & EXT2_FEATURE_COMPAT_HAS_JOURNAL != 0;
        if has_journal && feature_incompat & EXT4_FEATURE_INCOMPAT_JOURNAL_DEV != 0 {
            return Err("ext4 external journal devices are not supported");
        }
        let journal_inode = u32_at(&superblock, 0xe0)?;
        let csum_seed = if feature_incompat & EXT4_FEATURE_INCOMPAT_CSUM_SEED != 0 {
            u32_at(&superblock, 0x270)?
        } else {
            crc32c(0xffff_ffff, &uuid)
        };

        if blocks_count == 0 || inodes_count < 2 || blocks_per_group == 0 || inodes_per_group == 0 {
            return Err("ext2 superblock contains zero geometry");
        }
        if !(128..=block_size).contains(&inode_size) || block_size % inode_size != 0 {
            return Err("ext2 inode size is invalid");
        }
        // One bitmap block covers a group; mke2fs never makes groups under 256 blocks.
        let bitmap_bits = block_size as u32 * 8;
        if !(256..=bitmap_bits).contains(&blocks_per_group)
            || inodes_per_group > bitmap_bits
            || first_data_block != u32::from(block_size == 1024)
            || first_data_block >= blocks_count
        {
            return Err("ext2 superblock geometry is out of range");
        }
        if feature_compat & !EXT2_FEATURE_COMPAT_SUPPORTED != 0
            || feature_incompat & !EXT2_FEATURE_INCOMPAT_SUPPORTED != 0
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
        let descriptor_blocks =
            (groups_count as u64 * desc_size as u64).div_ceil(block_size as u64);
        if first_data_block as u64 + 1 + descriptor_blocks > blocks_count as u64 {
            return Err("ext2 group descriptor table exceeds the volume");
        }
        let volume_bytes = (blocks_count as u64)
            .checked_mul(block_size as u64)
            .ok_or("ext2 volume size overflow")?;
        let (device_sectors, _, _) = crate::block::info().ok_or("no block device")?;
        if base.saturating_add(volume_bytes) > device_sectors.saturating_mul(512) {
            return Err("ext2 volume exceeds block device capacity");
        }
        let filesystem = Self {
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
            has_extents: feature_incompat & EXT4_FEATURE_INCOMPAT_EXTENTS != 0,
            has_64bit,
            desc_size,
            has_metadata_csum,
            has_gdt_csum: feature_ro_compat & EXT2_FEATURE_RO_COMPAT_GDT_CSUM != 0,
            has_sparse_super: feature_ro_compat & EXT2_FEATURE_RO_COMPAT_SPARSE_SUPER != 0,
            csum_seed,
            uuid,
            has_journal,
            journal_inode,
            base,
        };
        // A dirty external transaction log has to be replayed before the
        // metadata is trusted; uninitialised groups must exist as real
        // bitmaps before the allocator looks at them.
        filesystem.replay_journal()?;
        filesystem.initialize_groups()?;
        Ok(filesystem)
    }

    fn read_block(&self, block: u32) -> Result<Vec<u8>, &'static str> {
        if block == 0 || block >= self.blocks_count {
            return Err("ext2 block number is invalid");
        }
        let offset = self
            .base
            .checked_add(
                (block as u64)
                    .checked_mul(self.block_size as u64)
                    .ok_or("ext2 block offset overflow")?,
            )
            .ok_or("ext2 block offset overflow")?;
        let mut data = vec![0u8; self.block_size];
        crate::block_cache::read(offset, &mut data)?;
        Ok(data)
    }

    fn write_block(&self, block: u32, data: &[u8]) -> Result<(), &'static str> {
        if block == 0 || block >= self.blocks_count || data.len() != self.block_size {
            return Err("ext2 block write is invalid");
        }
        let offset = self
            .base
            .checked_add(
                (block as u64)
                    .checked_mul(self.block_size as u64)
                    .ok_or("ext2 block offset overflow")?,
            )
            .ok_or("ext2 block offset overflow")?;
        crate::block_cache::write(offset, data)
    }

    fn read_inode(&self, number: u32) -> Result<Inode, &'static str> {
        if number == 0 || number > self.inodes_count {
            return Err("ext2 inode number is invalid");
        }
        let inode_offset = self.inode_disk_offset(number)?;
        let mut raw = vec![0u8; self.inode_size];
        crate::block_cache::read(inode_offset, &mut raw)?;
        self.verify_inode(number, &raw)?;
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
        // Files may be sparse, so only the block map limits them; directories cannot be.
        let per_block = self.block_size as u64 / 4;
        let max_blocks = if mode & EXT2_S_IFMT == EXT2_S_IFDIR {
            self.blocks_count as u64
        } else if u32_at(&raw, 32)? & EXT4_EXTENTS_FL != 0 {
            u32::MAX as u64
        } else {
            DIRECT_BLOCKS as u64 + per_block + per_block.pow(2) + per_block.pow(3)
        };
        if size_low | (size_high << 32) > max_blocks * self.block_size as u64 {
            return Err("ext2 inode size is out of range");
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
            .and_then(|offset| offset.checked_add(group as u64 * self.desc_size as u64))
            .and_then(|offset| self.base.checked_add(offset))
            .ok_or("ext2 group descriptor offset overflow")
    }

    fn read_group_descriptor(&self, group: u32) -> Result<[u8; 64], &'static str> {
        let mut descriptor = [0u8; 64];
        crate::block_cache::read(
            self.group_descriptor_offset(group)?,
            &mut descriptor[..self.desc_size],
        )?;
        if self.has_metadata_csum || self.has_gdt_csum {
            let stored = u16_at(&descriptor, 0x1e)?;
            if stored != self.group_checksum(group, &descriptor) {
                return Err("ext4 group descriptor checksum mismatch");
            }
        }
        Ok(descriptor)
    }

    fn write_group_descriptor(
        &self,
        group: u32,
        descriptor: &[u8; 64],
    ) -> Result<(), &'static str> {
        let mut sealed = *descriptor;
        if self.has_metadata_csum || self.has_gdt_csum {
            let checksum = self.group_checksum(group, &sealed);
            put_u16(&mut sealed, 0x1e, checksum)?;
        }
        crate::block_cache::write(
            self.group_descriptor_offset(group)?,
            &sealed[..self.desc_size],
        )
    }

    fn adjust_super_counter(&self, offset: usize, delta: i32) -> Result<(), &'static str> {
        let mut raw = [0u8; 4];
        let position = self.base + SUPERBLOCK_OFFSET + offset as u64;
        if offset == 12 && self.has_64bit {
            crate::block_cache::read(position, &mut raw)?;
            let low = u32::from_le_bytes(raw) as u64;
            let mut high_raw = [0u8; 4];
            crate::block_cache::read(position + 0x158 - 12, &mut high_raw)?;
            let current = low | ((u32::from_le_bytes(high_raw) as u64) << 32);
            let updated = if delta < 0 {
                current
                    .checked_sub(delta.unsigned_abs() as u64)
                    .ok_or("ext2 superblock counter underflow")?
            } else {
                current
                    .checked_add(delta as u64)
                    .ok_or("ext2 superblock counter overflow")?
            };
            crate::block_cache::write(position, &(updated as u32).to_le_bytes())?;
            crate::block_cache::write(
                position + 0x158 - 12,
                &((updated >> 32) as u32).to_le_bytes(),
            )?;
        } else {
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
            crate::block_cache::write(position, &updated.to_le_bytes())?;
        }
        self.update_superblock_checksum()
    }

    fn allocate_block(&self) -> Result<u32, &'static str> {
        for group in 0..self.groups_count {
            let mut descriptor = self.read_group_descriptor(group)?;
            if u16_at(&descriptor, 0x12)? & 0x2 != 0 {
                return Err("ext4 block group bitmap is still uninitialised");
            }
            if self.group_free_blocks(&descriptor)? == 0 {
                continue;
            }
            let bitmap_block = self.group_block_bitmap(&descriptor)?;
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
                self.store_block_bitmap(&mut descriptor, bitmap_block, &bitmap)?;
                let free = self.group_free_blocks(&descriptor)?;
                if free == 0 {
                    return Err("ext2 group free-block counter underflow");
                }
                self.set_group_free_blocks(&mut descriptor, free - 1)?;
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
            if u16_at(&descriptor, 0x12)? & 0x1 != 0 {
                return Err("ext4 inode group bitmap is still uninitialised");
            }
            if self.group_free_inodes(&descriptor)? == 0 {
                continue;
            }
            let bitmap_block = self.group_inode_bitmap(&descriptor)?;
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
                self.store_inode_bitmap(&mut descriptor, bitmap_block, &bitmap)?;
                let free = self.group_free_inodes(&descriptor)?;
                if free == 0 {
                    return Err("ext2 group free-inode counter underflow");
                }
                self.set_group_free_inodes(&mut descriptor, free - 1)?;
                if directory {
                    let used = self.group_used_dirs(&descriptor)?;
                    self.set_group_used_dirs(&mut descriptor, used.saturating_add(1))?;
                }
                // The unused tail starts after the highest allocated inode.
                let unused = u16_at(&descriptor, 0x1c)? as u32
                    | if self.desc_size >= 0x34 {
                        (u16_at(&descriptor, 0x32)? as u32) << 16
                    } else {
                        0
                    };
                let inode_first = group * self.inodes_per_group;
                let limit = self
                    .inodes_per_group
                    .min(self.inodes_count.saturating_sub(inode_first));
                let watermark = unused.min(limit.saturating_sub(bit as u32 + 1));
                put_u16(&mut descriptor, 0x1c, watermark as u16)?;
                if self.desc_size >= 0x34 {
                    put_u16(&mut descriptor, 0x32, (watermark >> 16) as u16)?;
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
        let inode_table = self.group_inode_table(&descriptor)?;
        let table_blocks = (self.inodes_per_group as u64 * self.inode_size as u64)
            .div_ceil(self.block_size as u64);
        if inode_table == 0 || inode_table as u64 + table_blocks > self.blocks_count as u64 {
            return Err("ext2 inode table block is invalid");
        }
        (inode_table as u64)
            .checked_mul(self.block_size as u64)
            .and_then(|start| start.checked_add(index as u64 * self.inode_size as u64))
            .and_then(|start| self.base.checked_add(start))
            .ok_or("ext2 inode offset overflow")
    }

    fn write_inode(&self, inode: &Inode) -> Result<(), &'static str> {
        if inode.raw.len() != self.inode_size {
            return Err("ext2 inode image has an invalid size");
        }
        let mut raw = inode.raw.clone();
        self.seal_inode(inode.number, &mut raw);
        crate::block_cache::write(self.inode_disk_offset(inode.number)?, &raw)
    }

    fn add_inode_sectors(&self, inode: &mut Inode, blocks: u32) -> Result<(), &'static str> {
        let low = u32_at(&inode.raw, 28)? as u64;
        let high = if inode.raw.len() >= 118 {
            u16_at(&inode.raw, 116)? as u64
        } else {
            0
        };
        let sectors = (low | (high << 32))
            .checked_add(blocks as u64 * (self.block_size / 512) as u64)
            .ok_or("ext2 inode block count overflow")?;
        put_u32(&mut inode.raw, 28, sectors as u32)?;
        if inode.raw.len() >= 118 {
            put_u16(&mut inode.raw, 116, (sectors >> 32) as u16)?;
        }
        Ok(())
    }

    /// True when the inode stores its block map as an ext4 extent tree.
    fn inode_uses_extents(&self, inode: &Inode) -> bool {
        u32_at(&inode.raw, 32)
            .map(|flags| flags & EXT4_EXTENTS_FL != 0)
            .unwrap_or(false)
    }

    /// Gives a new inode its extra fields (and the room for the checksum
    /// high half) when ext4 maintains them.
    fn init_inode_extra(&self, raw: &mut [u8]) -> Result<(), &'static str> {
        if self.has_metadata_csum && raw.len() > 128 {
            let extra = (raw.len() - 128).min(32) as u16;
            put_u16(raw, 128, extra)?;
            put_u16(raw, 130, 0)?;
        }
        Ok(())
    }

    /// Gives a new inode an empty extent tree when the volume is ext4.
    fn init_inode_blocks(&self, raw: &mut [u8]) -> Result<(), &'static str> {
        if !self.has_extents {
            return Ok(());
        }
        put_u32(raw, 32, EXT4_EXTENTS_FL)?;
        put_u16(raw, INODE_BLOCKS_OFFSET, EXTENT_MAGIC)?;
        put_u16(raw, INODE_BLOCKS_OFFSET + 2, 0)?;
        put_u16(raw, INODE_BLOCKS_OFFSET + 4, 4)?;
        put_u16(raw, INODE_BLOCKS_OFFSET + 6, 0)?;
        put_u32(raw, INODE_BLOCKS_OFFSET + 8, 0)?;
        for byte in raw[INODE_BLOCKS_OFFSET + 12..INODE_BLOCKS_OFFSET + 60].iter_mut() {
            *byte = 0;
        }
        Ok(())
    }

    /// Reads an extent header as (entries, maximum, depth).
    fn extent_header(&self, bytes: &[u8], offset: usize) -> Result<(u16, u16, u16), &'static str> {
        if u16_at(bytes, offset)? != EXTENT_MAGIC {
            return Err("ext4 extent header magic mismatch");
        }
        let entries = u16_at(bytes, offset + 2)?;
        let max = u16_at(bytes, offset + 4)?;
        let depth = u16_at(bytes, offset + 6)?;
        let capacity =
            bytes.len().saturating_sub(offset + EXTENT_HEADER_BYTES) / EXTENT_ENTRY_BYTES;
        if entries > max || max as usize > capacity || depth > EXTENT_MAX_DEPTH {
            return Err("ext4 extent header is invalid");
        }
        Ok((entries, max, depth))
    }

    /// Reads a leaf extent as (first logical block, length, first block, unwritten).
    fn extent_entry(
        &self,
        bytes: &[u8],
        offset: usize,
    ) -> Result<(u32, u32, u32, bool), &'static str> {
        let logical = u32_at(bytes, offset)?;
        let raw_length = u16_at(bytes, offset + 4)?;
        if u16_at(bytes, offset + 6)? != 0 {
            return Err("ext4 extent above 2^32 blocks is not supported");
        }
        let physical = u32_at(bytes, offset + 8)?;
        let unwritten = raw_length > EXTENT_MAX_LENGTH as u16;
        let length = if raw_length == 0 {
            EXTENT_MAX_LENGTH
        } else if unwritten {
            (raw_length - EXTENT_MAX_LENGTH as u16) as u32
        } else {
            raw_length as u32
        };
        if physical == 0
            || physical as u64 + length as u64 > self.blocks_count as u64
            || logical.checked_add(length).is_none()
        {
            return Err("ext4 extent points outside the volume");
        }
        Ok((logical, length, physical, unwritten))
    }

    /// How many entries fit in one extent node.
    fn extent_max_entries(&self) -> u16 {
        let tail = if self.has_metadata_csum {
            EXTENT_TAIL_BYTES
        } else {
            0
        };
        ((self.block_size - EXTENT_HEADER_BYTES - tail) / EXTENT_ENTRY_BYTES) as u16
    }

    fn extent_leaf_lookup(
        &self,
        bytes: &[u8],
        entries: u16,
        logical: u32,
    ) -> Result<Option<(u32, bool)>, &'static str> {
        for index in 0..entries as usize {
            let at = EXTENT_HEADER_BYTES + index * EXTENT_ENTRY_BYTES;
            let (start, length, physical, unwritten) = self.extent_entry(bytes, at)?;
            if logical < start {
                return Ok(None);
            }
            if logical >= start.saturating_add(length) {
                continue;
            }
            return Ok(Some((physical + (logical - start), unwritten)));
        }
        Ok(None)
    }

    /// Maps one logical block of an extent-tree inode to (block, unwritten).
    fn extent_map(&self, inode: &Inode, logical: u32) -> Result<Option<(u32, bool)>, &'static str> {
        let mut node = inode.raw[INODE_BLOCKS_OFFSET..INODE_BLOCKS_OFFSET + 60].to_vec();
        let (mut entries, _, mut depth) = self.extent_header(&node, 0)?;
        while depth > 0 {
            let mut child = None;
            for index in 0..entries as usize {
                let at = EXTENT_HEADER_BYTES + index * EXTENT_ENTRY_BYTES;
                if u32_at(&node, at)? > logical {
                    break;
                }
                if u16_at(&node, at + 8)? != 0 {
                    return Err("ext4 extent index above 4 GiB is not supported");
                }
                child = Some(u32_at(&node, at + 4)?);
            }
            let Some(block) = child else {
                return Ok(None);
            };
            if block == 0 || block >= self.blocks_count {
                return Err("ext4 extent index points outside the volume");
            }
            node = self.read_block(block)?;
            let (next_entries, _, next_depth) = self.extent_header(&node, 0)?;
            if next_depth + 1 != depth {
                return Err("ext4 extent tree depth is inconsistent");
            }
            entries = next_entries;
            depth = next_depth;
        }
        self.extent_leaf_lookup(&node, entries, logical)
    }

    fn extent_block(&self, inode: &Inode, logical: u32) -> Result<Option<u32>, &'static str> {
        Ok(self.extent_map(inode, logical)?.map(|(block, _)| block))
    }

    #[allow(clippy::type_complexity)] // (node, its block, depth)
    /// Nodes from the inode root down to the leaf that covers `logical`.
    fn extent_path(
        &self,
        inode: &Inode,
        logical: u32,
    ) -> Result<Vec<(Vec<u8>, Option<u32>, u16)>, &'static str> {
        let mut path = Vec::new();
        let root = inode.raw[INODE_BLOCKS_OFFSET..INODE_BLOCKS_OFFSET + 60].to_vec();
        let (mut entries, _, mut depth) = self.extent_header(&root, 0)?;
        path.push((root.clone(), None, depth));
        let mut node = root;
        while depth > 0 {
            let mut chosen: Option<usize> = None;
            for index in 0..entries as usize {
                if u32_at(&node, EXTENT_HEADER_BYTES + index * EXTENT_ENTRY_BYTES)? <= logical {
                    chosen = Some(index);
                }
            }
            let index = chosen.unwrap_or(0);
            let at = EXTENT_HEADER_BYTES + index * EXTENT_ENTRY_BYTES;
            let block = u32_at(&node, at + 4)?;
            if block == 0 || block >= self.blocks_count {
                return Err("ext4 extent index points outside the volume");
            }
            node = self.read_block(block)?;
            let (next_entries, _, next_depth) = self.extent_header(&node, 0)?;
            if next_depth + 1 != depth {
                return Err("ext4 extent tree depth is inconsistent");
            }
            entries = next_entries;
            depth = next_depth;
            path.push((node.clone(), Some(block), depth));
        }
        Ok(path)
    }

    fn store_extent_node(
        &self,
        inode: &mut Inode,
        block: Option<u32>,
        bytes: &[u8],
    ) -> Result<(), &'static str> {
        match block {
            Some(block) => {
                let mut sealed = bytes.to_vec();
                self.seal_extent_block(inode, &mut sealed)?;
                self.write_block(block, &sealed)
            }
            None => {
                inode.raw[INODE_BLOCKS_OFFSET..INODE_BLOCKS_OFFSET + 60].copy_from_slice(bytes);
                Ok(())
            }
        }
    }

    /// Inserts one index entry, adding a level above a full root when needed.
    fn insert_index_entry(
        &self,
        inode: &mut Inode,
        parents: &[(Vec<u8>, Option<u32>, u16)],
        key: u32,
        block: u32,
    ) -> Result<(), &'static str> {
        let Some((node, node_block, depth)) = parents.last() else {
            return Err("ext4 extent tree has no parent for a split");
        };
        let (entries, maximum, _) = self.extent_header(node, 0)?;
        if entries < maximum {
            let mut updated = node.clone();
            let count = entries as usize;
            let mut position = count;
            for index in 0..count {
                if u32_at(&updated, EXTENT_HEADER_BYTES + index * EXTENT_ENTRY_BYTES)? > key {
                    position = index;
                    break;
                }
            }
            let start = EXTENT_HEADER_BYTES + position * EXTENT_ENTRY_BYTES;
            let end = EXTENT_HEADER_BYTES + count * EXTENT_ENTRY_BYTES;
            updated.copy_within(start..end, start + EXTENT_ENTRY_BYTES);
            put_u32(&mut updated, start, key)?;
            put_u32(&mut updated, start + 4, block)?;
            put_u16(&mut updated, start + 8, 0)?;
            put_u16(&mut updated, start + 10, 0)?;
            put_u16(&mut updated, 2, count as u16 + 1)?;
            return self.store_extent_node(inode, *node_block, &updated);
        }
        if node_block.is_some() || *depth < 1 {
            return Err("ext4 extent index node is full");
        }
        // The root is full: park its entries in a new block and put a new root above them.
        let parked = self.allocate_block()?;
        let mut moved = vec![0u8; self.block_size];
        put_u16(&mut moved, 0, EXTENT_MAGIC)?;
        put_u16(&mut moved, 2, entries)?;
        put_u16(&mut moved, 4, self.extent_max_entries())?;
        put_u16(&mut moved, 6, *depth)?;
        let used = EXTENT_HEADER_BYTES + entries as usize * EXTENT_ENTRY_BYTES;
        moved[EXTENT_HEADER_BYTES..used].copy_from_slice(&node[EXTENT_HEADER_BYTES..used]);
        self.seal_extent_block(inode, &mut moved)?;
        self.write_block(parked, &moved)?;
        self.add_inode_sectors(inode, 1)?;
        let first = u32_at(&moved, EXTENT_HEADER_BYTES)?;
        let mut root = vec![0u8; 60];
        put_u16(&mut root, 0, EXTENT_MAGIC)?;
        put_u16(&mut root, 2, 1)?;
        put_u16(&mut root, 4, 4)?;
        put_u16(&mut root, 6, *depth + 1)?;
        put_u32(&mut root, EXTENT_HEADER_BYTES, first)?;
        put_u32(&mut root, EXTENT_HEADER_BYTES + 4, parked)?;
        put_u16(&mut root, EXTENT_HEADER_BYTES + 8, 0)?;
        put_u16(&mut root, EXTENT_HEADER_BYTES + 10, 0)?;
        inode.raw[INODE_BLOCKS_OFFSET..INODE_BLOCKS_OFFSET + 60].copy_from_slice(&root);
        let nested = vec![(root, None, *depth + 1), (moved, Some(parked), *depth)];
        self.insert_index_entry(inode, &nested, key, block)
    }

    /// Adds one extent in logical order, splitting full leaves as needed.
    fn insert_extent(
        &self,
        inode: &mut Inode,
        logical: u32,
        length: u32,
        physical: u32,
    ) -> Result<(), &'static str> {
        if length == 0 || length > EXTENT_MAX_LENGTH {
            return Err("ext4 extent length is invalid");
        }
        let mut path = self.extent_path(inode, logical)?;
        let (leaf_entries, leaf_maximum, _) = self.extent_header(&path[path.len() - 1].0, 0)?;
        if leaf_entries >= leaf_maximum && path.len() == 1 {
            // The inode root holds four extents: move them into a leaf block and
            // leave a depth-1 index in the inode.
            let leaf = path[0].0.clone();
            let block = self.allocate_block()?;
            let mut grown = vec![0u8; self.block_size];
            put_u16(&mut grown, 0, EXTENT_MAGIC)?;
            put_u16(&mut grown, 2, leaf_entries)?;
            put_u16(&mut grown, 4, self.extent_max_entries())?;
            put_u16(&mut grown, 6, 0)?;
            let used = EXTENT_HEADER_BYTES + leaf_entries as usize * EXTENT_ENTRY_BYTES;
            grown[EXTENT_HEADER_BYTES..used].copy_from_slice(&leaf[EXTENT_HEADER_BYTES..used]);
            self.seal_extent_block(inode, &mut grown)?;
            self.write_block(block, &grown)?;
            self.add_inode_sectors(inode, 1)?;
            let first = u32_at(&grown, EXTENT_HEADER_BYTES)?;
            let mut root = vec![0u8; 60];
            put_u16(&mut root, 0, EXTENT_MAGIC)?;
            put_u16(&mut root, 2, 1)?;
            put_u16(&mut root, 4, 4)?;
            put_u16(&mut root, 6, 1)?;
            put_u32(&mut root, EXTENT_HEADER_BYTES, first)?;
            put_u32(&mut root, EXTENT_HEADER_BYTES + 4, block)?;
            put_u16(&mut root, EXTENT_HEADER_BYTES + 8, 0)?;
            put_u16(&mut root, EXTENT_HEADER_BYTES + 10, 0)?;
            inode.raw[INODE_BLOCKS_OFFSET..INODE_BLOCKS_OFFSET + 60].copy_from_slice(&root);
            path = self.extent_path(inode, logical)?;
        }
        let (leaf_entries, leaf_maximum, _) = self.extent_header(&path[path.len() - 1].0, 0)?;
        if leaf_entries >= leaf_maximum {
            let (leaf, _, _) = &path[path.len() - 1];
            let count = leaf_entries as usize;
            let keep = count / 2;
            let mut new_leaf = vec![0u8; self.block_size];
            put_u16(&mut new_leaf, 0, EXTENT_MAGIC)?;
            put_u16(&mut new_leaf, 2, (count - keep) as u16)?;
            put_u16(&mut new_leaf, 4, self.extent_max_entries())?;
            put_u16(&mut new_leaf, 6, 0)?;
            let from = EXTENT_HEADER_BYTES + keep * EXTENT_ENTRY_BYTES;
            let to = EXTENT_HEADER_BYTES + count * EXTENT_ENTRY_BYTES;
            let moved = (count - keep) * EXTENT_ENTRY_BYTES;
            new_leaf[EXTENT_HEADER_BYTES..EXTENT_HEADER_BYTES + moved]
                .copy_from_slice(&leaf[from..to]);
            let first = u32_at(&new_leaf, EXTENT_HEADER_BYTES)?;
            let mut shrunk = leaf.clone();
            put_u16(&mut shrunk, 2, keep as u16)?;
            let clear_from = EXTENT_HEADER_BYTES + keep * EXTENT_ENTRY_BYTES;
            let clear_to = EXTENT_HEADER_BYTES + leaf_maximum as usize * EXTENT_ENTRY_BYTES;
            for byte in shrunk[clear_from..clear_to].iter_mut() {
                *byte = 0;
            }
            // The parent has to accept the new leaf before either leaf is rewritten.
            let split_block = self.allocate_block()?;
            let parents = &path[..path.len() - 1];
            if let Err(error) = self.insert_index_entry(inode, parents, first, split_block) {
                self.free_block(split_block)?;
                return Err(error);
            }
            self.seal_extent_block(inode, &mut new_leaf)?;
            self.write_block(split_block, &new_leaf)?;
            let leaf_block = path[path.len() - 1].1;
            self.store_extent_node(inode, leaf_block, &shrunk)?;
            self.add_inode_sectors(inode, 1)?;
            path = self.extent_path(inode, logical)?;
        }
        let leaf_block = path[path.len() - 1].1;
        let mut leaf = path[path.len() - 1].0.clone();
        let count = u16_at(&leaf, 2)? as usize;
        let mut position = count;
        for index in 0..count {
            if u32_at(&leaf, EXTENT_HEADER_BYTES + index * EXTENT_ENTRY_BYTES)? > logical {
                position = index;
                break;
            }
        }
        let start = EXTENT_HEADER_BYTES + position * EXTENT_ENTRY_BYTES;
        let end = EXTENT_HEADER_BYTES + count * EXTENT_ENTRY_BYTES;
        leaf.copy_within(start..end, start + EXTENT_ENTRY_BYTES);
        put_u32(&mut leaf, start, logical)?;
        put_u16(&mut leaf, start + 4, length as u16)?;
        put_u16(&mut leaf, start + 6, 0)?;
        put_u32(&mut leaf, start + 8, physical)?;
        put_u16(&mut leaf, 2, count as u16 + 1)?;
        self.store_extent_node(inode, leaf_block, &leaf)
    }

    /// Extends the extent that ends at `previous` when it is physically contiguous.
    fn extend_extent(
        &self,
        inode: &mut Inode,
        previous: u32,
        physical: u32,
    ) -> Result<bool, &'static str> {
        let path = self.extent_path(inode, previous)?;
        let (leaf, leaf_block, _) = &path[path.len() - 1];
        let (entries, _, _) = self.extent_header(leaf, 0)?;
        let mut updated = leaf.clone();
        for index in 0..entries as usize {
            let at = EXTENT_HEADER_BYTES + index * EXTENT_ENTRY_BYTES;
            let (start, length, first, unwritten) = self.extent_entry(&updated, at)?;
            if previous < start || previous >= start.saturating_add(length) {
                continue;
            }
            if unwritten
                || start + length != previous + 1
                || length >= EXTENT_MAX_LENGTH
                || first + length != physical
            {
                return Ok(false);
            }
            put_u16(&mut updated, at + 4, (length + 1) as u16)?;
            self.store_extent_node(inode, *leaf_block, &updated)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Turns an unwritten extent that covers `logical` into a written one.
    fn mark_extent_written(&self, inode: &mut Inode, logical: u32) -> Result<(), &'static str> {
        let path = self.extent_path(inode, logical)?;
        let (leaf, leaf_block, _) = &path[path.len() - 1];
        let (entries, _, _) = self.extent_header(leaf, 0)?;
        let mut updated = leaf.clone();
        for index in 0..entries as usize {
            let at = EXTENT_HEADER_BYTES + index * EXTENT_ENTRY_BYTES;
            let (start, length, _, unwritten) = self.extent_entry(&updated, at)?;
            if logical < start || logical >= start.saturating_add(length) {
                continue;
            }
            if !unwritten {
                return Ok(());
            }
            put_u16(&mut updated, at + 4, length as u16)?;
            return self.store_extent_node(inode, *leaf_block, &updated);
        }
        Err("ext4 extent for the block was not found")
    }

    fn allocate_extent_block(&self, inode: &mut Inode, logical: u32) -> Result<u32, &'static str> {
        if let Some((block, unwritten)) = self.extent_map(inode, logical)? {
            if unwritten {
                self.mark_extent_written(inode, logical)?;
            }
            return Ok(block);
        }
        let physical = self.allocate_block()?;
        let linked = match logical.checked_sub(1) {
            Some(previous) => self.extend_extent(inode, previous, physical),
            None => Ok(false),
        }
        .and_then(|extended| {
            if extended {
                Ok(())
            } else {
                self.insert_extent(inode, logical, 1, physical)
            }
        });
        if let Err(error) = linked {
            self.free_block(physical)?;
            return Err(error);
        }
        self.add_inode_sectors(inode, 1)?;
        Ok(physical)
    }

    fn free_extent_tree(&self, inode: &mut Inode) -> Result<(), &'static str> {
        let root = inode.raw[INODE_BLOCKS_OFFSET..INODE_BLOCKS_OFFSET + 60].to_vec();
        let (entries, _, depth) = self.extent_header(&root, 0)?;
        if depth == 0 {
            for index in 0..entries as usize {
                let (_, length, physical, _) =
                    self.extent_entry(&root, EXTENT_HEADER_BYTES + index * EXTENT_ENTRY_BYTES)?;
                for block in 0..length {
                    self.free_block(physical + block)?;
                }
            }
        } else {
            self.free_extent_node(&root, depth)?;
        }
        let mut empty = vec![0u8; 60];
        put_u16(&mut empty, 0, EXTENT_MAGIC)?;
        put_u16(&mut empty, 4, 4)?;
        inode.raw[INODE_BLOCKS_OFFSET..INODE_BLOCKS_OFFSET + 60].copy_from_slice(&empty);
        inode.blocks = [0; 15];
        Ok(())
    }

    fn free_extent_node(&self, node: &[u8], depth: u16) -> Result<(), &'static str> {
        let (entries, _, _) = self.extent_header(node, 0)?;
        for index in 0..entries as usize {
            let at = EXTENT_HEADER_BYTES + index * EXTENT_ENTRY_BYTES;
            let block = u32_at(node, at + 4)?;
            if block == 0 || block >= self.blocks_count {
                return Err("ext4 extent index points outside the volume");
            }
            if depth == 1 {
                let leaf = self.read_block(block)?;
                let (leaf_entries, _, leaf_depth) = self.extent_header(&leaf, 0)?;
                if leaf_depth != 0 {
                    return Err("ext4 extent tree depth is inconsistent");
                }
                for entry in 0..leaf_entries as usize {
                    let (_, length, physical, _) =
                        self.extent_entry(&leaf, EXTENT_HEADER_BYTES + entry * EXTENT_ENTRY_BYTES)?;
                    for logical in 0..length {
                        self.free_block(physical + logical)?;
                    }
                }
            } else {
                let child = self.read_block(block)?;
                if self.extent_header(&child, 0)?.2 != depth - 1 {
                    return Err("ext4 extent tree depth is inconsistent");
                }
                self.free_extent_node(&child, depth - 1)?;
            }
            self.free_block(block)?;
        }
        Ok(())
    }

    /// Reads one block of file data; holes and unwritten extents read as zeros.
    fn read_file_block(
        &self,
        inode: &Inode,
        logical: usize,
    ) -> Result<Option<Vec<u8>>, &'static str> {
        if self.inode_uses_extents(inode) {
            return match self.extent_map(inode, logical as u32)? {
                Some((block, false)) => Ok(Some(self.read_block(block)?)),
                _ => Ok(None),
            };
        }
        match self.existing_data_block(inode, logical)? {
            Some(block) => Ok(Some(self.read_block(block)?)),
            None => Ok(None),
        }
    }

    fn allocate_data_block(&self, inode: &mut Inode, logical: usize) -> Result<u32, &'static str> {
        if self.inode_uses_extents(inode) {
            return self.allocate_extent_block(inode, logical as u32);
        }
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
        self.linearize_directory(directory)?;
        let limit = self.block_size - self.directory_tail();
        let block_count = directory.size.div_ceil(self.block_size as u64) as usize;
        for logical in 0..block_count {
            let block_number = self.block_for_inode(directory, logical)?;
            let mut block = self.read_block(block_number)?;
            let mut offset = 0usize;
            while offset < limit {
                let record_length = u16_at(&block, offset + 4)? as usize;
                let name_length = if self.has_file_type {
                    block[offset + 6] as usize
                } else {
                    u16_at(&block, offset + 6)? as usize
                };
                if record_length < DIRECTORY_HEADER_SIZE
                    || offset + record_length > limit
                    || name_length > record_length - DIRECTORY_HEADER_SIZE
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
                    self.seal_directory_block(directory, &mut block)?;
                    self.write_block(block_number, &block)?;
                    return Ok(());
                }
                offset += record_length;
            }
        }

        let block_number = self.allocate_data_block(directory, block_count)?;
        let limit = self.block_size - self.directory_tail();
        let mut block = vec![0u8; self.block_size];
        put_u32(&mut block, 0, number)?;
        put_u16(&mut block, 4, limit as u16)?;
        if self.has_file_type {
            block[6] = name.len() as u8;
            block[7] = file_type;
        } else {
            put_u16(&mut block, 6, name.len() as u16)?;
        }
        block[DIRECTORY_HEADER_SIZE..DIRECTORY_HEADER_SIZE + name.len()]
            .copy_from_slice(name.as_bytes());
        self.seal_directory_block(directory, &mut block)?;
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
        let bitmap_block = self.group_block_bitmap(&descriptor)?;
        let mut bitmap = self.read_block(bitmap_block)?;
        let byte = bitmap
            .get_mut(bit >> 3)
            .ok_or("ext2 block bitmap is too small")?;
        let mask = 1u8 << (bit & 7);
        if *byte & mask == 0 {
            return Err("ext2 block is already free");
        }
        *byte &= !mask;
        self.store_block_bitmap(&mut descriptor, bitmap_block, &bitmap)?;
        let free = self
            .group_free_blocks(&descriptor)?
            .checked_add(1)
            .ok_or("ext2 group free-block counter overflow")?;
        self.set_group_free_blocks(&mut descriptor, free)?;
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
        let bitmap_block = self.group_inode_bitmap(&descriptor)?;
        let mut bitmap = self.read_block(bitmap_block)?;
        let byte = bitmap
            .get_mut(bit >> 3)
            .ok_or("ext2 inode bitmap is too small")?;
        let mask = 1u8 << (bit & 7);
        if *byte & mask == 0 {
            return Err("ext2 inode is already free");
        }
        *byte &= !mask;
        self.store_inode_bitmap(&mut descriptor, bitmap_block, &bitmap)?;
        let free = self
            .group_free_inodes(&descriptor)?
            .checked_add(1)
            .ok_or("ext2 group free-inode counter overflow")?;
        self.set_group_free_inodes(&mut descriptor, free)?;
        if directory {
            let used = self
                .group_used_dirs(&descriptor)?
                .checked_sub(1)
                .ok_or("ext2 used-directory counter underflow")?;
            self.set_group_used_dirs(&mut descriptor, used)?;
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
        } else if self.inode_uses_extents(inode) {
            self.free_extent_tree(inode)?;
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
        let limit = self.block_size - self.directory_tail();
        let block_count = directory.size.div_ceil(self.block_size as u64) as usize;
        for logical in 0..block_count {
            let block_number = self.block_for_inode(directory, logical)?;
            let mut block = self.read_block(block_number)?;
            let mut offset = 0usize;
            let mut previous: Option<(usize, usize)> = None;
            while offset < limit {
                let record_length = u16_at(&block, offset + 4)? as usize;
                if record_length < DIRECTORY_HEADER_SIZE
                    || record_length & 3 != 0
                    || offset + record_length > limit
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
                    self.seal_directory_block(directory, &mut block)?;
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
        self.linearize_directory(&mut parent)?;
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
        self.init_inode_extra(&mut inode.raw)?;
        if target.len() <= 60 {
            inode.raw[40..40 + target.len()].copy_from_slice(target.as_bytes());
        } else {
            self.init_inode_blocks(&mut inode.raw)?;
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
        let inode = self.lookup(path)?;
        if inode.mode & EXT2_S_IFMT != EXT2_S_IFLNK {
            return Err("ext2 path is not a symbolic link");
        }
        self.replace_inode_data(&inode, target.as_bytes(), target.len() <= 60)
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
        self.init_inode_blocks(&mut raw)?;
        put_u16(&mut raw, 26, 2)?;
        put_u32(&mut raw, 4, self.block_size as u32)?;
        let mut inode = Inode {
            number,
            mode,
            size: self.block_size as u64,
            blocks: [0; 15],
            raw,
        };
        self.init_inode_extra(&mut inode.raw)?;
        let data_block = self.allocate_data_block(&mut inode, 0)?;
        let limit = self.block_size - self.directory_tail();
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
        put_u16(&mut block, 16, (limit - 12) as u16)?;
        if self.has_file_type {
            block[18] = 2;
            block[19] = 2;
        } else {
            put_u16(&mut block, 18, 2)?;
        }
        block[20..22].copy_from_slice(b"..");
        self.seal_directory_block(&inode, &mut block)?;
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
        self.init_inode_blocks(&mut raw)?;
        put_u16(&mut raw, 24, 0)?;
        put_u16(&mut raw, 26, 1)?;
        let mut inode = Inode {
            number,
            mode: EXT2_S_IFREG | (permissions & 0o777),
            size: 0,
            blocks: [0; 15],
            raw,
        };
        self.init_inode_extra(&mut inode.raw)?;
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
        if self.inode_uses_extents(inode) {
            let block = self.extent_block(inode, logical as u32)?;
            return Ok(block);
        }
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
        if inode.size > crate::mm::usable_bytes() {
            return Err("ext2 file does not fit in memory");
        }
        let mut result = Vec::new();
        result
            .try_reserve_exact(size)
            .map_err(|_| "ext2 file does not fit in memory")?;
        result.resize(size, 0);
        let mut copied = 0usize;
        while copied < size {
            let logical = copied / self.block_size;
            let within = copied % self.block_size;
            let count = (self.block_size - within).min(size - copied);
            if let Some(block) = self.read_file_block(inode, logical)? {
                result[copied..copied + count].copy_from_slice(&block[within..within + count]);
            }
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
            if name == JOURNAL_NAME {
                continue;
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
                    import_owner(&path, &child.raw, child.mode)?;
                    imported += self.import_directory(child_number, &path, depth + 1, visited)?;
                }
                EXT2_S_IFREG => {
                    let bytes = self.read_inode_file(&child)?;
                    iron_core::vfs::with(|tree| {
                        tree.write_file(&path, &bytes, (child.mode & 0o7777) as u32)
                    })
                    .ok_or("VFS is not initialized")?
                    .map_err(|_| "could not import file into VFS")?;
                    import_owner(&path, &child.raw, child.mode)?;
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

    /// Copies the ext2 namespace to `/mnt` in the in-memory VFS. From that
    /// moment the mount is live: the sync thread persists every later change,
    /// and `sync_vfs_files` stays available as a full explicit pass.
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
            if name == JOURNAL_NAME {
                continue;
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

    /// Persists the whole `/mnt` namespace into ext2, deleting names that no
    /// longer exist. The live mount calls the same per-path writer, so this is
    /// only the explicit `sync-ext2` escape hatch.
    pub fn sync_vfs_files(&self) -> Result<usize, &'static str> {
        let current = snapshot_mnt()?;
        let mut existing_paths = Vec::new();
        self.collect_ext2_paths(2, "", 0, &mut Vec::new(), &mut existing_paths)?;
        let mut changes = Vec::new();
        let mut stale: Vec<&String> = existing_paths
            .iter()
            .filter(|path| !current.contains_key(*path))
            .collect();
        stale.sort_by_key(|path| core::cmp::Reverse(path_depth(path.as_str())));
        changes.extend(
            stale
                .into_iter()
                .map(|path| LiveChange::Remove(path.clone())),
        );
        let mut paths: Vec<&String> = current.keys().filter(|path| !path.is_empty()).collect();
        paths.sort_by_key(|path| path_depth(path.as_str()));
        changes.extend(
            paths
                .into_iter()
                .map(|path| LiveChange::Write(path.clone())),
        );
        self.apply_live_changes(&changes)
    }

    /// Replaces the content of a regular file. A crash or a full disk leaves
    /// either the old or the new content, never neither.
    pub fn write_existing_file(&self, path: &str, data: &[u8]) -> Result<(), &'static str> {
        let inode = self.lookup(path)?;
        if inode.mode & EXT2_S_IFMT != EXT2_S_IFREG {
            return Err("ext2 path is not a regular file");
        }
        self.replace_inode_data(&inode, data, false)
    }

    /// Writes `data` to new blocks, switches the inode to them and only then
    /// frees the old ones. `inline` stores a fast symlink inside the inode.
    fn replace_inode_data(
        &self,
        old: &Inode,
        data: &[u8],
        inline: bool,
    ) -> Result<(), &'static str> {
        let mut new = old.clone();
        new.blocks = [0; 15];
        new.raw[INODE_BLOCKS_OFFSET..INODE_BLOCKS_OFFSET + 60].fill(0);
        put_u32(&mut new.raw, 28, 0)?;
        if new.raw.len() >= 118 {
            put_u16(&mut new.raw, 116, 0)?;
        }
        if inline {
            new.raw[INODE_BLOCKS_OFFSET..INODE_BLOCKS_OFFSET + data.len()].copy_from_slice(data);
            new.size = data.len() as u64;
            put_u32(&mut new.raw, 4, data.len() as u32)?;
        } else {
            if self.inode_uses_extents(old) {
                self.init_inode_blocks(&mut new.raw)?;
            }
            if let Err(error) = self.write_inode_data(&mut new, data) {
                self.free_inode_blocks(&mut new)?;
                return Err(error);
            }
        }
        self.flush()?;
        self.write_inode(&new)?;
        self.flush()?;
        self.free_inode_blocks(&mut old.clone())
    }

    pub fn flush(&self) -> Result<(), &'static str> {
        crate::block_cache::flush()
    }
}

/// One difference between `/mnt` and the last snapshot.
enum LiveChange {
    /// Name that no longer exists in the VFS (applied deepest first).
    Remove(String),
    /// Path that must be created or rewritten (applied shallowest first).
    Write(String),
}

/// Enough state to detect every mutation the VFS can make under `/mnt`:
/// directory timestamps, file size plus modification time, symlink targets.
#[derive(Clone, Debug, Eq, PartialEq)]
enum LiveSignature {
    Directory(u64),
    File(u64, u64),
    Symlink(String),
}

/// A VFS node read out of `/mnt` so the writer can reconcile it with ext2.
enum PersistedNode {
    Directory(u16),
    File(u16, Vec<u8>),
    Symlink(String),
}

fn path_depth(path: &str) -> usize {
    path.bytes().filter(|byte| *byte == b'/').count()
}

/// Reads the `/mnt` subtree into `path -> signature`. Paths are relative to the
/// mount point and the empty path is `/mnt` itself.
fn snapshot_mnt() -> Result<BTreeMap<String, LiveSignature>, &'static str> {
    iron_core::vfs::with(
        |tree| -> Result<BTreeMap<String, LiveSignature>, &'static str> {
            let root = tree
                .lookup(iron_core::vfs::ROOT, "/mnt", true)
                .map_err(|_| "/mnt is not present in the VFS")?;
            let root_stat = tree.stat(root).map_err(|_| "could not stat /mnt")?;
            let mut snapshot = BTreeMap::new();
            snapshot.insert(String::new(), LiveSignature::Directory(root_stat.modified));
            let mut queue = vec![(root, String::new(), 0usize)];
            while let Some((directory, prefix, level)) = queue.pop() {
                if level > 32 {
                    return Err("/mnt tree is too deep");
                }
                for entry in tree.entries(directory).map_err(|_| "could not list /mnt")? {
                    if entry.name == "." || entry.name == ".." || entry.name == JOURNAL_NAME {
                        continue;
                    }
                    let path = if prefix.is_empty() {
                        entry.name.clone()
                    } else {
                        alloc::format!("{prefix}/{}", entry.name)
                    };
                    let stat = tree
                        .stat(entry.ino)
                        .map_err(|_| "could not stat a VFS node")?;
                    match stat.mode & iron_core::vfs::S_IFMT {
                        iron_core::vfs::S_IFDIR => {
                            snapshot.insert(path.clone(), LiveSignature::Directory(stat.modified));
                            queue.push((entry.ino, path, level + 1));
                        }
                        iron_core::vfs::S_IFREG => {
                            snapshot.insert(path, LiveSignature::File(stat.size, stat.modified));
                        }
                        iron_core::vfs::S_IFLNK => {
                            let target = tree
                                .readlink(entry.ino)
                                .map_err(|_| "could not read a VFS symlink")?;
                            snapshot.insert(path, LiveSignature::Symlink(target.to_string()));
                        }
                        _ => {}
                    }
                }
            }
            Ok(snapshot)
        },
    )
    .ok_or("VFS is not initialized")?
}

/// Differences that turn `previous` into `current`: removals deepest first so
/// directories empty before they go, writes shallowest first so parents exist.
fn plan_changes(
    current: &BTreeMap<String, LiveSignature>,
    previous: Option<&BTreeMap<String, LiveSignature>>,
) -> Vec<LiveChange> {
    let empty = BTreeMap::new();
    let previous = previous.unwrap_or(&empty);
    let mut removed: Vec<&String> = previous
        .keys()
        .filter(|path| !path.is_empty() && !current.contains_key(*path))
        .collect();
    removed.sort_by_key(|path| core::cmp::Reverse(path_depth(path.as_str())));
    let mut written: Vec<&String> = Vec::new();
    for (path, signature) in current {
        if !path.is_empty() && previous.get(path) != Some(signature) {
            written.push(path);
        }
    }
    written.sort_by_key(|path| path_depth(path.as_str()));
    let mut changes: Vec<LiveChange> = removed
        .into_iter()
        .map(|path| LiveChange::Remove(path.clone()))
        .collect();
    changes.extend(
        written
            .into_iter()
            .map(|path| LiveChange::Write(path.clone())),
    );
    changes
}

/// Background writer of the live mount. It runs until the mount that spawned it
/// is replaced or unmounted, and leaves a warning on the serial line if a pass
/// fails so the next one can retry the same changes.
fn live_sync_thread(generation: usize) {
    loop {
        iron_core::sched::sleep_ms(LIVE_SYNC_INTERVAL_MS);
        if LIVE_GENERATION.load(Ordering::Relaxed) != generation as u64 {
            return;
        }
        if let Err(message) = poll_live_sync() {
            crate::disk::say("[WARN] ext2 live sync: ");
            crate::disk::say(message);
            crate::disk::say("\n");
        }
    }
}

impl Ext2 {
    /// Makes one path below `/mnt` (relative to the mount point) match the VFS:
    /// creates it, overwrites it, replaces it when its type changed or removes
    /// it when it disappeared. The caller orders the calls.
    pub fn persist_path(&self, relative: &str) -> Result<(), &'static str> {
        self.persist_content(relative)?;
        self.persist_owner(relative)
    }

    /// Writes a `/mnt` entry's owner to its inode. It is a single inode write
    /// after the content, so a crash leaves the entry root's, never more open.
    fn persist_owner(&self, relative: &str) -> Result<(), &'static str> {
        let path = alloc::format!("/mnt/{relative}");
        let stat = iron_core::vfs::with(|tree| {
            let ino = tree.lookup(iron_core::vfs::ROOT, &path, false).ok()?;
            tree.stat(ino).ok()
        })
        .flatten();
        let Some(stat) = stat else { return Ok(()) };
        // A link's own owner grants nothing, and `lookup` below would follow it.
        if stat.mode & iron_core::vfs::S_IFMT == iron_core::vfs::S_IFLNK {
            return Ok(());
        }
        let mut inode = self.lookup(&alloc::format!("/{relative}"))?;
        let halves = [(2, 120, stat.uid), (24, 122, stat.gid)];
        let mut changed = false;
        for (low, high, id) in halves {
            for (at, half) in [(low, id as u16), (high, (id >> 16) as u16)] {
                if u16_at(&inode.raw, at)? != half {
                    put_u16(&mut inode.raw, at, half)?;
                    changed = true;
                }
            }
        }
        if changed {
            if stat.uid != 0 || stat.gid != 0 {
                inode.mode &= !0o6000;
                put_u16(&mut inode.raw, 0, inode.mode)?;
            }
            self.write_inode(&inode)?;
        }
        Ok(())
    }

    fn persist_content(&self, relative: &str) -> Result<(), &'static str> {
        if relative.is_empty() {
            return Ok(());
        }
        let vfs_path = alloc::format!("/mnt/{relative}");
        let node = iron_core::vfs::with(|tree| -> Result<Option<PersistedNode>, &'static str> {
            let inode = match tree.lookup(iron_core::vfs::ROOT, &vfs_path, false) {
                Ok(inode) => inode,
                Err(_) => return Ok(None),
            };
            let stat = tree.stat(inode).map_err(|_| "could not stat a VFS node")?;
            let mut permissions = (stat.mode & 0o7777) as u16;
            if stat.uid != 0 || stat.gid != 0 {
                permissions &= 0o1777;
            }
            Ok(match stat.mode & iron_core::vfs::S_IFMT {
                iron_core::vfs::S_IFDIR => Some(PersistedNode::Directory(permissions)),
                iron_core::vfs::S_IFREG => {
                    let mut bytes = vec![0u8; stat.size as usize];
                    let count = tree
                        .read(inode, 0, &mut bytes)
                        .map_err(|_| "could not read a VFS file")?;
                    bytes.truncate(count);
                    Some(PersistedNode::File(permissions, bytes))
                }
                iron_core::vfs::S_IFLNK => Some(PersistedNode::Symlink(
                    tree.readlink(inode)
                        .map_err(|_| "could not read a VFS symlink")?
                        .to_string(),
                )),
                _ => None,
            })
        })
        .ok_or("VFS is not initialized")??;
        let full = alloc::format!("/{relative}");
        match node {
            None => {
                if self.lookup(&full).is_ok() {
                    self.remove_path(&full)?;
                }
            }
            Some(PersistedNode::Directory(permissions)) => match self.lookup(&full) {
                Ok(inode) if inode.mode & EXT2_S_IFMT == EXT2_S_IFDIR => {}
                Ok(_) => {
                    self.remove_path(&full)?;
                    self.create_directory(&full, permissions)?;
                }
                Err(_) => {
                    self.create_directory(&full, permissions)?;
                }
            },
            Some(PersistedNode::File(permissions, bytes)) => {
                if relative != JOURNAL_NAME && self.journal_file(relative, permissions, &bytes)? {
                    return Ok(());
                }
                match self.lookup(&full) {
                    Ok(inode) if inode.mode & EXT2_S_IFMT == EXT2_S_IFREG => {
                        self.write_existing_file(&full, &bytes)?;
                    }
                    Ok(_) => {
                        self.remove_path(&full)?;
                        self.create_file(&full, permissions, &bytes)?;
                    }
                    Err(_) => {
                        self.create_file(&full, permissions, &bytes)?;
                    }
                }
            }
            Some(PersistedNode::Symlink(target)) => match self.lookup(&full) {
                Ok(inode) if inode.mode & EXT2_S_IFMT == EXT2_S_IFLNK => {
                    self.replace_symlink(&full, &target)?;
                }
                Ok(_) => {
                    self.remove_path(&full)?;
                    self.create_symlink(&full, &target)?;
                }
                Err(_) => {
                    self.create_symlink(&full, &target)?;
                }
            },
        }
        Ok(())
    }

    fn apply_live_changes(&self, changes: &[LiveChange]) -> Result<usize, &'static str> {
        for change in changes {
            match change {
                LiveChange::Remove(path) => {
                    let full = alloc::format!("/{path}");
                    if self.lookup(&full).is_ok() {
                        self.remove_path(&full)?;
                    }
                }
                LiveChange::Write(path) => self.persist_path(path)?,
            }
        }
        self.flush()?;
        Ok(changes.len())
    }
}

/// One live-sync pass: compares `/mnt` with the previous snapshot and writes
/// only what changed. The snapshot is kept when the pass succeeds, so a failure
/// is retried instead of silently dropped.
pub fn poll_live_sync() -> Result<usize, &'static str> {
    // Held for the whole pass: `fsync` and the thread must not interleave.
    let guard = MOUNTED_EXT2.lock();
    let Some(filesystem) = guard.as_ref() else {
        return Ok(0);
    };
    let current = snapshot_mnt()?;
    let changes = plan_changes(&current, LIVE_SHADOW.lock().as_ref());
    if changes.is_empty() {
        return Ok(0);
    }
    let applied = filesystem.apply_live_changes(&changes)?;
    *LIVE_SHADOW.lock() = Some(current);
    Ok(applied)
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

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for byte in bytes {
        crc ^= *byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

/// Stable block list of the journal file.
struct Journal {
    blocks: Vec<u32>,
}

impl Ext2 {
    /// Returns the journal blocks, or `None` when the file does not exist or is
    /// not contiguous enough to be used.
    fn journal(&self) -> Result<Option<Journal>, &'static str> {
        let inode = match self.lookup(&alloc::format!("/{JOURNAL_NAME}")) {
            Ok(inode) => inode,
            Err(_) => return Ok(None),
        };
        if inode.mode & EXT2_S_IFMT != EXT2_S_IFREG {
            return Ok(None);
        }
        let mut blocks = Vec::new();
        for logical in 0..JOURNAL_BLOCKS {
            match self.existing_data_block(&inode, logical)? {
                Some(block) => blocks.push(block),
                None => break,
            }
        }
        if blocks.len() < 2 {
            return Ok(None);
        }
        Ok(Some(Journal { blocks }))
    }

    fn journal_payload_capacity(&self, journal: &Journal) -> usize {
        (journal.blocks.len() - 1) * self.block_size
    }

    fn read_journal_header(
        &self,
        journal: &Journal,
    ) -> Result<Option<JournalHeader>, &'static str> {
        let block = self.read_block(journal.blocks[0])?;
        if &block[..8] != JOURNAL_MAGIC {
            return Ok(None);
        }
        Ok(Some(JournalHeader {
            kind: block[8],
            state: block[9],
            path_len: u16_at(&block, 10)?,
            data_len: u32_at(&block, 12)?,
            crc: u32_at(&block, 16)?,
            permissions: u16_at(&block, 20)?,
        }))
    }

    fn write_journal_header(
        &self,
        journal: &Journal,
        header: &JournalHeader,
    ) -> Result<(), &'static str> {
        let mut block = vec![0u8; self.block_size];
        block[..8].copy_from_slice(JOURNAL_MAGIC);
        block[8] = header.kind;
        block[9] = header.state;
        put_u16(&mut block, 10, header.path_len)?;
        put_u32(&mut block, 12, header.data_len)?;
        put_u32(&mut block, 16, header.crc)?;
        put_u16(&mut block, 20, header.permissions)?;
        self.write_block(journal.blocks[0], &block)
    }

    fn write_journal_payload(&self, journal: &Journal, payload: &[u8]) -> Result<(), &'static str> {
        if payload.len() > self.journal_payload_capacity(journal) {
            return Err("journal payload exceeds its area");
        }
        for (index, block) in journal.blocks[1..].iter().enumerate() {
            let start = index * self.block_size;
            if start >= payload.len() {
                break;
            }
            let end = (start + self.block_size).min(payload.len());
            let mut buffer = vec![0u8; self.block_size];
            buffer[..end - start].copy_from_slice(&payload[start..end]);
            self.write_block(*block, &buffer)?;
        }
        Ok(())
    }

    fn read_journal_payload(
        &self,
        journal: &Journal,
        header: &JournalHeader,
    ) -> Result<Vec<u8>, &'static str> {
        let total = header.path_len as usize + header.data_len as usize;
        if total > self.journal_payload_capacity(journal) {
            return Err("journal record exceeds its area");
        }
        let mut payload = vec![0u8; total];
        let mut copied = 0usize;
        for block in &journal.blocks[1..] {
            if copied >= total {
                break;
            }
            let data = self.read_block(*block)?;
            let count = (total - copied).min(self.block_size);
            payload[copied..copied + count].copy_from_slice(&data[..count]);
            copied += count;
        }
        Ok(payload)
    }

    /// Applies one journal record to the file system. It is idempotent so a
    /// record can be replayed after a crash even if it had been applied.
    fn apply_record(&self, header: &JournalHeader, payload: &[u8]) -> Result<(), &'static str> {
        let path_len = header.path_len as usize;
        if path_len > payload.len() || path_len == 0 {
            return Err("journal record is truncated");
        }
        let path =
            core::str::from_utf8(&payload[..path_len]).map_err(|_| "journal path is not UTF-8")?;
        if path.contains("..")
            || path.starts_with('/')
            || path.split('/').any(|part| part.is_empty())
        {
            return Err("journal path is invalid");
        }
        let full = alloc::format!("/{path}");
        match header.kind {
            JOURNAL_WRITE => self.apply_file(&full, header.permissions, &payload[path_len..]),
            JOURNAL_REMOVE => {
                if self.lookup(&full).is_ok() {
                    self.remove_path(&full)?;
                }
                Ok(())
            }
            _ => Err("journal record kind is invalid"),
        }
    }

    fn ensure_parent(&self, full: &str) -> Result<(), &'static str> {
        let trimmed = full.trim_matches('/');
        let mut built = String::new();
        let mut parts = trimmed.split('/').peekable();
        while let Some(part) = parts.next() {
            if parts.peek().is_none() {
                break;
            }
            built.push('/');
            built.push_str(part);
            if self.lookup(&built).is_err() {
                self.create_directory(&built, 0o755)?;
            }
        }
        Ok(())
    }

    fn apply_file(&self, full: &str, permissions: u16, data: &[u8]) -> Result<(), &'static str> {
        match self.lookup(full) {
            Ok(inode) if inode.mode & EXT2_S_IFMT == EXT2_S_IFREG => {
                self.write_existing_file(full, data)
            }
            Ok(_) => {
                self.remove_path(full)?;
                self.ensure_parent(full)?;
                self.create_file(full, permissions, data)?;
                Ok(())
            }
            Err(_) => {
                self.ensure_parent(full)?;
                self.create_file(full, permissions, data)?;
                Ok(())
            }
        }
    }

    /// Writes one file through the journal: payload, committed header, flush,
    /// apply, checkpoint. A crash before the commit leaves the previous version
    /// untouched; a crash after it is replayed on the next mount.
    fn journal_record(
        &self,
        kind: u8,
        path: &str,
        permissions: u16,
        data: &[u8],
    ) -> Result<(), &'static str> {
        let journal = self.journal()?.ok_or("the journal is not available")?;
        let mut payload = Vec::with_capacity(path.len() + data.len());
        payload.extend_from_slice(path.as_bytes());
        payload.extend_from_slice(data);
        if payload.len() > self.journal_payload_capacity(&journal) {
            return Err("record exceeds the journal capacity");
        }
        self.write_journal_payload(&journal, &payload)?;
        let header = JournalHeader {
            kind,
            state: JOURNAL_COMMITTED,
            path_len: path.len() as u16,
            data_len: data.len() as u32,
            crc: crc32(&payload),
            permissions,
        };
        self.write_journal_header(&journal, &header)?;
        self.flush()?;
        self.apply_record(&header, &payload)?;
        self.write_journal_header(
            &journal,
            &JournalHeader {
                state: JOURNAL_EMPTY,
                ..header
            },
        )?;
        self.flush()
    }

    /// Journalled file update; `false` when the file does not fit and the caller
    /// must fall back to a direct write.
    fn journal_file(
        &self,
        relative: &str,
        permissions: u16,
        data: &[u8],
    ) -> Result<bool, &'static str> {
        let Some(journal) = self.journal()? else {
            return Ok(false);
        };
        if relative.len() + data.len() > self.journal_payload_capacity(&journal) {
            return Ok(false);
        }
        self.journal_record(JOURNAL_WRITE, relative, permissions, data)?;
        Ok(true)
    }

    /// Mount-time recovery: creates the journal on a volume that has none and
    /// replays the committed record left by a crash. Failures only disable the
    /// journal for this mount.
    pub fn prepare_journal(&self) -> Result<(), &'static str> {
        let journal = match self.journal()? {
            Some(journal) => journal,
            None => {
                let zeros = vec![0u8; JOURNAL_BLOCKS * self.block_size];
                self.create_file(&alloc::format!("/{JOURNAL_NAME}"), 0o600, &zeros)?;
                self.flush()?;
                self.journal()?.ok_or("the journal could not be created")?
            }
        };
        if let Some(header) = self.read_journal_header(&journal)?
            && header.state == JOURNAL_COMMITTED
        {
            let payload = self.read_journal_payload(&journal, &header)?;
            if crc32(&payload) != header.crc {
                return Err("journal record checksum mismatch");
            }
            self.apply_record(&header, &payload)?;
            self.flush()?;
        }
        self.write_journal_header(
            &journal,
            &JournalHeader {
                kind: 0,
                state: JOURNAL_EMPTY,
                path_len: 0,
                data_len: 0,
                crc: 0,
                permissions: 0,
            },
        )?;
        self.flush()
    }
}

/// Header of the single redo slot. All fields fit in the first 512-byte sector.
#[derive(Clone, Copy)]
struct JournalHeader {
    kind: u8,
    state: u8,
    path_len: u16,
    data_len: u32,
    crc: u32,
    permissions: u16,
}

/// Writers used by the concurrency test: they only mutate `/mnt` through the
/// VFS, exactly like user processes, while the live thread persists.
static STRESS_DONE: AtomicU64 = AtomicU64::new(0);
const STRESS_THREADS: usize = 3;
const STRESS_FILES: usize = 8;
const STRESS_SIZE: usize = 16 * 1024;

fn stress_writer(index: usize) {
    for file in 0..STRESS_FILES {
        let path = alloc::format!("/mnt/w{index}/f{file}.bin");
        let mut data = vec![0u8; STRESS_SIZE];
        for (offset, byte) in data.iter_mut().enumerate() {
            *byte = ((index * 31 + file * 17 + offset) & 0xff) as u8;
        }
        let _ = iron_core::vfs::with(|tree| tree.write_file(&path, &data, 0o644));
    }
    STRESS_DONE.fetch_add(1, Ordering::Relaxed);
}

fn stress_pattern(index: usize, file: usize, offset: usize) -> u8 {
    ((index * 31 + file * 17 + offset) & 0xff) as u8
}

/// Concurrency test: several kernel threads write different files under `/mnt`
/// at the same time while the live thread persists, and every byte is checked
/// afterwards against the pattern that thread wrote.
pub fn stress_test() -> Result<usize, &'static str> {
    if MOUNTED_EXT2.lock().is_some() {
        unmount_vfs()?;
    }
    mount_vfs()?;
    STRESS_DONE.store(0, Ordering::Relaxed);
    for index in 0..STRESS_THREADS {
        iron_core::sched::spawn("ext2-writer", stress_writer, index);
    }
    for _ in 0..100 {
        if STRESS_DONE.load(Ordering::Relaxed) == STRESS_THREADS as u64 {
            break;
        }
        iron_core::sched::sleep_ms(100);
    }
    if STRESS_DONE.load(Ordering::Relaxed) != STRESS_THREADS as u64 {
        return Err("concurrent writers did not finish");
    }
    let expected_files = STRESS_THREADS * STRESS_FILES;
    for _ in 0..100 {
        let persisted = {
            let guard = MOUNTED_EXT2.lock();
            guard.as_ref().is_some_and(|filesystem| {
                (0..STRESS_THREADS).all(|index| {
                    (0..STRESS_FILES).all(|file| {
                        let path = alloc::format!("/w{index}/f{file}.bin");
                        filesystem
                            .read_file(&path)
                            .map(|bytes| bytes.len() == STRESS_SIZE)
                            .unwrap_or(false)
                    })
                })
            })
        };
        if persisted {
            break;
        }
        iron_core::sched::sleep_ms(100);
    }
    {
        let guard = MOUNTED_EXT2.lock();
        let filesystem = guard.as_ref().ok_or("ext2 is not mounted")?;
        for index in 0..STRESS_THREADS {
            for file in 0..STRESS_FILES {
                let path = alloc::format!("/w{index}/f{file}.bin");
                let stored = filesystem.read_file(&path)?;
                if stored.len() != STRESS_SIZE
                    || stored
                        .iter()
                        .enumerate()
                        .any(|(offset, byte)| *byte != stress_pattern(index, file, offset))
                {
                    return Err("a concurrent file was not persisted intact");
                }
            }
        }
    }
    unmount_vfs()?;
    Ok(expected_files)
}

/// Multi-group test: a volume with many small block groups must allocate
/// across groups, build indirect trees and keep its counters correct.
pub fn multi_group_test() -> Result<(u32, usize), &'static str> {
    if MOUNTED_EXT2.lock().is_some() {
        unmount_vfs()?;
    }
    mount_vfs()?;
    let groups = {
        let guard = MOUNTED_EXT2.lock();
        guard.as_ref().ok_or("ext2 is not mounted")?.groups_count
    };
    if groups < 2 {
        return Err("the image has a single block group");
    }
    const SIZE: usize = 2 * 1024 * 1024 + 300 * 1024;
    let mut data = vec![0u8; SIZE];
    for (offset, byte) in data.iter_mut().enumerate() {
        *byte = ((offset * 13 + 5) & 0xff) as u8;
    }
    iron_core::vfs::with(|tree| tree.write_file("/mnt/big.bin", &data, 0o644))
        .ok_or("VFS is not initialized")?
        .map_err(|_| "could not write the multi-group file")?;
    iron_core::vfs::with(|tree| tree.write_file("/mnt/small.txt", b"IRON-MULTIGROUP\n", 0o644))
        .ok_or("VFS is not initialized")?
        .map_err(|_| "could not write the multi-group marker")?;
    let mut persisted = false;
    for _ in 0..120 {
        iron_core::sched::sleep_ms(100);
        persisted = {
            let guard = MOUNTED_EXT2.lock();
            guard
                .as_ref()
                .and_then(|filesystem| filesystem.read_file("/big.bin").ok())
                .is_some_and(|bytes| bytes.len() == SIZE)
        };
        if persisted {
            break;
        }
    }
    if !persisted {
        return Err("the live mount did not persist the multi-group file");
    }
    {
        let guard = MOUNTED_EXT2.lock();
        let filesystem = guard.as_ref().ok_or("ext2 is not mounted")?;
        let stored = filesystem.read_file("/big.bin")?;
        if stored != data {
            return Err("multi-group file contents are wrong");
        }
        let inode = filesystem.lookup("/big.bin")?;
        if inode.blocks[12] == 0 || inode.blocks[13] == 0 {
            return Err("the multi-group file has no indirect tree");
        }
        if filesystem.read_file("/small.txt")? != b"IRON-MULTIGROUP\n" {
            return Err("the multi-group marker is wrong");
        }
    }
    unmount_vfs()?;
    Ok((groups, SIZE))
}

/// Crash test writer: rewrites `/mnt/crash.bin` with numbered generations until
/// the harness kills the machine. Every generation is a complete, verifiable
/// file, so after a crash the volume must hold one of them intact.
pub fn crash_write_test() -> Result<u32, &'static str> {
    const SIZE: usize = 48 * 1024;
    if MOUNTED_EXT2.lock().is_some() {
        unmount_vfs()?;
    }
    mount_vfs()?;
    let mut generation = 0u32;
    while generation < 1_000_000 {
        generation = generation.wrapping_add(1);
        let header = alloc::format!("IRON-CRASH-{generation:08}\n");
        let mut data = vec![0u8; SIZE];
        data[..header.len()].copy_from_slice(header.as_bytes());
        data[header.len()..].fill((generation & 0xff) as u8);
        iron_core::vfs::with(|tree| tree.write_file("/mnt/crash.bin", &data, 0o644))
            .ok_or("VFS is not initialized")?
            .map_err(|_| "could not write the crash file")?;
        iron_core::sched::sleep_ms(20);
    }
    Ok(generation)
}

/// Verifies that the file left by a crashed writer is a complete generation.
pub fn crash_check_test() -> Result<u32, &'static str> {
    const SIZE: usize = 48 * 1024;
    if MOUNTED_EXT2.lock().is_some() {
        unmount_vfs()?;
    }
    mount_vfs()?;
    let bytes = iron_core::vfs::with(|tree| -> Option<Vec<u8>> {
        let inode = tree
            .lookup(iron_core::vfs::ROOT, "/mnt/crash.bin", false)
            .ok()?;
        let stat = tree.stat(inode).ok()?;
        let mut data = vec![0u8; stat.size as usize];
        let count = tree.read(inode, 0, &mut data).ok()?;
        data.truncate(count);
        Some(data)
    })
    .flatten()
    .ok_or("/mnt/crash.bin did not survive the crash")?;
    if bytes.len() != SIZE {
        return Err("the recovered crash file has the wrong length");
    }
    let decoded = core::str::from_utf8(&bytes[..20]).map_err(|_| "the crash header is not text")?;
    let digits = decoded
        .strip_prefix("IRON-CRASH-")
        .and_then(|rest| rest.strip_suffix('\n'))
        .ok_or("the crash header is malformed")?;
    let generation: u32 = digits
        .parse()
        .map_err(|_| "the generation is not a number")?;
    let expected = alloc::format!("IRON-CRASH-{generation:08}\n");
    if bytes[..expected.len()] != *expected.as_bytes() {
        return Err("the crash header does not match its generation");
    }
    let seed = (generation & 0xff) as u8;
    if bytes[expected.len()..].iter().any(|byte| *byte != seed) {
        return Err("the recovered crash file is torn");
    }
    unmount_vfs()?;
    Ok(generation)
}

/// Explicit test command for partition tables: mounts the volume (whole disk,
/// MBR or GPT), checks the seeded file, writes one more through the live mount
/// and returns the byte offset the file system was found at.
pub fn partition_test() -> Result<u64, &'static str> {
    if MOUNTED_EXT2.lock().is_some() {
        unmount_vfs()?;
    }
    mount_vfs()?;
    let base = mounted_base().ok_or("ext2 is not mounted")?;
    let contents = iron_core::vfs::with(|tree| -> Option<Vec<u8>> {
        let inode = tree
            .lookup(iron_core::vfs::ROOT, "/mnt/hello.txt", false)
            .ok()?;
        let stat = tree.stat(inode).ok()?;
        let mut bytes = vec![0u8; stat.size as usize];
        let count = tree.read(inode, 0, &mut bytes).ok()?;
        bytes.truncate(count);
        Some(bytes)
    })
    .flatten()
    .ok_or("/mnt/hello.txt is missing after mount")?;
    if !contents.starts_with(b"IRON-EXT2-PART") {
        return Err("partitioned ext2 fixture content is unexpected");
    }
    let written = alloc::format!("IRON-PART-{base}\n");
    iron_core::vfs::with(|tree| tree.write_file("/mnt/part.txt", written.as_bytes(), 0o644))
        .ok_or("VFS is not initialized")?
        .map_err(|_| "could not write through the live mount")?;
    for _ in 0..40 {
        iron_core::sched::sleep_ms(100);
        let done = {
            let guard = MOUNTED_EXT2.lock();
            guard
                .as_ref()
                .and_then(|filesystem| filesystem.read_file("/part.txt").ok())
                .as_deref()
                == Some(written.as_bytes())
        };
        if done {
            break;
        }
    }
    let persisted = {
        let guard = MOUNTED_EXT2.lock();
        guard
            .as_ref()
            .and_then(|filesystem| filesystem.read_file("/part.txt").ok())
            .as_deref()
            == Some(written.as_bytes())
    };
    if !persisted {
        return Err("the live mount did not persist the partition test file");
    }
    unmount_vfs()?;
    Ok(base)
}

/// Explicit test command for the live mount. It mutates `/mnt` through the VFS
/// and relies on the background thread only: no `sync-ext2`. The following boot
/// verifies that the result reached the disk.
/// Path and size of the file the fragmented-extent test keeps in `/deep/dir`.
const BIG_EXTENT_PATH: &str = "/deep/dir/split.bin";
const BIG_EXTENT_BLOCKS: usize = 120;

fn big_extent_pattern() -> Vec<u8> {
    (0..BIG_EXTENT_BLOCKS * 1024)
        .map(|index| index.wrapping_mul(37).wrapping_add(11) as u8)
        .collect()
}

/// Writes a 120 KiB file into a fragmented volume (more extents than one leaf
/// holds) and waits for the live mount to persist it. `Ok(true)` means the file
/// was already on disk with the right content, i.e. a previous boot wrote it.
pub fn big_extent_test() -> Result<bool, &'static str> {
    let pattern = big_extent_pattern();
    if MOUNTED_EXT2.lock().is_none() {
        mount_vfs()?;
    }
    {
        let guard = MOUNTED_EXT2.lock();
        let filesystem = guard.as_ref().ok_or("ext2 is not mounted")?;
        if filesystem
            .read_file(BIG_EXTENT_PATH)
            .map(|bytes| bytes == pattern)
            .unwrap_or(false)
        {
            return Ok(true);
        }
    }
    iron_core::vfs::with(|tree| {
        tree.write_file("/mnt/deep/dir/split.bin", &pattern, 0o644)
            .map_err(|_| "could not create the fragmented file")
    })
    .ok_or("VFS is not initialized")??;
    for _ in 0..80 {
        iron_core::sched::sleep_ms(100);
        let done = {
            let guard = MOUNTED_EXT2.lock();
            guard
                .as_ref()
                .and_then(|filesystem| filesystem.read_file(BIG_EXTENT_PATH).ok())
                .map(|bytes| bytes == pattern)
                .unwrap_or(false)
        };
        if done {
            return Ok(false);
        }
    }
    Err("the live mount did not persist the fragmented file")
}

/// Reads a file whose tail is a hole and one made of unwritten extents: both
/// have to come back as zeros instead of failing or leaking old data.
pub fn sparse_read_test() -> Result<(u64, u64), &'static str> {
    if MOUNTED_EXT2.lock().is_none() {
        mount_vfs()?;
    }
    let guard = MOUNTED_EXT2.lock();
    let filesystem = guard.as_ref().ok_or("ext2 is not mounted")?;
    let holes = filesystem.read_file("/holes.bin")?;
    if holes.len() != 16 * 1024 {
        return Err("the sparse file size is unexpected");
    }
    if !holes.starts_with(b"IRON-SPARSE-SEED\n") {
        return Err("the sparse file head is unexpected");
    }
    if holes[1024..].iter().any(|byte| *byte != 0) {
        return Err("the sparse tail of the file is not zero");
    }
    let unwritten = filesystem.read_file("/unwritten.bin")?;
    if unwritten.len() != 8 * 1024 {
        return Err("the unwritten file size is unexpected");
    }
    if unwritten.iter().any(|byte| *byte != 0) {
        return Err("an unwritten extent returned stored data instead of zeros");
    }
    Ok((holes.len() as u64, unwritten.len() as u64))
}

/// Writes one file into a big (hash-indexed by mke2fs/e2fsck) directory and
/// reports whether the on-disk directory is still indexed and how many names
/// it holds. The first mutation linearises the htree so the linear writer stays
/// authoritative, and `e2fsck` must accept the result.
pub fn index_directory_test() -> Result<(bool, usize), &'static str> {
    const CONTENT: &[u8] = b"IRON-EXT4-INDEX-WRITE\n";
    if MOUNTED_EXT2.lock().is_none() {
        mount_vfs()?;
    }
    {
        let guard = MOUNTED_EXT2.lock();
        let filesystem = guard.as_ref().ok_or("ext4 is not mounted")?;
        if filesystem
            .read_file("/many/iron-indexed.txt")
            .map(|bytes| bytes == CONTENT)
            .unwrap_or(false)
        {
            let inode = filesystem.lookup("/many")?;
            let flags = u32_at(&inode.raw, 32)?;
            return Ok((
                flags & EXT4_INDEX_FL != 0,
                filesystem.directory_entries(&inode)?.len(),
            ));
        }
    }
    iron_core::vfs::with(|tree| {
        tree.write_file("/mnt/many/iron-indexed.txt", CONTENT, 0o644)
            .map_err(|_| "could not write into the indexed directory")
    })
    .ok_or("VFS is not initialized")??;
    for _ in 0..80 {
        iron_core::sched::sleep_ms(100);
        let done = {
            let guard = MOUNTED_EXT2.lock();
            guard
                .as_ref()
                .and_then(|filesystem| filesystem.read_file("/many/iron-indexed.txt").ok())
                .map(|bytes| bytes == CONTENT)
                .unwrap_or(false)
        };
        if done {
            break;
        }
    }
    let guard = MOUNTED_EXT2.lock();
    let filesystem = guard.as_ref().ok_or("ext4 is not mounted")?;
    if filesystem.read_file("/many/iron-indexed.txt")? != CONTENT {
        return Err("the indexed directory did not persist the new file");
    }
    let inode = filesystem.lookup("/many")?;
    let flags = u32_at(&inode.raw, 32)?;
    Ok((
        flags & EXT4_INDEX_FL != 0,
        filesystem.directory_entries(&inode)?.len(),
    ))
}

pub fn live_sync_test() -> Result<bool, &'static str> {
    const LIVE: &[u8] = b"IRON-EXT2-LIVE-0001\n";
    const NESTED: &[u8] = b"IRON-EXT2-LIVE-NESTED\n";
    /// Twenty blocks, so a fragmented volume needs several extents (or
    /// indirect blocks) for one file.
    const BIG_LEN: usize = 20 * 1024;
    let big: Vec<u8> = (0..BIG_LEN)
        .map(|index| index.wrapping_mul(31).wrapping_add(7) as u8)
        .collect();
    if MOUNTED_EXT2.lock().is_none() {
        mount_vfs()?;
    }
    let present = {
        let guard = MOUNTED_EXT2.lock();
        guard
            .as_ref()
            .ok_or("ext2 is not mounted")?
            .read_file("/live-renamed.txt")
    };
    if let Ok(bytes) = present {
        if bytes != LIVE {
            return Err("ext2 live file content is unexpected");
        }
        let guard = MOUNTED_EXT2.lock();
        let filesystem = guard.as_ref().ok_or("ext2 is not mounted")?;
        if filesystem.read_file("/live.txt").is_ok() {
            return Err("ext2 kept the renamed source name");
        }
        if filesystem.read_file("/deep/dir/nested.txt")? != NESTED {
            return Err("ext2 live nested file content is unexpected");
        }
        if filesystem.read_file("/deep/dir/big.bin")? != big {
            return Err("ext2 live large file content is unexpected");
        }
        if filesystem.read_symlink_target(&filesystem.lookup("/live-link")?)? != "live-renamed.txt"
        {
            return Err("ext2 live symlink target is unexpected");
        }
        return Ok(true);
    }

    iron_core::vfs::with(|tree| -> Result<(), &'static str> {
        tree.write_file("/mnt/live.txt", LIVE, 0o644)
            .map_err(|_| "could not create the live file")?;
        tree.write_file("/mnt/deep/dir/nested.txt", NESTED, 0o644)
            .map_err(|_| "could not create the nested live file")?;
        tree.write_file("/mnt/deep/dir/big.bin", &big, 0o644)
            .map_err(|_| "could not create the large live file")?;
        tree.rename(
            iron_core::vfs::ROOT,
            "/mnt/live.txt",
            "/mnt/live-renamed.txt",
        )
        .map_err(|_| "could not rename the live file")?;
        tree.symlink(iron_core::vfs::ROOT, "live-renamed.txt", "/mnt/live-link")
            .map_err(|_| "could not create the live symlink")?;
        Ok(())
    })
    .ok_or("VFS is not initialized")??;

    // Bounded wait for the writer instead of a manual sync.
    for _ in 0..40 {
        iron_core::sched::sleep_ms(100);
        let done = {
            let guard = MOUNTED_EXT2.lock();
            guard
                .as_ref()
                .and_then(|filesystem| filesystem.read_file("/live-renamed.txt").ok())
                .as_deref()
                == Some(LIVE)
        };
        if done {
            break;
        }
    }

    let guard = MOUNTED_EXT2.lock();
    let filesystem = guard.as_ref().ok_or("ext2 is not mounted")?;
    if filesystem.read_file("/live-renamed.txt")? != LIVE
        || filesystem.read_file("/live.txt").is_ok()
        || filesystem.read_file("/deep/dir/nested.txt")? != NESTED
        || filesystem.read_file("/deep/dir/big.bin")? != big
        || filesystem.read_symlink_target(&filesystem.lookup("/live-link")?)? != "live-renamed.txt"
    {
        return Err("the live mount did not persist the VFS changes");
    }
    Ok(false)
}
