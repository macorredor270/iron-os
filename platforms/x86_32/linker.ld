OUTPUT_FORMAT(elf32-i386)
OUTPUT_ARCH(i386)
ENTRY(_start)

/*
 * Linked at 0x10000 so IRON OS's real-mode BIOS loader (boot/mbr.asm) can load
 * the raw image directly; Multiboot2 loaders place the ELF at the same address.
 * The whole image, including BSS and stack, must end below 0x80000
 * (checked by build.sh).
 */
SECTIONS {
    . = 0x00010000;
    /* Must be first: the native loader jumps to 0x1000:0000. */
    .boot16 : { KEEP(*(.boot16)) }
    /* Must stay within the first 32 KiB of the file for Multiboot2. */
    .multiboot2 ALIGN(8) : { KEEP(*(.multiboot2)) }
    .text ALIGN(16) : { KEEP(*(.text.boot)) *(.text .text.*) }
    .rodata ALIGN(16) : { *(.rodata .rodata.*) }
    .data ALIGN(16) : { *(.data .data.*) }
    .bss (NOLOAD) : ALIGN(16) { __bss_start = .; *(.bss .bss.* COMMON) __bss_end = .; }
    . = ALIGN(16); __stack_bottom = .; . += 32768; __stack_top = .;
    /DISCARD/ : { *(.eh_frame .eh_frame_hdr .comment .note .note.*) }
}
