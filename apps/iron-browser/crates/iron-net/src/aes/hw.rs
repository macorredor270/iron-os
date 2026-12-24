//! AES and carry-less multiplication on the CPU's own instructions. No table
//! is indexed by a secret here, so this path has no cache-timing leak.
//!
//! All the `unsafe` of the crate's ciphers is in this file and at the calls
//! into it, which `aes.rs` makes only after [`available`] has said the CPU has
//! the instructions. Loads and stores stay inside 16-byte values.

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub(super) use x86::{available, encrypt, ghash, sub_word};

#[cfg(target_arch = "aarch64")]
pub(super) use arm::{available, encrypt, ghash, sub_word};

/// Written in assembly, not intrinsics: the x86-64 user programs of IRON OS
/// are soft-float builds, where the compiler refuses `target_feature(sse2)`.
/// The kernel saves the XMM registers all the same.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
mod x86 {
    use core::arch::asm;
    #[cfg(target_arch = "x86")]
    use core::arch::x86::__cpuid;
    #[cfg(target_arch = "x86_64")]
    use core::arch::x86_64::__cpuid;

    /// Blocks encrypted side by side, to keep the cipher's pipeline full.
    const WIDE: usize = 4;

    /// CPUID leaf 1: PCLMULQDQ (bit 1) and AES (bit 25).
    pub fn available() -> bool {
        const NEEDED: u32 = 1 << 1 | 1 << 25;
        __cpuid(1).ecx & NEEDED == NEEDED
    }

    /// The S-box on each byte: AESENCLAST with a zero key, on four equal
    /// columns so that ShiftRows changes nothing.
    ///
    /// # Safety
    /// The CPU must have AES-NI.
    pub unsafe fn sub_word(word: [u8; 4]) -> [u8; 4] {
        let out: u32;
        // SAFETY: registers only; the caller vouches for the instructions.
        unsafe {
            asm!(
                "movd xmm0, {word:e}",
                "pshufd xmm0, xmm0, 0",
                "pxor xmm1, xmm1",
                "aesenclast xmm0, xmm1",
                "movd {out:e}, xmm0",
                word = in(reg) u32::from_le_bytes(word),
                out = lateout(reg) out,
                out("xmm0") _,
                out("xmm1") _,
                options(pure, nomem, nostack),
            );
        }
        out.to_le_bytes()
    }

    /// # Safety
    /// The CPU must have AES-NI.
    unsafe fn four(keys: &[[u8; 16]], blocks: &mut [[u8; 16]; WIDE]) {
        assert!(keys.len() > 2);
        // SAFETY: reads `keys.len()` keys and the four blocks, writes the four
        // blocks; the caller vouches for the instructions.
        unsafe {
            asm!(
                "movdqu xmm4, [{key}]",
                "movdqu xmm0, [{data}]",
                "movdqu xmm1, [{data} + 16]",
                "movdqu xmm2, [{data} + 32]",
                "movdqu xmm3, [{data} + 48]",
                "pxor xmm0, xmm4",
                "pxor xmm1, xmm4",
                "pxor xmm2, xmm4",
                "pxor xmm3, xmm4",
                "2:",
                "add {key}, 16",
                "movdqu xmm4, [{key}]",
                "aesenc xmm0, xmm4",
                "aesenc xmm1, xmm4",
                "aesenc xmm2, xmm4",
                "aesenc xmm3, xmm4",
                "dec {middle}",
                "jnz 2b",
                "movdqu xmm4, [{key} + 16]",
                "aesenclast xmm0, xmm4",
                "aesenclast xmm1, xmm4",
                "aesenclast xmm2, xmm4",
                "aesenclast xmm3, xmm4",
                "movdqu [{data}], xmm0",
                "movdqu [{data} + 16], xmm1",
                "movdqu [{data} + 32], xmm2",
                "movdqu [{data} + 48], xmm3",
                key = inout(reg) keys.as_ptr() => _,
                middle = inout(reg) keys.len() - 2 => _,
                data = in(reg) blocks.as_mut_ptr(),
                out("xmm0") _,
                out("xmm1") _,
                out("xmm2") _,
                out("xmm3") _,
                out("xmm4") _,
                options(nostack),
            );
        }
    }

    /// # Safety
    /// The CPU must have AES-NI.
    pub unsafe fn encrypt(keys: &[[u8; 16]], blocks: &mut [[u8; 16]]) {
        let (wide, rest) = blocks.as_chunks_mut::<WIDE>();
        for group in wide {
            // SAFETY: the caller's promise.
            unsafe { four(keys, group) }
        }
        if !rest.is_empty() {
            let mut group = [[0u8; 16]; WIDE];
            group[..rest.len()].copy_from_slice(rest);
            // SAFETY: the caller's promise.
            unsafe { four(keys, &mut group) }
            rest.copy_from_slice(&group[..rest.len()]);
        }
    }

    /// # Safety
    /// The CPU must have PCLMULQDQ.
    unsafe fn clmul(a: u64, b: u64) -> u128 {
        let mut out = 0u128;
        // SAFETY: reads 8 bytes of `a` and of `b`, writes the 16 of `out`; the
        // caller vouches for the instruction.
        unsafe {
            asm!(
                "movq xmm0, qword ptr [{a}]",
                "movq xmm1, qword ptr [{b}]",
                "pclmulqdq xmm0, xmm1, 0",
                "movdqu [{out}], xmm0",
                a = in(reg) &a,
                b = in(reg) &b,
                out = in(reg) &mut out,
                out("xmm0") _,
                out("xmm1") _,
                options(nostack),
            );
        }
        out
    }

    /// # Safety
    /// The CPU must have PCLMULQDQ.
    pub unsafe fn ghash(h: u128, aad: &[u8], ct: &[u8]) -> u128 {
        // SAFETY: the caller's promise.
        super::super::ghash_clmul(h, aad, ct, |a, b| unsafe { clmul(a, b) })
    }
}

#[cfg(target_arch = "aarch64")]
mod arm {
    use core::arch::aarch64::*;

    /// Blocks encrypted side by side, to keep the cipher's pipeline full.
    const WIDE: usize = 8;

    /// Linux answers the read of this register from user space. IRON OS does
    /// not, so there only a build that already requires the feature uses it.
    pub fn available() -> bool {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            let isar0: u64;
            // SAFETY: reads a read-only identification register, which the
            // kernel emulates for user space.
            unsafe { core::arch::asm!("mrs {}, id_aa64isar0_el1", out(reg) isar0) };
            // Bits 4..8: 1 is AES, 2 is AES and PMULL.
            (isar0 >> 4) & 15 >= 2
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            cfg!(target_feature = "aes")
        }
    }

    fn load(b: &[u8; 16]) -> uint8x16_t {
        // SAFETY: a load of exactly the 16 bytes of `b`; NEON is part of
        // every target this is built for.
        unsafe { vld1q_u8(b.as_ptr()) }
    }

    fn store(b: &mut [u8; 16], v: uint8x16_t) {
        // SAFETY: as in `load`.
        unsafe { vst1q_u8(b.as_mut_ptr(), v) }
    }

    /// The S-box on each byte: AESE with a zero key, on four equal columns so
    /// that ShiftRows changes nothing.
    #[target_feature(enable = "aes,neon")]
    pub fn sub_word(word: [u8; 4]) -> [u8; 4] {
        let mut columns = [0u8; 16];
        for c in columns.as_chunks_mut::<4>().0 {
            *c = word;
        }
        let out_v = vaeseq_u8(load(&columns), vdupq_n_u8(0));
        let mut out = [0u8; 16];
        store(&mut out, out_v);
        [out[0], out[1], out[2], out[3]]
    }

    #[target_feature(enable = "aes,neon")]
    fn rounds<const N: usize>(keys: &[[u8; 16]], blocks: &mut [[u8; 16]; N]) {
        let (last, rest) = keys.split_last().expect("round keys");
        let (before_last, middle) = rest.split_last().expect("round keys");
        let mut state = [vdupq_n_u8(0); N];
        for (s, b) in state.iter_mut().zip(blocks.iter()) {
            *s = load(b);
        }
        for key in middle {
            let k = load(key);
            for s in &mut state {
                *s = vaesmcq_u8(vaeseq_u8(*s, k));
            }
        }
        let (k, end) = (load(before_last), load(last));
        for (s, b) in state.iter().zip(blocks) {
            store(b, veorq_u8(vaeseq_u8(*s, k), end));
        }
    }

    #[target_feature(enable = "aes,neon")]
    pub fn encrypt(keys: &[[u8; 16]], blocks: &mut [[u8; 16]]) {
        let (wide, rest) = blocks.as_chunks_mut::<WIDE>();
        for group in wide {
            rounds(keys, group);
        }
        for block in rest {
            rounds(keys, core::array::from_mut(block));
        }
    }

    #[target_feature(enable = "aes,neon")]
    pub fn ghash(h: u128, aad: &[u8], ct: &[u8]) -> u128 {
        super::super::ghash_clmul(h, aad, ct, |a, b| vmull_p64(a, b))
    }
}
