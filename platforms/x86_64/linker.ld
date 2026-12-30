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
    . = 0x00100000;
    __kernel_start = .;

    /* _start32 sits at 0x100000 for the native MBR; Multiboot2 stays in the first 32 KiB. */
    .boot32 : { KEEP(*(.boot32)) } :text
    .multiboot2 ALIGN(8) : { KEEP(*(.multiboot2)) } :text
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
    /* Processes own everything from here up (USER_START). */
    ASSERT(__bss_end <= 0x200000, "the kernel must end below USER_START (0x200000)")

    /* Read once at boot through the direct map, then its memory is freed:
       it may lie above the 4 MiB supervisor window. */
    .initramfs ALIGN(0x1000) :
    {
        __initramfs_start = .;
        KEEP(*(.initramfs))
        . = ALIGN(0x1000);
    } :data
    __kernel_end = .;

    /DISCARD/ :
    {
        *(.eh_frame .eh_frame_hdr)
        *(.comment)
        *(.note .note.*)
    }
}
