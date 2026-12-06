#![no_std]
pub mod frame_allocator;
pub mod heap;
#[cfg(feature = "alloc")]
pub mod linux;
pub mod memory;
pub mod memtest;
pub mod pc;
#[cfg(feature = "alloc")]
pub mod process;
pub mod runtime;
#[cfg(feature = "alloc")]
pub mod sched;
pub mod sync;
pub mod terminal;
pub mod text;
#[cfg(feature = "alloc")]
pub mod tty;

/// Memory statistics reported by the architecture layer.
#[derive(Clone, Copy, Debug, Default)]
pub struct MemoryInfo {
    pub usable_bytes: u64,
    pub free_frame_bytes: u64,
    pub heap_bytes: usize,
    pub heap_used_bytes: usize,
    pub heap_free_blocks: usize,
}

/// Architecture-independent byte console contract.
pub trait Console {
    fn write_byte(&mut self, byte: u8);
    fn read_byte(&mut self) -> Option<u8>;
    fn halt(&mut self) -> !;
    /// Memory statistics; `None` when memory management is not enabled.
    fn memory_info(&mut self) -> Option<MemoryInfo> {
        None
    }
    /// Called while waiting for input. Architectures with interrupts halt
    /// the CPU until the next interrupt instead of spinning.
    fn idle(&mut self) {
        core::hint::spin_loop();
    }
    /// Milliseconds since the timer started; `None` without a timer.
    fn uptime_ms(&mut self) -> Option<u64> {
        None
    }
    /// Architecture-specific commands (diagnostics). Returns false when the
    /// command is unknown to the architecture.
    fn arch_command(&mut self, _command: &str, _arguments: &str) -> bool {
        false
    }
}

pub mod boot_info;
pub mod crypto;
pub mod elf;
#[cfg(feature = "alloc")]
pub mod exec;
pub mod fdt;
pub mod ssh;

#[cfg(test)]
mod tests {
    #[test]
    fn sha256_known_answer_tests_pass() {
        assert!(crate::crypto::self_test());
    }

    #[test]
    fn text_self_test_passes() {
        assert!(crate::text::self_test());
    }

    #[test]
    fn ssh_packet_framing_round_trip_passes() {
        assert!(crate::ssh::self_test());
    }
}
