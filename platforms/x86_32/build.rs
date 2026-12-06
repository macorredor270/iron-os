use std::{env, path::PathBuf, process::Command};

fn run(command: &mut Command, what: &str) {
    let status = command
        .status()
        .unwrap_or_else(|error| panic!("{what}: cannot start ({error})"));
    assert!(status.success(), "{what} failed");
}

fn main() {
    println!("cargo:rerun-if-changed=linker.ld");
    println!("cargo:rerun-if-changed=../../user/x86_32");

    // User-mode test programs: static Linux i386 ELF executables, written in
    // assembly in this repository, embedded into the kernel image.
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR missing"));
    for program in ["hello", "crash", "lee"] {
        let source = format!("../../user/x86_32/{program}.asm");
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
    }
}
