//! Initial file tree: a cpio "newc" archive unpacked into the system tree at
//! boot. The kernels carry one built from `userland/rootfs/` (see `build.rs`); the
//! same format is what Linux uses, so standard tools can produce others.

extern crate alloc;

use crate::errno::*;
use crate::vfs::{FileSystem, ROOT};
use alloc::string::String;

/// Archive built into every kernel.
pub static BUILTIN: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/initramfs.cpio"));

const HEADER: usize = 110;
const S_IFMT: u32 = 0o170_000;
const S_IFDIR: u32 = 0o040_000;
const S_IFREG: u32 = 0o100_000;
const S_IFLNK: u32 = 0o120_000;

/// What [`unpack`] created.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Summary {
    pub directories: usize,
    pub files: usize,
    pub links: usize,
    pub bytes: usize,
}

impl Summary {
    pub fn add(&mut self, other: Summary) {
        self.directories += other.directories;
        self.files += other.files;
        self.links += other.links;
        self.bytes += other.bytes;
    }
}

fn hex(field: &[u8]) -> Result<u32, i64> {
    let text = core::str::from_utf8(field).map_err(|_| EINVAL)?;
    u32::from_str_radix(text, 16).map_err(|_| EINVAL)
}

fn align4(value: usize) -> usize {
    value.next_multiple_of(4)
}

/// Unpacks `archive` (including concatenated cpio "newc" members, as Linux
/// supports) into `fs`. Existing directories keep their permissions; existing
/// files are replaced. Device nodes and other types are skipped.
pub fn unpack(fs: &mut FileSystem, archive: &[u8]) -> Result<Summary, i64> {
    let mut summary = Summary::default();
    let mut at = 0;
    let mut ended = archive.is_empty();
    while at < archive.len() {
        while archive.get(at) == Some(&0) {
            at += 1;
        }
        if at == archive.len() {
            break;
        }
        ended = false;
        let header = archive.get(at..at + HEADER).ok_or(EINVAL)?;
        if &header[..6] != b"070701" && &header[..6] != b"070702" {
            return Err(EINVAL);
        }
        let field = |index: usize| hex(&header[6 + index * 8..14 + index * 8]);
        let mode = field(1)?;
        let size = field(6)? as usize;
        let name_size = field(11)? as usize;
        if name_size == 0 {
            return Err(EINVAL);
        }
        let name_start = at + HEADER;
        let name = archive
            .get(name_start..name_start + name_size - 1)
            .ok_or(EINVAL)?;
        let name = core::str::from_utf8(name).map_err(|_| EINVAL)?;
        let data_start = align4(name_start + name_size);
        let data = archive.get(data_start..data_start + size).ok_or(EINVAL)?;
        at = align4(data_start + size);
        if name == "TRAILER!!!" {
            ended = true;
            while archive.get(at) == Some(&0) {
                at += 1;
            }
            if at == archive.len() {
                return Ok(summary);
            }
            continue;
        }
        let relative = name.trim_start_matches("./").trim_start_matches('/');
        if relative.is_empty() || relative == "." {
            continue;
        }
        let mut path = String::from("/");
        path.push_str(relative);
        let permissions = mode & 0o7777;
        match mode & S_IFMT {
            S_IFDIR => {
                fs.mkdir_all(&path, permissions)?;
                summary.directories += 1;
            }
            S_IFREG => {
                fs.write_file(&path, data, permissions)?;
                summary.files += 1;
                summary.bytes += size;
            }
            S_IFLNK => {
                let target = core::str::from_utf8(data).map_err(|_| EINVAL)?;
                if let Some(index) = path.rfind('/').filter(|&index| index > 0) {
                    fs.mkdir_all(&path[..index], 0o755)?;
                }
                if let Ok(old) = fs.lookup(ROOT, &path, false)
                    && !fs.is_directory(old)
                {
                    fs.unlink(ROOT, &path)?;
                }
                fs.symlink(ROOT, target, &path)?;
                summary.links += 1;
            }
            _ => {}
        }
    }
    if ended { Ok(summary) } else { Err(EINVAL) }
}

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;
    use std::format;
    use std::vec::Vec;

    fn entry(out: &mut Vec<u8>, mode: u32, name: &str, data: &[u8]) {
        out.extend_from_slice(b"070701");
        let fields = [
            1,
            mode,
            0,
            0,
            1,
            0,
            data.len() as u32,
            0,
            0,
            0,
            0,
            name.len() as u32 + 1,
            0,
        ];
        for field in fields {
            out.extend_from_slice(format!("{field:08x}").as_bytes());
        }
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        out.resize(align4(out.len()), 0);
        out.extend_from_slice(data);
        out.resize(align4(out.len()), 0);
    }

    fn read(fs: &FileSystem, path: &str) -> Vec<u8> {
        let ino = fs.lookup(ROOT, path, true).unwrap();
        let mut buffer = alloc::vec![0u8; 256];
        let count = fs.read(ino, 0, &mut buffer).unwrap();
        buffer.truncate(count);
        buffer
    }

    #[test]
    fn unpacks_directories_files_and_links() {
        let mut archive = Vec::new();
        entry(&mut archive, 0o040_755, ".", b"");
        entry(&mut archive, 0o040_755, "etc", b"");
        entry(&mut archive, 0o100_644, "etc/saludo", "hola ñ\n".as_bytes());
        entry(&mut archive, 0o100_755, "./usr/bin/tool", b"\x7fELF");
        entry(&mut archive, 0o120_777, "etc/enlace", b"saludo");
        entry(&mut archive, 0o020_644, "dev/ignored", b"");
        entry(&mut archive, 0, "TRAILER!!!", b"");
        let mut fs = FileSystem::new(|| 0);
        let summary = unpack(&mut fs, &archive).unwrap();
        assert_eq!(
            summary,
            Summary {
                directories: 1,
                files: 2,
                links: 1,
                bytes: 12
            }
        );
        assert_eq!(read(&fs, "/etc/enlace"), "hola ñ\n".as_bytes());
        let tool = fs.lookup(ROOT, "/usr/bin/tool", true).unwrap();
        assert_eq!(fs.stat(tool).unwrap().mode & 0o777, 0o755);
        assert!(fs.lookup(ROOT, "/dev/ignored", true).is_err());
    }

    #[test]
    fn rejects_damaged_archives() {
        let mut fs = FileSystem::new(|| 0);
        assert_eq!(unpack(&mut fs, b"070701"), Err(EINVAL));
        let mut archive = Vec::new();
        entry(&mut archive, 0o100_644, "a", b"datos");
        archive.truncate(archive.len() - 4); // cut inside the data
        assert_eq!(unpack(&mut fs, &archive), Err(EINVAL));
        let mut archive = Vec::new();
        entry(&mut archive, 0o100_644, "a", b"");
        archive[10] = b'z'; // not hexadecimal
        assert_eq!(unpack(&mut fs, &archive), Err(EINVAL));
    }

    #[test]
    fn builtin_archive_has_the_system_files() {
        let mut fs = FileSystem::new(|| 0);
        unpack(&mut fs, BUILTIN).unwrap();
        assert_eq!(read(&fs, "/etc/hostname"), b"iron\n");
        assert!(read(&fs, "/etc/passwd").starts_with(b"root:x:0:0:"));
        assert_eq!(read(&fs, "/etc/group"), b"root:x:0:\n");
        assert!(read(&fs, "/etc/os-release").starts_with(b"NAME=\"IRON OS\""));
        assert!(read(&fs, "/etc/README").starts_with("IRON OS".as_bytes()));
    }

    #[test]
    fn unpacks_concatenated_archives() {
        let mut combined = Vec::new();
        entry(&mut combined, 0o100_644, "etc/uno", b"1");
        entry(&mut combined, 0, "TRAILER!!!", b"");
        combined.resize(combined.len() + 512, 0); // simulate 512-byte cpio padding
        entry(&mut combined, 0o040_755, "bin", b"");
        entry(&mut combined, 0o100_755, "bin/dos", b"22");
        entry(&mut combined, 0o120_777, "bin/alias", b"dos");
        entry(&mut combined, 0, "TRAILER!!!", b"");

        let mut fs = FileSystem::new(|| 0);
        let summary = unpack(&mut fs, &combined).unwrap();
        assert_eq!(
            summary,
            Summary {
                directories: 1,
                files: 2,
                links: 1,
                bytes: 3,
            }
        );
        assert_eq!(read(&fs, "/etc/uno"), b"1");
        assert_eq!(read(&fs, "/bin/alias"), b"22");
    }
}
