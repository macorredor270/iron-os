#![no_std]
#[cfg(feature = "alloc")]
pub mod cred;
pub mod entropy;
pub mod errno;
#[cfg(feature = "alloc")]
pub mod fb;
#[cfg(feature = "alloc")]
pub mod files;
#[cfg(feature = "alloc")]
pub mod fileshell;
pub mod frame_allocator;
pub mod heap;
#[cfg(feature = "alloc")]
pub mod initramfs;
#[cfg(feature = "alloc")]
pub mod inotify;
#[cfg(feature = "alloc")]
pub mod linux;
pub mod logo;
pub mod memory;
pub mod memtest;
#[cfg(feature = "alloc")]
pub mod mounts;
#[cfg(feature = "alloc")]
pub mod net;
#[cfg(feature = "alloc")]
pub mod pack;
pub mod pc;
#[cfg(all(feature = "alloc", any(target_arch = "x86", target_arch = "x86_64")))]
pub mod pic;
#[cfg(feature = "alloc")]
pub mod pipe;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub mod port;
pub mod power;
#[cfg(feature = "alloc")]
pub mod process;
#[cfg(feature = "alloc")]
pub mod pty;
pub mod rtc;
pub mod runtime;
#[cfg(feature = "alloc")]
pub mod sandbox;
#[cfg(feature = "alloc")]
pub mod sched;
pub mod style;
pub mod sync;
pub mod terminal;
pub mod text;
#[cfg(feature = "alloc")]
pub mod tty;
pub mod usb;
#[cfg(feature = "alloc")]
pub mod vfs;
#[cfg(feature = "alloc")]
pub mod virtio;

/// Memory statistics reported by the architecture layer.
#[derive(Clone, Copy, Debug, Default)]
pub struct MemoryInfo {
    pub usable_bytes: u64,
    pub free_frame_bytes: u64,
    pub heap_bytes: usize,
    pub heap_used_bytes: usize,
    pub heap_free_blocks: usize,
}

/// What the welcome banner shows about the machine.
#[derive(Clone, Copy, Debug)]
pub struct SystemInfo {
    cpu: [u8; 48],
    cpu_length: usize,
    /// How the kernel was started ("IRON Guardian", "GRUB (Multiboot2)"...).
    pub boot: &'static str,
    /// Console devices ("serial · VGA · keyboard es").
    pub console: &'static str,
    /// IRON Guardian protects this machine.
    pub guardian: bool,
    /// Subsystems and whether they are working (✓) or pending (○).
    pub components: &'static [(&'static str, bool)],
}

/// Components of the active architectures (x86-64, x86-32, AArch64).
pub const ACTIVE_COMPONENTS: &[(&str, bool)] = &[
    ("Memory", true),
    ("Interrupts", true),
    ("Scheduler", true),
    ("User mode", true),
    ("TTY", true),
    ("Files", true),
    ("Disk", false),
    ("Network", false),
    ("SSH", false),
];

/// Components of a boot-only (frozen) architecture.
pub const BOOT_ONLY_COMPONENTS: &[(&str, bool)] = &[
    ("Serial terminal", true),
    ("Memory", false),
    ("Interrupts", false),
    ("Scheduler", false),
];

impl Default for SystemInfo {
    fn default() -> Self {
        Self::new("unknown CPU", "unknown", "serial", false)
    }
}

impl SystemInfo {
    pub fn new(cpu: &str, boot: &'static str, console: &'static str, guardian: bool) -> Self {
        let mut info = Self {
            cpu: [0; 48],
            cpu_length: 0,
            boot,
            console,
            guardian,
            components: BOOT_ONLY_COMPONENTS,
        };
        info.set_cpu(cpu.as_bytes());
        info
    }

    /// Sets the CPU name from raw bytes (e.g. the CPUID brand string):
    /// trims NULs and spaces and collapses repeated spaces.
    pub fn set_cpu(&mut self, raw: &[u8]) {
        self.cpu_length = 0;
        let mut last_space = true;
        for &byte in raw.iter().take_while(|&&byte| byte != 0) {
            let space = byte == b' ';
            if (space && last_space) || !(0x20..0x7f).contains(&byte) {
                continue;
            }
            if self.cpu_length < self.cpu.len() {
                self.cpu[self.cpu_length] = byte;
                self.cpu_length += 1;
            }
            last_space = space;
        }
        while self.cpu_length > 0 && self.cpu[self.cpu_length - 1] == b' ' {
            self.cpu_length -= 1;
        }
    }

    pub fn cpu(&self) -> &str {
        core::str::from_utf8(&self.cpu[..self.cpu_length]).unwrap_or("unknown CPU")
    }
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
    /// Machine description for the welcome banner.
    fn system_info(&mut self) -> SystemInfo {
        SystemInfo::default()
    }
}

pub mod boot_info;
pub mod crypto;
#[cfg(feature = "alloc")]
pub mod e1000;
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
