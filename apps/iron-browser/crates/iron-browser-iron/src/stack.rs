//! A larger stack for scripts, on kernels that map it as it is touched.
//! Only x86-64 does: elsewhere an anonymous mapping takes its frames at once,
//! and the machine has to boot in 30 MB.

use core::sync::atomic::{AtomicUsize, Ordering};

static BUDGET: AtomicUsize = AtomicUsize::new(0);

/// What scripts may use of the larger stack, if there is one.
pub fn budget() -> Option<usize> {
    Some(BUDGET.load(Ordering::Relaxed)).filter(|bytes| *bytes != 0)
}

#[cfg(not(target_arch = "x86_64"))]
pub fn on_large_stack(run: extern "C" fn() -> i32) -> i32 {
    run()
}

/// Runs `run` on a new 8 MiB stack with a guard page below it, or where it is
/// when one cannot be had.
#[cfg(target_arch = "x86_64")]
pub fn on_large_stack(run: extern "C" fn() -> i32) -> i32 {
    use iron_rt::sys;
    const SIZE: usize = 8 << 20;
    const PAGE: usize = 4096;
    const PROT_READ_WRITE: usize = 3;
    let Ok(low) = sys::mmap_anon(SIZE, PROT_READ_WRITE) else {
        return run();
    };
    if sys::mprotect(low, PAGE, 0).is_err() {
        let _ = sys::munmap(low, SIZE);
        return run();
    }
    BUDGET.store(SIZE / 4 * 3, Ordering::Relaxed);
    let status: i32;
    // SAFETY: `low + SIZE` is the page-aligned end of a private writable
    // mapping that nothing else uses and that stays mapped. `rsp` is kept in
    // `r12`, which `run` preserves, and put back before the block ends.
    unsafe {
        core::arch::asm!(
            "mov r12, rsp",
            "mov rsp, {top}",
            "call {run}",
            "mov rsp, r12",
            top = in(reg) low + SIZE,
            run = in(reg) run,
            out("r12") _,
            out("eax") status,
            clobber_abi("C"),
        );
    }
    status
}
