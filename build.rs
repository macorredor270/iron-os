use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=boot/entry.asm");
    println!("cargo:rerun-if-changed=linker.ld");

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR missing"));
    let object = out_dir.join("entry.o");

    let status = Command::new("nasm")
        .args(["-f", "elf64", "-Wall", "boot/entry.asm", "-o"])
        .arg(&object)
        .status()
        .expect("NASM not found: install nasm to assemble the x86-64 entry code");

    assert!(status.success(), "NASM failed to assemble boot/entry.asm");
    println!("cargo:rustc-link-arg={}", object.display());
}
