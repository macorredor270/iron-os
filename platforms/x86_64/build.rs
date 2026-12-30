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
    println!("cargo:rerun-if-changed=boot/entry.asm");
    println!("cargo:rerun-if-changed=linker.ld");
    println!("cargo:rerun-if-changed=../../userland/asm-tests/x86_64");
    println!("cargo:rerun-if-changed=../../tools/user_build.rs");

    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let repo_root = manifest.join("../..").canonicalize().expect("repo root");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR missing"));
    let object = out_dir.join("entry.o");
    run(
        Command::new("nasm")
            .args(["-f", "elf64", "-Wall", "boot/entry.asm", "-o"])
            .arg(&object),
        "NASM (boot/entry.asm)",
    );
    println!("cargo:rustc-link-arg={}", object.display());

    // User-mode test programs: static Linux x86-64 ELF executables, written in
    // assembly in this repository, packed into /bin in the initramfs.
    let mut extra_bins = Vec::new();
    for program in ["hello", "crash", "lee"] {
        let source = format!("../../userland/asm-tests/x86_64/{program}.asm");
        let object = out_dir.join(format!("{program}.o"));
        let executable = out_dir.join(program);
        run(
            Command::new("nasm")
                .args(["-f", "elf64", "-Wall", &source, "-o"])
                .arg(&object),
            &format!("NASM ({source})"),
        );
        run(
            Command::new("ld.lld")
                .args([
                    "-static",
                    "--image-base=0x400000",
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
        // Not `x86_64-unknown-none`: that one emulates floating point and has no SSE,
        // which made drawing and JavaScript several times slower.
        "x86_64-unknown-linux-gnu",
        "-C linker=rust-lld -C linker-flavor=ld.lld -C relocation-model=static -C link-arg=-nostdlib -C link-arg=-static -C link-arg=--image-base=0x400000 -C link-arg=-zmax-page-size=0x1000 -C link-arg=-znoexecstack",
        &extra_bins,
    );
}
