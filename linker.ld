OUTPUT_FORMAT(elf64-x86-64)
OUTPUT_ARCH(i386:x86-64)
ENTRY(_start32)

PHDRS
{
    text PT_LOAD FLAGS(5);
    data PT_LOAD FLAGS(6);
}

SECTIONS
{
    . = 0x00010000;

    /* Must remain near the start of the ELF for GRUB Multiboot2 scanning. */
    .boot16 : { KEEP(*(.boot16)) } :text
    .multiboot2 ALIGN(8) : { KEEP(*(.multiboot2)) } :text
    .boot32 ALIGN(16) : { KEEP(*(.boot32)) } :text
    .bootro ALIGN(16) : { KEEP(*(.bootro)) } :text
    .text ALIGN(0x1000) : { *(.text .text.*) } :text
    .rodata ALIGN(0x1000) : { *(.rodata .rodata.*) } :text

    .data ALIGN(0x1000) :
    {
        *(.boot.data)
        *(.data .data.*)
        *(.got .got.*)
    } :data

    .bss ALIGN(0x1000) (NOLOAD) :
    {
        __bss_start = .;
        *(.boot.bss)
        *(COMMON)
        *(.bss .bss.*)
        __bss_end = .;
    } :data

    /DISCARD/ :
    {
        *(.eh_frame .eh_frame_hdr)
        *(.comment)
        *(.note .note.*)
    }
}
