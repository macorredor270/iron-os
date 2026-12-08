#[path = "../../tools/user_build.rs"]
mod user_build;

use std::{env, path::PathBuf, process::Command};

fn run(command: &mut Command, what: &str) {
    let status = command
        .status()
        .unwrap_or_else(|error| panic!("{what}: cannot start ({error})"));
    assert!(status.success(), "{what} failed");
}

fn main() {
    println!("cargo:rerun-if-changed=linker.ld");
    println!("cargo:rerun-if-changed=../../userland/asm-tests/x86_32");
    println!("cargo:rerun-if-changed=../../tools/user_build.rs");

    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let repo_root = manifest.join("../..").canonicalize().expect("repo root");
    // User-mode test programs: static Linux i386 ELF executables, written in
    // assembly in this repository, packed into /bin in the initramfs.
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR missing"));
    let mut extra_bins = Vec::new();
    for program in ["hello", "crash", "lee"] {
        let source = format!("../../userland/asm-tests/x86_32/{program}.asm");
        let object = out_dir.join(format!("{program}.o"));
        let executable = out_dir.join(program);
        run(
            Command::new("nasm")
                .args(["-f", "elf32", "-Wall", &source, "-o"])
                .arg(&object),
            &format!("NASM ({source})"),
        );
        run(
            Command::new("ld.lld")
                .args([
                    "-m",
                    "elf_i386",
                    "-static",
                    "--image-base=0x8048000",
                    "-z",
                    "noexecstack",
                    "-o",
                ])
                .arg(&executable)
                .arg(&object),
            &format!("ld.lld ({program})"),
        );
        extra_bins.push((program, executable));
    }

    user_build::pack_arch_initramfs(
        &repo_root,
        &out_dir,
        "i686-unknown-linux-gnu",
        "-C linker=rust-lld -C relocation-model=static -C link-arg=-m -C link-arg=elf_i386 -C link-arg=-nostdlib -C link-arg=-static -C link-arg=--image-base=0x8048000 -C link-arg=-znoexecstack",
        &extra_bins,
    );
}
