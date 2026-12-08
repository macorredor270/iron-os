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
    println!("cargo:rerun-if-changed=../../userland/asm-tests/aarch64");
    println!("cargo:rerun-if-changed=../../tools/user_build.rs");
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let repo_root = manifest.join("../..").canonicalize().expect("repo root");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR missing"));
    // User-mode test programs: static Linux AArch64 ELF executables written
    // in assembly in this repository, packed into /bin in the initramfs.
    let mut extra_bins = Vec::new();
    for program in ["hello", "crash", "lee", "net-server"] {
        let source = format!("../../userland/asm-tests/aarch64/{program}.S");
        let object = out_dir.join(format!("{program}.o"));
        let executable = out_dir.join(program);
        run(
            Command::new("clang")
                .args(["--target=aarch64-linux-gnu", "-c", &source, "-o"])
                .arg(&object),
            &format!("clang ({source})"),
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
        "aarch64-unknown-none",
        "-C linker=rust-lld -C relocation-model=static -C link-arg=-static -C link-arg=--image-base=0x400000 -C link-arg=-zmax-page-size=0x1000 -C link-arg=-znoexecstack",
        &extra_bins,
    );
}
