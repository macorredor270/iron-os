//! Sets `cfg(jit)` on the targets the baseline JIT has a back end for.

fn main() {
    println!("cargo::rustc-check-cfg=cfg(jit)");
    println!("cargo::rerun-if-changed=build.rs");
    let var = |name| std::env::var(name).unwrap_or_default();
    // The AArch64 back end leaves the data cache clean to the kernel, which
    // only holds under IRON OS (`target_os = "none"`).
    let jit = match var("CARGO_CFG_TARGET_ARCH").as_str() {
        "x86_64" | "x86" => true,
        "aarch64" => var("CARGO_CFG_TARGET_OS") == "none",
        _ => false,
    };
    if jit {
        println!("cargo::rustc-cfg=jit");
    }
}
