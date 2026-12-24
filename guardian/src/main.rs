//! IRON Guardian: the level above the whole system.
//!
//! G1 (this stage): loaded by IRON OS's own MBR before anything else. It owns
//! the protected disk zone (known-good kernels, password), offers a rescue
//! terminal reachable only at boot and with a password, and launches IRON OS
//! through Multiboot2: the 64-bit kernel when the CPU has long mode, the
//! 32-bit one otherwise. Hardware isolation (hypervisor) arrives in G2/G3.

#![no_std]
#![no_main]
extern crate alloc;

mod console;
mod disk;
mod launch;
mod lz;
mod rescue;
mod snapshot;
mod store;

use alloc::vec::Vec;
use console::{put_dec, puts};
use core::arch::global_asm;
use core::panic::PanicInfo;
use iron_core::heap::KernelHeap;

global_asm!(
    r#"
    .section .boot16, "ax"
    .code16
    .global guardian_boot16
guardian_boot16:
    cli
    cld
    mov ax, cs
    mov ds, ax
    xor ax, ax
    mov ss, ax
    mov sp, 0x7c00
    /* A20, as in mbr.asm: verified after the BIOS, port 0x92 and the
       keyboard controller. */
    xor ax, ax
    mov fs, ax
    mov ax, 0xffff
    mov gs, ax
    call 20f
    jnz 25f
    mov ax, 0x2401
    int 0x15
    call 20f
    jnz 25f
    in al, 0x92
    or al, 0x02
    and al, 0xfe
    out 0x92, al
    call 20f
    jnz 25f
    call 22f
    mov al, 0xd1
    out 0x64, al
    call 22f
    mov al, 0xdf
    out 0x60, al
    call 22f
    mov cx, 0xffff
21:
    call 20f
    jnz 25f
    loop 21b
    mov dx, 0x3f8                /* "E3": A20 cannot be enabled */
    mov al, 'E'
    out dx, al
    mov al, '3'
    out dx, al
    mov ax, 0x0e45
    xor bx, bx
    int 0x10
    mov ax, 0x0e33
    int 0x10
    cli
    hlt
20: /* ZF clear if A20 is on: the boot signature against its 1 MiB alias. */
    mov ax, word ptr fs:[0x7dfe]
    cmp ax, word ptr gs:[0x7e0e]
    jne 23f
    not word ptr fs:[0x7dfe]
    mov ax, word ptr fs:[0x7dfe]
    cmp ax, word ptr gs:[0x7e0e]
    not word ptr fs:[0x7dfe]
23: ret
22: /* Bounded wait for the keyboard controller. */
    mov cx, 0xffff
24:
    in al, 0x64
    test al, 0x02
    loopnz 24b
    ret
25:
    /* BIOS E820 map at 0x1000: +0 count, +4 entry size (24), +8 entries. */
    xor ax, ax
    mov es, ax
    mov byte ptr es:[0x5e0], dl  /* BIOS boot drive, from the MBR */
    mov di, 0x1008
    xor ebx, ebx
    xor bp, bp
    sti
2:
    mov eax, 0xe820
    mov edx, 0x534d4150
    mov ecx, 24
    mov dword ptr es:[di + 20], 1
    int 0x15
    jc 4f
    cmp eax, 0x534d4150
    jne 4f
    jcxz 3f
    inc bp
    add di, 24
3:
    test ebx, ebx
    jz 4f
    cmp bp, 128
    jb 2b
4:
    cli
    mov word ptr es:[0x1000], bp
    mov word ptr es:[0x1002], 0
    mov dword ptr es:[0x1004], 24
    .byte 0x0f, 0x01, 0x16       /* lgdt [disp16], DS base = 0x10000 */
    .short guardian_boot_gdt_pointer - guardian_boot16
    mov eax, cr0
    or eax, 1
    mov cr0, eax
    .byte 0x66, 0xea             /* jmp dword 0x08:guardian_pm */
    .long guardian_pm
    .short 0x08
    .code32
guardian_pm:
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov fs, ax
    mov gs, ax
    mov ss, ax
    mov esp, 0x7c00
    /* CPUID and SSE2 are required by the Rust code. */
    pushfd
    pop eax
    mov ecx, eax
    xor eax, 0x00200000
    push eax
    popfd
    pushfd
    pop eax
    cmp eax, ecx
    je 9f
    mov eax, 1
    cpuid
    test edx, 0x04000000
    jz 9f
    /* Move the payload to its link address (8 MiB), clear BSS and stack. */
    mov esi, offset __payload_load
    mov edi, offset __payload_start
    mov ecx, offset __payload_end
    sub ecx, edi
    rep movsb
    mov edi, offset __bss_start
    mov ecx, offset __stack_top
    sub ecx, edi
    xor eax, eax
    rep stosb
    mov eax, cr0
    and eax, 0xfffffffb
    or eax, 0x00000002
    mov cr0, eax
    mov eax, cr4
    or eax, 0x00000600
    mov cr4, eax
    /* From here on nothing below 1 MiB is needed: kernels get loaded there. */
    lgdt [guardian_gdt_pointer]
    .byte 0xea                   /* jmp 0x08:guardian_reload */
    .long guardian_reload
    .short 0x08
9:  mov esi, offset guardian_no_sse2
    mov dx, 0x3f8
8:  lodsb
    test al, al
    jz 7f
    out dx, al
    jmp 8b
7:  cli
    hlt
    jmp 7b
guardian_no_sse2:
    .asciz "\r\nIRON Guardian: CPU without CPUID/SSE2 is not supported\r\n"

    /*
     * guardian_bios_disk(function, drive) -> status | carry << 8
     * Calls INT 13h in real mode (AH = function, DL = drive, DS:SI = 0:0x600)
     * and comes back to 32-bit protected mode. Lives here, below 64 KiB of
     * 0x10000, because real mode needs it; scratch at 0x5F0-0x5FF, real-mode
     * stack below 0x7000. The GDTR and the real-mode IVT stay valid: the
     * Guardian never loads an IDT.
     */
    .code32
    .global guardian_bios_disk
guardian_bios_disk:
    pushad
    mov eax, [esp + 36]
    mov [0x5f0], eax
    mov eax, [esp + 40]
    mov [0x5f4], eax
    mov [0x5f8], esp
    .byte 0xea                   /* jmp 0x18:guardian_pm16 (16-bit, base 0x10000) */
    .long guardian_pm16 - guardian_boot16
    .short 0x18
    .code16
guardian_pm16:
    mov ax, 0x20
    mov ds, ax
    mov es, ax
    mov fs, ax
    mov gs, ax
    mov ss, ax
    mov eax, cr0
    and eax, 0xfffffffe
    mov cr0, eax
    .byte 0xea                   /* jmp 0x1000:guardian_real */
    .short guardian_real - guardian_boot16
    .short 0x1000
guardian_real:
    xor ax, ax
    mov ds, ax
    mov es, ax
    mov fs, ax
    mov gs, ax
    mov ss, ax
    mov sp, 0x7000
    sti
    mov ah, byte ptr [0x5f0]
    xor al, al
    mov dl, byte ptr [0x5f4]
    mov si, 0x600
    int 0x13
    setc cl
    cli
    mov byte ptr [0x5fc], ah
    mov byte ptr [0x5fd], cl
    mov eax, cr0
    or eax, 1
    mov cr0, eax
    .byte 0x66, 0xea             /* jmp dword 0x08:guardian_back32 */
    .long guardian_back32
    .short 0x08
    .code32
guardian_back32:
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov fs, ax
    mov gs, ax
    mov ss, ax
    mov esp, [0x5f8]
    popad
    movzx eax, word ptr [0x5fc]
    ret

    .balign 8
guardian_boot_gdt:
    .quad 0x0000000000000000
    .quad 0x00cf9a000000ffff
    .quad 0x00cf92000000ffff
guardian_boot_gdt_end:
guardian_boot_gdt_pointer:
    .short guardian_boot_gdt_end - guardian_boot_gdt - 1
    .long guardian_boot_gdt

    .section .text.guardian_entry, "ax"
guardian_reload:
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov fs, ax
    mov gs, ax
    mov ss, ax
    mov esp, offset __stack_top
    and esp, -16
    sub esp, 12
    push 0x1000
    call guardian_main
6:  cli
    hlt
    jmp 6b

    .section .rodata.guardian_gdt, "a"
    .balign 8
guardian_gdt:
    .quad 0x0000000000000000
    .quad 0x00cf9a000000ffff     /* 0x08: ring-0 32-bit code, flat */
    .quad 0x00cf92000000ffff     /* 0x10: ring-0 data, flat */
    .quad 0x00009a010000ffff     /* 0x18: 16-bit code, base 0x10000 (BIOS calls) */
    .quad 0x000092000000ffff     /* 0x20: 16-bit data, base 0 */
guardian_gdt_end:
guardian_gdt_pointer:
    .short guardian_gdt_end - guardian_gdt - 1
    .long guardian_gdt
"#
);

/// Start of the memory the Guardian keeps for itself (never given to IRON OS).
pub const GUARDIAN_BASE: u64 = 0x0080_0000;
pub const GUARDIAN_SIZE: u64 = 0x0080_0000;

/// Room for one kernel slot and what works on it.
const HEAP_SIZE: usize = 6 << 20;

#[global_allocator]
static HEAP: KernelHeap = KernelHeap::new();

#[repr(C, align(16))]
struct HeapMemory([u8; HEAP_SIZE]);
static mut HEAP_MEMORY: HeapMemory = HeapMemory([0; HEAP_SIZE]);

/// One BIOS E820 entry: base, length, type.
#[derive(Clone, Copy)]
pub struct E820 {
    pub base: u64,
    pub length: u64,
    pub kind: u32,
}

fn read_e820(address: usize) -> Vec<E820> {
    // SAFETY: written by the real-mode trampoline; bounded to 128 entries.
    unsafe {
        let count = ((address as *const u16).read_volatile() as usize).min(128);
        (0..count)
            .map(|index| {
                let entry = (address + 8 + index * 24) as *const u8;
                E820 {
                    base: entry.cast::<u64>().read_unaligned(),
                    length: entry.add(8).cast::<u64>().read_unaligned(),
                    kind: entry.add(16).cast::<u32>().read_unaligned(),
                }
            })
            .collect()
    }
}

#[unsafe(no_mangle)]
extern "C" fn guardian_main(e820_address: u32) -> ! {
    console::init();
    {
        use iron_core::style::{BOLD_WHITE, GREY, RESET, YELLOW};
        for part in [
            "\n",
            BOLD_WHITE,
            "IRON Guardian",
            RESET,
            GREY,
            " · ",
            RESET,
            YELLOW,
            "rescue and verified boot",
            RESET,
            "\n",
            GREY,
            "────────────────────────────────────────────────────────────",
            RESET,
            "\n",
        ] {
            console::puts_raw(part);
        }
    }
    // SAFETY: the static buffer is used only by the heap.
    unsafe { HEAP.add_region((&raw mut HEAP_MEMORY) as usize, HEAP_SIZE) };
    let memory = read_e820(e820_address as usize);
    let ram: u64 = memory
        .iter()
        .filter(|entry| entry.kind == 1)
        .map(|entry| entry.length)
        .sum();
    puts("[guardian] RAM ");
    put_dec(ram >> 20);
    puts(" MiB, CPU ");
    puts(if launch::long_mode() {
        "with 64-bit long mode\n"
    } else {
        "32-bit only\n"
    });
    if ram < 32 << 20 {
        puts("[guardian] at least 32 MiB of RAM are required\n");
    }

    match disk::init() {
        Ok(sectors) => {
            puts("[guardian] disk: ");
            put_dec(sectors / 2048);
            puts(" MiB (BIOS drive ");
            console::put_hex_bytes(&[disk::drive()]);
            puts(")\n");
        }
        Err(message) => {
            puts("[guardian] disk error: ");
            puts(message);
            puts("\n");
            rescue::enter(&memory);
        }
    }

    if rescue::offer() {
        rescue::enter(&memory);
    }
    if let Err(message) = launch::boot_default(&memory) {
        puts("[guardian] cannot start IRON OS: ");
        puts(message);
        puts("\n");
    }
    rescue::enter(&memory)
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    puts("\n[guardian] PANIC");
    if let Some(location) = info.location() {
        puts(" at ");
        puts(location.file());
        puts(":");
        put_dec(location.line() as u64);
    }
    puts("\n");
    loop {
        // SAFETY: stop for good.
        unsafe { core::arch::asm!("cli; hlt", options(nomem, nostack)) };
    }
}
