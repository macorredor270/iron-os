//! Shared build helper included by `build.rs`, `platforms/x86_32/build.rs`,
//! and `platforms/aarch64/build.rs` to compile `crates/iron-box` for the target
//! architecture and pack the per-architecture `/bin` cpio "newc" archive.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const APPLETS: &[&str] = &[
    "ls", "cat", "echo", "pwd", "mkdir", "rmdir", "rm", "mv", "ln", "touch", "stat", "uname",
    "true", "false",
];

fn run(command: &mut Command, what: &str) {
    let status = command
        .status()
        .unwrap_or_else(|error| panic!("{what}: cannot start ({error})"));
    assert!(status.success(), "{what} failed");
}

fn cpio_entry(out: &mut Vec<u8>, ino: u32, mode: u32, name: &str, data: &[u8]) {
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
    while out.len() % 4 != 0 {
        out.push(0);
    }
    out.extend_from_slice(data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
}

pub fn emit_rerun(repo_root: &Path) {
    for rel in [
        "crates/iron-rt/Cargo.toml",
        "crates/iron-rt/src",
        "crates/iron-box/Cargo.toml",
        "crates/iron-box/src",
    ] {
        println!("cargo:rerun-if-changed={}", repo_root.join(rel).display());
    }
}

/// Builds `crates/iron-box` for `target` with explicit `rustflags` (avoiding
/// ancestor `.cargo/config.toml` inheritance) and packs `/bin` into
/// `out_dir/initramfs-arch.cpio`.
pub fn pack_arch_initramfs(
    repo_root: &Path,
    out_dir: &Path,
    target: &str,
    rustflags: &str,
    extra_bins: &[(&str, PathBuf)],
) {
    emit_rerun(repo_root);
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let target_dir = out_dir.join("iron-box-target");
    let manifest = repo_root.join("crates/iron-box/Cargo.toml");

    let mut cmd = Command::new(cargo);
    cmd.args(["build", "--release", "--manifest-path"])
        .arg(&manifest)
        .args(["--target", target, "--target-dir"])
        .arg(&target_dir)
        .env("RUSTFLAGS", rustflags)
        .env_remove("CARGO_ENCODED_RUSTFLAGS");
    run(&mut cmd, &format!("cargo build iron-box ({target})"));

    let ironbox_path = target_dir.join(target).join("release").join("ironbox");
    let ironbox_data =
        fs::read(&ironbox_path).unwrap_or_else(|e| panic!("read {}: {e}", ironbox_path.display()));
    let check_path = target_dir.join(target).join("release").join("iron-check");
    let check_data =
        fs::read(&check_path).unwrap_or_else(|e| panic!("read {}: {e}", check_path.display()));

    let mut archive = Vec::new();
    let mut ino = 1000u32;
    let mut next_ino = || {
        ino += 1;
        ino
    };

    cpio_entry(&mut archive, next_ino(), 0o040_755, "bin", &[]);
    cpio_entry(
        &mut archive,
        next_ino(),
        0o100_755,
        "bin/ironbox",
        &ironbox_data,
    );
    cpio_entry(
        &mut archive,
        next_ino(),
        0o100_755,
        "bin/iron-check",
        &check_data,
    );
    cpio_entry(
        &mut archive,
        next_ino(),
        0o120_777,
        "bin/busybox",
        b"ironbox",
    );
    for &applet in APPLETS {
        cpio_entry(
            &mut archive,
            next_ino(),
            0o120_777,
            &format!("bin/{applet}"),
            b"ironbox",
        );
    }
    for (name, path) in extra_bins {
        let data = fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        cpio_entry(
            &mut archive,
            next_ino(),
            0o100_755,
            &format!("bin/{name}"),
            &data,
        );
    }
    cpio_entry(&mut archive, 0, 0, "TRAILER!!!", &[]);

    fs::write(out_dir.join("initramfs-arch.cpio"), archive).expect("write initramfs-arch.cpio");
}
