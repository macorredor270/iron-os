//! The little of `std` that the tests use, on IRON OS.

pub mod sync {
    pub use core::sync::atomic;
}

pub mod time {
    use iron_rt::sys;

    const MONOTONIC: usize = 1;

    pub struct Instant(u64);

    impl Instant {
        pub fn now() -> Instant {
            let now = sys::clock_gettime(MONOTONIC).unwrap_or_default();
            Instant(now.sec as u64 * 1_000_000_000 + now.nsec as u64)
        }

        pub fn nanos(&self) -> u64 {
            self.0
        }

        pub fn elapsed(&self) -> core::time::Duration {
            core::time::Duration::from_nanos(Instant::now().0 - self.0)
        }
    }
}

pub mod thread {
    use alloc::boxed::Box;
    use iron_rt::sys;

    const PAGE: usize = 4096;
    const PROT_READ_WRITE: usize = 3;

    /// Runs `run` on a stack of `size` bytes with a guard page below it.
    pub fn on_stack<F: FnOnce()>(size: usize, run: F) {
        extern "C" fn enter<F: FnOnce()>(run: *mut Option<F>) {
            // SAFETY: `on_stack` passes its own live variable.
            if let Some(run) = unsafe { (*run).take() } {
                run();
            }
        }
        let low = sys::mmap_anon(size + PAGE, PROT_READ_WRITE).expect("a stack");
        sys::mprotect(low, PAGE, 0).expect("its guard page");
        let mut run = Some(run);
        switch(low + PAGE + size, enter::<F>, &raw mut run);
        let _ = sys::munmap(low, size + PAGE);
    }

    #[cfg(target_arch = "aarch64")]
    fn switch<T>(top: usize, enter: extern "C" fn(*mut T), with: *mut T) {
        // SAFETY: `top` is the aligned end of a private mapping that stays; the
        // stack pointer is kept in `x20`, which `enter` preserves.
        unsafe {
            core::arch::asm!(
                "mov x20, sp",
                "mov sp, {top}",
                "blr {enter}",
                "mov sp, x20",
                top = in(reg) top,
                enter = in(reg) enter,
                in("x0") with,
                out("x20") _,
                clobber_abi("C"),
            );
        }
    }

    #[cfg(target_arch = "x86_64")]
    fn switch<T>(top: usize, enter: extern "C" fn(*mut T), with: *mut T) {
        // SAFETY: as above, with `r12`.
        unsafe {
            core::arch::asm!(
                "mov r12, rsp",
                "mov rsp, {top}",
                "call {enter}",
                "mov rsp, r12",
                top = in(reg) top,
                enter = in(reg) enter,
                in("rdi") with,
                out("r12") _,
                clobber_abi("C"),
            );
        }
    }

    #[cfg(target_arch = "x86")]
    fn switch<T>(top: usize, enter: extern "C" fn(*mut T), with: *mut T) {
        // SAFETY: as above, with `edi`; the argument goes on the new stack.
        unsafe {
            core::arch::asm!(
                "mov edi, esp",
                "mov esp, {top}",
                "sub esp, 12",
                "push {with}",
                "call {enter}",
                "mov esp, edi",
                top = in(reg) top,
                enter = in(reg) enter,
                with = in(reg) with,
                out("edi") _,
                clobber_abi("C"),
            );
        }
    }

    /// A "thread" that runs when it is spawned, on the stack it asked for.
    pub struct Builder(usize);

    pub struct Done<T>(T);

    impl<T> Done<T> {
        pub fn join(self) -> Result<T, Box<dyn core::any::Any>> {
            Ok(self.0)
        }
    }

    impl Builder {
        pub fn new() -> Builder {
            Builder(super::super::STACK)
        }

        pub fn stack_size(self, size: usize) -> Builder {
            Builder(size)
        }

        pub fn spawn<T, F: FnOnce() -> T>(self, run: F) -> Result<Done<T>, i64> {
            let mut out = None;
            on_stack(self.0, || out = Some(run()));
            Ok(Done(out.expect("it ran")))
        }
    }
}
