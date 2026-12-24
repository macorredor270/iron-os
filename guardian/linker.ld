OUTPUT_FORMAT(elf32-i386)
OUTPUT_ARCH(i386)
ENTRY(guardian_boot16)

/*
 * IRON Guardian. The MBR loads the whole image at 0x10000 (real mode).
 * Only .boot16 runs there: it collects E820, enters protected mode and copies
 * the payload to its link address at 8 MiB, which the Guardian keeps
 * reserved for itself (8-16 MiB) when it hands the machine to IRON OS.
 */
SECTIONS {
    . = 0x00010000;
    .boot16 : { KEEP(*(.boot16)) }
    __payload_load = ALIGN(16);

    . = 0x00800000;
    __payload_start = .;
    .payload : AT(__payload_load) {
        *(.text .text.*)
        . = ALIGN(16);
        *(.rodata .rodata.*)
        . = ALIGN(16);
        *(.data .data.*)
        . = ALIGN(16);
    }
    __payload_end = .;
    /* The stack is part of the segment: a loader may place its data in any gap. */
    .bss (NOLOAD) : ALIGN(16) {
        __bss_start = .; *(.bss .bss.* COMMON) __bss_end = .;
        . = ALIGN(16); __stack_bottom = .; . += 65536; __stack_top = .;
    }
    /DISCARD/ : { *(.eh_frame .eh_frame_hdr .comment .note .note.*) }
}
