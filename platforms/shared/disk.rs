//! The disk stack shared by x86-64, x86-32 and AArch64: block devices, block
//! cache and ext2/ext4. Each platform declares this file as `mod disk`, calls
//! `init` once memory and the scheduler are up and forwards unknown terminal
//! commands to `command`. The modules name each other through `crate::`, so the
//! platform also does `use disk::{ahci, block, block_cache, nvme, pci, virtio_blk};` and
//! provides `crate::mm` (`translate`, `map_device`, `allocate_frame`,
//! `phys_to_virt`) and `crate::serial`.

#[path = "../x86_64/src/ahci.rs"]
pub mod ahci;
#[path = "../x86_64/src/block.rs"]
pub mod block;
#[path = "../x86_64/src/block_cache.rs"]
pub mod block_cache;
#[path = "../x86_64/src/ext2.rs"]
pub mod ext2;
#[path = "../x86_64/src/nvme.rs"]
pub mod nvme;
#[path = "../x86_64/src/pci.rs"]
pub mod pci;
#[path = "../x86_64/src/virtio_blk.rs"]
pub mod virtio_blk;

use alloc::format;
use iron_core::sync::SpinLock;

/// Console of the platform, for messages printed during power off.
static LOG: SpinLock<Option<fn(&str)>> = SpinLock::new(None);

pub fn say(text: &str) {
    let log = *LOG.lock();
    if let Some(log) = log {
        log(text);
    }
}

/// Probes the disks and registers the power-off hooks.
pub fn init(log: fn(&str)) {
    *LOG.lock() = Some(log);
    iron_core::power::set_stop_disks(stop_disks);
    iron_core::power::set_sync_disks(|| ext2::poll_live_sync().is_ok());
    iron_core::mounts::set_disk(iron_core::mounts::Disk {
        mount: ext2::mount_vfs,
        unmount: ext2::unmount_vfs,
        volume: ext2::volume,
        space: ext2::space,
    });
    match block::init() {
        Ok(true) => {
            block_cache::init();
            if let Some((sectors, read_only, flush)) = block::info() {
                say(&format!(
                    "[OK] Block device ({}): {sectors} sectors, 512-byte logical sectors, {}{}\n",
                    block::name(),
                    if read_only { "read-only" } else { "read/write" },
                    if flush { ", flush supported" } else { "" },
                ));
            }
        }
        Ok(false) => say(block::NOT_FOUND),
        Err(message) => say(&format!("[FAIL] Block device initialization: {message}\n")),
    }
}

/// Mounts a disk of IRON OS's own, once threads run and before any program.
pub fn start() {
    match iron_core::mounts::start() {
        Some(Ok(files)) => say(&format!(
            "[OK] Disk mounted at /mnt with the home directory; files={files}\n"
        )),
        Some(Err(message)) => say(&format!("[WARN] Disk at start: {message}\n")),
        None => {}
    }
}

/// Before power off: saves /mnt, empties the cache and refuses later writes.
fn stop_disks() -> bool {
    if block::info().is_none() {
        return true;
    }
    let saved = match ext2::sync_mounted_vfs() {
        Err(message) if message != "ext2 is not mounted" => Err(message),
        _ => match block_cache::flush() {
            Err(message) if message != "block cache is not initialized" => Err(message),
            // A device without a flush command has nothing left to write back.
            _ if block::info().is_some_and(|info| info.2) => block::flush(),
            _ => Ok(()),
        },
    };
    match saved {
        Ok(()) => {
            block::freeze();
            true
        }
        Err(message) => {
            say(&format!(
                "[FAIL] Not powering off, disks not saved: {message}\n"
            ));
            false
        }
    }
}

fn report<T>(result: Result<T, &str>, failure: &str, success: impl FnOnce(T)) {
    match result {
        Ok(value) => success(value),
        Err(message) => say(&format!("[FAIL] {failure}: {message}\n")),
    }
}

/// Disk commands of the terminal. False when `command` is not one of them.
pub fn command(command: &str) -> bool {
    match command {
        "cache-stats" => {
            let (hits, misses, writebacks, resident) = block_cache::stats();
            say(&format!(
                "[INFO] block-cache hits={hits} misses={misses} writebacks={writebacks} resident={resident}\n"
            ));
        }
        "disk-stats" => {
            let (reads, writes, read_bytes, write_bytes, flushes, errors, retries) = block::stats();
            say(&format!(
                "[INFO] disk reads={reads} writes={writes} bytes-read={read_bytes} bytes-written={write_bytes} flushes={flushes} errors={errors} retries={retries}\n"
            ));
        }
        "disk-error-test" => report(block::error_test(), "disk error recovery", |complete| {
            say(if complete {
                "[OK] DISK-ERROR-RECOVERY-OK\n"
            } else {
                "[FAIL] disk error recovery was incomplete\n"
            })
        }),
        "mount-ext2" => report(ext2::mount_vfs(), "ext2 mount", |files| {
            say(&format!("[OK] ext2 imported under /mnt; files={files}\n"))
        }),
        "sync-ext2" => report(ext2::sync_mounted_vfs(), "ext2 sync", |items| {
            say(&format!("[OK] ext2 sync; items={items}\n"))
        }),
        "umount-ext2" => report(ext2::unmount_vfs(), "ext2 unmount", |()| {
            say("[OK] ext2 unmounted\n")
        }),
        "ext2-test" => report(ext2::persistence_test(), "ext2 persistence test", |again| {
            say(if again {
                "[OK] EXT2-PERSIST-OK\n"
            } else {
                "[OK] EXT2-WRITE-OK (reboot to verify)\n"
            })
        }),
        "ext2-crash-write" => report(
            ext2::crash_write_test(),
            "ext2 crash writer",
            |generation| say(&format!("[OK] EXT2-CRASH-WROTE gen={generation}\n")),
        ),
        "ext2-crash-check" => report(
            ext2::crash_check_test(),
            "ext2 crash recovery",
            |generation| say(&format!("[OK] EXT2-CRASH-OK gen={generation}\n")),
        ),
        "ext2-stress-test" => report(ext2::stress_test(), "ext2 stress test", |files| {
            say(&format!("[OK] EXT2-STRESS-OK files={files}\n"))
        }),
        "ext2-multigroup-test" => report(
            ext2::multi_group_test(),
            "ext2 multi-group test",
            |(groups, size)| {
                say(&format!(
                    "[OK] EXT2-MULTIGROUP-OK groups={groups} size={size}\n"
                ))
            },
        ),
        "ext2-part-test" => report(ext2::partition_test(), "ext2 partition test", |base| {
            say(&format!("[OK] EXT2-PART-OK base={base}\n"))
        }),
        "ext2-live-test" => report(ext2::live_sync_test(), "ext2 live mount test", |again| {
            say(if again {
                "[OK] EXT2-LIVE-PERSIST-OK\n"
            } else {
                "[OK] EXT2-LIVE-WRITE-OK (reboot to verify)\n"
            })
        }),
        "ext4-sparse-check" => report(
            ext2::sparse_read_test(),
            "ext4 sparse read",
            |(holes, unwritten)| {
                say(&format!(
                    "[OK] EXT4-SPARSE-OK holes={holes} unwritten={unwritten}\n"
                ))
            },
        ),
        "ext4-big-test" => report(ext2::big_extent_test(), "ext4 fragmented write", |again| {
            say(if again {
                "[OK] EXT4-BIG-PERSIST-OK\n"
            } else {
                "[OK] EXT4-BIG-WRITE-OK (reboot to verify)\n"
            })
        }),
        "ext4-index-test" => report(
            ext2::index_directory_test(),
            "ext4 indexed directory",
            |(indexed, entries)| {
                say(&format!(
                    "[OK] EXT4-INDEX-OK indexed={} entries={entries}\n",
                    u8::from(indexed)
                ))
            },
        ),
        "guardian-protect-test" => report(
            block::guardian_protection_test(),
            "Guardian protection",
            |held| {
                say(if held {
                    "[OK] GUARDIAN-ZONE-READONLY\n"
                } else {
                    "[FAIL] Guardian zone protection was bypassed\n"
                })
            },
        ),
        "disk-test" => report(
            virtio_blk::persistence_test(),
            "VirtIO persistence test",
            |again| {
                say(if again {
                    "[OK] VIRTIO-BLK-PERSIST-OK\n"
                } else {
                    "[OK] VIRTIO-BLK-WRITE-OK (reboot to verify)\n"
                })
            },
        ),
        _ => return false,
    }
    true
}
