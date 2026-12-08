//! Packs `userland/rootfs/` (repository root) into a cpio "newc" archive: the
//! initramfs every kernel carries. Own implementation, no external tools.
//! Permissions are normalized (directories 0755, files 0644 or 0755 when
//! executable, owner root) so the archive is identical on every machine.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

fn entry(out: &mut Vec<u8>, ino: u32, mode: u32, name: &str, data: &[u8]) {
    let name_size = name.len() + 1;
    let fields = [
        ino,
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
        name_size as u32,
        0,
    ];
    out.extend_from_slice(b"070701");
    for field in fields {
        out.extend_from_slice(format!("{field:08x}").as_bytes());
    }
    out.extend_from_slice(name.as_bytes());
    out.push(0);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
    out.extend_from_slice(data);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

fn walk(root: &Path, directory: &Path, paths: &mut Vec<PathBuf>) {
    let mut children: Vec<_> = fs::read_dir(directory)
        .expect("read rootfs")
        .map(|child| child.expect("rootfs entry").path())
        .collect();
    children.sort();
    for child in children {
        paths.push(child.strip_prefix(root).unwrap().to_path_buf());
        if fs::symlink_metadata(&child).unwrap().is_dir() {
            walk(root, &child, paths);
        }
    }
}

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let root = manifest.join("../userland/rootfs");
    println!("cargo:rerun-if-changed={}", root.display());
    let mut paths = Vec::new();
    if root.is_dir() {
        walk(&root, &root, &mut paths);
    }
    let mut archive = Vec::new();
    for (index, path) in paths.iter().enumerate() {
        let full = root.join(path);
        println!("cargo:rerun-if-changed={}", full.display());
        let name = path.to_str().expect("UTF-8 path in rootfs");
        let metadata = fs::symlink_metadata(&full).unwrap();
        let ino = index as u32 + 1;
        if metadata.is_dir() {
            entry(&mut archive, ino, 0o040_755, name, &[]);
        } else if metadata.file_type().is_symlink() {
            let target = fs::read_link(&full).unwrap();
            let target = target.to_str().expect("UTF-8 link target");
            entry(&mut archive, ino, 0o120_777, name, target.as_bytes());
        } else {
            let executable = metadata.permissions().mode() & 0o111 != 0;
            let mode = if executable { 0o100_755 } else { 0o100_644 };
            entry(&mut archive, ino, mode, name, &fs::read(&full).unwrap());
        }
    }
    entry(&mut archive, 0, 0, "TRAILER!!!", &[]);
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("initramfs.cpio");
    fs::write(out, archive).expect("write initramfs");
}
