//! Initial user stack in the Linux/System V layout:
//!
//! ```text
//! sp ->  argc
//!        argv[0] .. argv[argc-1], NULL
//!        envp[0] .. NULL
//!        auxv (type, value) pairs .. AT_NULL
//!        padding
//!        16 random bytes (AT_RANDOM), platform string, argument and
//!        environment strings
//! top
//! ```
//! `sp` is 16-byte aligned, as both the x86-64 and AArch64 ABIs require at
//! process entry (and the i386 ABI accepts).

extern crate alloc;

use alloc::vec::Vec;

pub const AT_NULL: u64 = 0;
pub const AT_PHDR: u64 = 3;
pub const AT_PHENT: u64 = 4;
pub const AT_PHNUM: u64 = 5;
pub const AT_PAGESZ: u64 = 6;
pub const AT_BASE: u64 = 7;
pub const AT_FLAGS: u64 = 8;
pub const AT_ENTRY: u64 = 9;
pub const AT_UID: u64 = 11;
pub const AT_EUID: u64 = 12;
pub const AT_GID: u64 = 13;
pub const AT_EGID: u64 = 14;
pub const AT_PLATFORM: u64 = 15;
pub const AT_HWCAP: u64 = 16;
pub const AT_CLKTCK: u64 = 17;
pub const AT_SECURE: u64 = 23;
pub const AT_RANDOM: u64 = 25;
pub const AT_EXECFN: u64 = 31;

/// A built stack: copy `bytes` to virtual address `base` and start the
/// process with the stack pointer at `stack_pointer` (== `base`).
pub struct InitialStack {
    pub base: u64,
    pub stack_pointer: u64,
    pub bytes: Vec<u8>,
}

/// Builds the stack image ending at `top`. `word` is the pointer size (8 or
/// 4). `auxv` must not contain AT_RANDOM, AT_PLATFORM, AT_EXECFN or AT_NULL;
/// they are added here.
pub fn build(
    top: u64,
    word: usize,
    arguments: &[&str],
    environment: &[&str],
    auxv: &[(u64, u64)],
    platform: &str,
    random: [u8; 16],
) -> InitialStack {
    assert!(word == 8 || word == 4);
    // Strings first, growing down from the top.
    let mut strings: Vec<u8> = Vec::new();
    let mut offsets_from_top: Vec<usize> = Vec::new();
    let mut push_string = |text: &[u8], nul: bool| -> usize {
        strings.splice(0..0, text.iter().copied().chain(nul.then_some(0)));
        strings.len()
    };
    let random_offset = push_string(&random, false);
    let platform_offset = push_string(platform.as_bytes(), true);
    for text in environment.iter().rev() {
        offsets_from_top.push(push_string(text.as_bytes(), true));
    }
    let environment_offsets: Vec<usize> = offsets_from_top.drain(..).rev().collect();
    for text in arguments.iter().rev() {
        offsets_from_top.push(push_string(text.as_bytes(), true));
    }
    let argument_offsets: Vec<usize> = offsets_from_top.drain(..).rev().collect();
    let address_of = |offset: usize| top - offset as u64;

    let mut words: Vec<u64> = Vec::new();
    words.push(arguments.len() as u64);
    words.extend(argument_offsets.iter().map(|&offset| address_of(offset)));
    words.push(0);
    words.extend(environment_offsets.iter().map(|&offset| address_of(offset)));
    words.push(0);
    for &(kind, value) in auxv {
        words.extend([kind, value]);
    }
    words.extend([AT_RANDOM, address_of(random_offset)]);
    words.extend([AT_PLATFORM, address_of(platform_offset)]);
    if let Some(&first) = argument_offsets.first() {
        words.extend([AT_EXECFN, address_of(first)]);
    }
    words.extend([AT_NULL, 0]);

    let table_bytes = words.len() * word;
    let strings_start = top - strings.len() as u64;
    let stack_pointer = (strings_start - table_bytes as u64) & !0xf;
    let mut bytes = Vec::with_capacity((top - stack_pointer) as usize);
    for value in &words {
        if word == 8 {
            bytes.extend_from_slice(&value.to_le_bytes());
        } else {
            bytes.extend_from_slice(&(*value as u32).to_le_bytes());
        }
    }
    bytes.resize((strings_start - stack_pointer) as usize, 0);
    bytes.extend_from_slice(&strings);
    InitialStack {
        base: stack_pointer,
        stack_pointer,
        bytes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word_at(stack: &InitialStack, address: u64, word: usize) -> u64 {
        let offset = (address - stack.base) as usize;
        let bytes = &stack.bytes[offset..offset + word];
        if word == 8 {
            u64::from_le_bytes(bytes.try_into().unwrap())
        } else {
            u32::from_le_bytes(bytes.try_into().unwrap()) as u64
        }
    }

    fn string_at(stack: &InitialStack, address: u64) -> &str {
        let offset = (address - stack.base) as usize;
        let end = stack.bytes[offset..].iter().position(|&b| b == 0).unwrap();
        core::str::from_utf8(&stack.bytes[offset..offset + end]).unwrap()
    }

    #[test]
    fn linux_layout_for_64_and_32_bit() {
        for word in [8usize, 4] {
            let top = 0x7fff_f000u64;
            let stack = build(
                top,
                word,
                &["/bin/hola", "ñandú"],
                &["LANG=es_ES.UTF-8"],
                &[(AT_PAGESZ, 4096), (AT_ENTRY, 0x401000)],
                "x86_64",
                [7; 16],
            );
            assert_eq!(stack.stack_pointer % 16, 0);
            assert_eq!(stack.base + stack.bytes.len() as u64, top);
            let sp = stack.stack_pointer;
            let w = word as u64;
            assert_eq!(word_at(&stack, sp, word), 2); // argc
            assert_eq!(
                string_at(&stack, word_at(&stack, sp + w, word)),
                "/bin/hola"
            );
            assert_eq!(
                string_at(&stack, word_at(&stack, sp + 2 * w, word)),
                "ñandú"
            );
            assert_eq!(word_at(&stack, sp + 3 * w, word), 0);
            assert_eq!(
                string_at(&stack, word_at(&stack, sp + 4 * w, word)),
                "LANG=es_ES.UTF-8"
            );
            assert_eq!(word_at(&stack, sp + 5 * w, word), 0);
            // auxv
            let mut cursor = sp + 6 * w;
            let mut found_random = false;
            loop {
                let kind = word_at(&stack, cursor, word);
                let value = word_at(&stack, cursor + w, word);
                cursor += 2 * w;
                match kind {
                    AT_NULL => break,
                    AT_PAGESZ => assert_eq!(value, 4096),
                    AT_RANDOM => {
                        let offset = (value - stack.base) as usize;
                        assert_eq!(&stack.bytes[offset..offset + 16], &[7; 16]);
                        found_random = true;
                    }
                    AT_PLATFORM => assert_eq!(string_at(&stack, value), "x86_64"),
                    AT_EXECFN => assert_eq!(string_at(&stack, value), "/bin/hola"),
                    _ => {}
                }
            }
            assert!(found_random);
        }
    }
}
