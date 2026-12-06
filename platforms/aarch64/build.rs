use std::{env, path::PathBuf, process::Command};

fn run(command: &mut Command, what: &str) {
    let status = command
        .status()
        .unwrap_or_else(|error| panic!("{what}: cannot start ({error})"));
    assert!(status.success(), "{what} failed");
}

fn main() {
    println!("cargo:rerun-if-changed=../../user/aarch64");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR missing"));
    // User-mode test programs: static Linux AArch64 ELF executables written
    // in assembly in this repository.
    for program in ["hello", "crash", "lee"] {
        let source = format!("../../user/aarch64/{program}.S");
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
    }
}
