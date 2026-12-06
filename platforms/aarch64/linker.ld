OUTPUT_FORMAT(elf64-littleaarch64)
OUTPUT_ARCH(aarch64)
ENTRY(_start)

SECTIONS
{
    /* 2 MiB above RAM base: QEMU places the (1 MiB) DTB at 0x40000000 for
       bare-metal ELF images, and firmware conventions leave this gap. */
    . = 0x40200000;
    __kernel_start = .;
    .text : ALIGN(4096) { KEEP(*(.text.boot)) *(.text .text.*) }
    .rodata : ALIGN(4096) { *(.rodata .rodata.*) }
    .data : ALIGN(4096) { *(.data .data.*) }
    .bss (NOLOAD) : ALIGN(4096) {
        __bss_start = .;
        *(.bss .bss.* COMMON)
        __bss_end = .;
    }
    . = ALIGN(16);
    __stack_bottom = .;
    . += 65536;
    __stack_top = .;
    __kernel_end = .;
    /DISCARD/ : { *(.eh_frame .eh_frame_hdr) *(.comment) *(.note .note.*) }
}
