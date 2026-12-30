//! Shared build helper included by `build.rs`, `platforms/x86_32/build.rs`,
//! and `platforms/aarch64/build.rs` to compile `userland/iron-box` for the target
//! architecture and pack the per-architecture `/bin` cpio "newc" archive.
//! The same archive carries `/bin/iron-browser`, the IRON Browser user-space
//! executable built from the separate workspace in `apps/iron-browser/`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "pack.rs"]
mod pack;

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
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
    out.extend_from_slice(data);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

fn emit_rerun_tree(path: &Path) {
    let entries = fs::read_dir(path)
        .unwrap_or_else(|error| panic!("read build input directory {}: {error}", path.display()));
    for entry in entries {
        let entry = entry.unwrap_or_else(|error| panic!("read build input entry: {error}"));
        let path = entry.path();
        if path.is_dir() {
            emit_rerun_tree(&path);
        } else {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
}

include!("../userland/iron-box/src/names.rs");

pub fn emit_rerun(repo_root: &Path) {
    for rel in [
        "userland/iron-alloc/Cargo.toml",
        "userland/iron-rt/Cargo.toml",
        "userland/iron-box/Cargo.toml",
        "userland/iron-nettools/Cargo.toml",
    ] {
        println!("cargo:rerun-if-changed={}", repo_root.join(rel).display());
    }
    // Cargo does not recursively watch file contents when a directory is
    // passed as a single rerun input. Track every source file so a change to
    // check.rs, applets.rs or the runtime reliably rebuilds the packaged /bin.
    for rel in [
        "userland/iron-alloc/src",
        "userland/iron-rt/src",
        "userland/iron-box/src",
        "userland/iron-nettools/src",
    ] {
        emit_rerun_tree(&repo_root.join(rel));
    }
    for rel in ["tools/pack.rs", "kernel/src/pack.rs"] {
        println!("cargo:rerun-if-changed={}", repo_root.join(rel).display());
    }
    println!(
        "cargo:rerun-if-changed={}",
        repo_root.join("apps/iron-browser/Cargo.toml").display()
    );
    for rel in ["apps/iron-browser/crates", "apps/iron-browser/fixtures"] {
        emit_rerun_tree(&repo_root.join(rel));
    }
}

/// Builds the IRON Browser ELF (`apps/iron-browser`) for `target` with the
/// same static user-space link flags as `iron-box`.
fn build_browser(repo_root: &Path, out_dir: &Path, target: &str, rustflags: &str) -> Vec<u8> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let target_dir = out_dir.join("iron-browser-target");
    let manifest = repo_root.join("apps/iron-browser/crates/iron-browser-iron/Cargo.toml");
    let mut cmd = Command::new(cargo);
    cmd.args(["build", "--release", "--locked", "--manifest-path"])
        .arg(&manifest)
        .args(["--target", target, "--target-dir"])
        .arg(&target_dir)
        .env("RUSTFLAGS", rustflags)
        .env_remove("CARGO_ENCODED_RUSTFLAGS");
    run(&mut cmd, &format!("cargo build iron-browser ({target})"));
    let path = target_dir
        .join(target)
        .join("release")
        .join("iron-browser-iron");
    fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// Builds `userland/iron-nettools` (`traer`/`curl`, `conectar`/`ssh`).
fn build_nettools(repo_root: &Path, out_dir: &Path, target: &str, rustflags: &str) -> Vec<u8> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let target_dir = out_dir.join("iron-nettools-target");
    let manifest = repo_root.join("userland/iron-nettools/Cargo.toml");
    let mut cmd = Command::new(cargo);
    cmd.args(["build", "--release", "--locked", "--manifest-path"])
        .arg(&manifest)
        .args(["--target", target, "--target-dir"])
        .arg(&target_dir)
        .env("RUSTFLAGS", rustflags)
        .env_remove("CARGO_ENCODED_RUSTFLAGS");
    run(&mut cmd, &format!("cargo build iron-nettools ({target})"));
    let path = target_dir
        .join(target)
        .join("release")
        .join("iron-nettools");
    fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// Builds `userland/iron-box` for `target` with explicit `rustflags` (avoiding
/// ancestor `.cargo/config.toml` inheritance) and packs `/bin` into
/// `out_dir/initramfs-arch.pack`, compressed with `tools/pack.rs`.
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
    let manifest = repo_root.join("userland/iron-box/Cargo.toml");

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
    let browser_data = build_browser(repo_root, out_dir, target, rustflags);

    let nettools_data = build_nettools(repo_root, out_dir, target, rustflags);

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
        "bin/iron-shell",
        b"ironbox",
    );
    cpio_entry(
        &mut archive,
        next_ino(),
        0o100_755,
        "bin/iron-browser",
        &browser_data,
    );
    cpio_entry(
        &mut archive,
        next_ino(),
        0o100_755,
        "bin/iron-nettools",
        &nettools_data,
    );
    for name in ["traer", "curl", "conectar", "ssh", "instalar", "pkg"] {
        cpio_entry(
            &mut archive,
            next_ino(),
            0o120_777,
            &format!("bin/{name}"),
            b"iron-nettools",
        );
    }
    // Trusted root certificates for the browser's TLS (H10). Public data,
    // not code: taken from the build machine (or IRON_CA_BUNDLE), and left
    // out when absent so the build stays possible everywhere; the browser
    // then refuses HTTPS with a clear message.
    println!("cargo:rerun-if-env-changed=IRON_CA_BUNDLE");
    let bundle = std::env::var_os("IRON_CA_BUNDLE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "/etc/ssl/certs/ca-certificates.crt".into());
    if let Ok(pem) = fs::read(&bundle) {
        println!("cargo:rerun-if-changed={}", bundle.display());
        cpio_entry(&mut archive, next_ino(), 0o040_755, "etc/ssl", &[]);
        cpio_entry(&mut archive, next_ino(), 0o040_755, "etc/ssl/certs", &[]);
        cpio_entry(
            &mut archive,
            next_ino(),
            0o100_644,
            "etc/ssl/certs/ca-certificates.crt",
            &pem,
        );
    }
    // Sample images (one per decoded format) for the desktop's image
    // viewer; made by tools/make-sample-images.sh from IRON's own logo
    // and screenshots.
    let images = repo_root.join("assets/imagenes");
    if let Ok(dir) = fs::read_dir(&images) {
        let mut files: Vec<_> = dir
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file())
            .collect();
        files.sort();
        cpio_entry(&mut archive, next_ino(), 0o040_755, "usr", &[]);
        cpio_entry(&mut archive, next_ino(), 0o040_755, "usr/share", &[]);
        cpio_entry(
            &mut archive,
            next_ino(),
            0o040_755,
            "usr/share/imagenes",
            &[],
        );
        for path in files {
            println!("cargo:rerun-if-changed={}", path.display());
            let data = fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
            let name = path.file_name().unwrap().to_string_lossy();
            cpio_entry(
                &mut archive,
                next_ino(),
                0o100_644,
                &format!("usr/share/imagenes/{name}"),
                &data,
            );
        }
    }
    cpio_entry(&mut archive, next_ino(), 0o120_777, "bin/sh", b"iron-shell");
    // The graphical desktop is a mode of the browser executable (shared
    // engine, fonts and network code), selected by its name.
    cpio_entry(
        &mut archive,
        next_ino(),
        0o120_777,
        "bin/iron-desktop",
        b"iron-browser",
    );
    cpio_entry(
        &mut archive,
        next_ino(),
        0o120_777,
        "bin/shell",
        b"iron-shell",
    );
    cpio_entry(
        &mut archive,
        next_ino(),
        0o120_777,
        "bin/busybox",
        b"ironbox",
    );
    macro_rules! names {
        ($(($own:literal, $std:literal, $f:tt $(:: $g:ident)?, $help:literal)),* $(,)?) => {
            [$($own, $std),*]
        };
    }
    let mut applets: Vec<&str> = tool_table!(names).to_vec();
    applets.sort_unstable();
    applets.dedup();
    for applet in applets {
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

    let machine = match target.split('-').next() {
        Some("x86_64" | "i686") => pack::Machine::X86,
        Some("aarch64") => pack::Machine::Arm64,
        _ => pack::Machine::None,
    };
    fs::write(
        out_dir.join("initramfs-arch.pack"),
        pack::pack(&archive, machine),
    )
    .expect("write initramfs-arch.pack");
}
