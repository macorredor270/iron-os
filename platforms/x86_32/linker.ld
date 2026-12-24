OUTPUT_FORMAT(elf32-i386)
OUTPUT_ARCH(i386)
ENTRY(_start)

/*
 * Linked at 0x100000 (1 MiB) so IRON OS's BIOS loader (platforms/x86_64/boot/mbr.asm) copies
 * the image above the 1 MiB mark without the conventional-memory 512 KiB
 * limit. The code, data, BSS and stack stay in the 0..4 MiB supervisor window
 * (checked by build.sh); the packed programs follow them.
 */
SECTIONS {
    . = 0x00100000;
    __kernel_start = .;
    /* _start sits at 0x100000 for the native MBR; Multiboot2 stays in the first 32 KiB. */
    .boot : { KEEP(*(.text.boot)) }
    .multiboot2 ALIGN(8) : { KEEP(*(.multiboot2)) }
    .text ALIGN(16) : { *(.text .text.*) }
    .rodata ALIGN(16) : { *(.rodata .rodata.*) }
    .data ALIGN(16) : { *(.data .data.*) }
    /* The stack is part of the segment: a loader may place its data in any gap. */
    .bss (NOLOAD) : ALIGN(16) {
        __bss_start = .; *(.bss .bss.* COMMON) __bss_end = .;
        . = ALIGN(16); __stack_bottom = .; . += 32768; __stack_top = .;
    }
    /* Read once at boot through the direct map, then its memory is freed. */
    .initramfs ALIGN(0x1000) : { __initramfs_start = .; KEEP(*(.initramfs)) . = ALIGN(0x1000); }
    __kernel_end = .;
    /DISCARD/ : { *(.eh_frame .eh_frame_hdr .comment .note .note.*) }
}
