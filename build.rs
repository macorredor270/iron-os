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
    println!("cargo:rerun-if-changed=user/x86_64");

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
    // assembly in this repository, embedded into the kernel image.
    for program in ["hello", "crash", "lee"] {
        let source = format!("user/x86_64/{program}.asm");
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
    }
}
