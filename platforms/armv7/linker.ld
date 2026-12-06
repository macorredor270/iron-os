OUTPUT_FORMAT(elf32-littlearm)
OUTPUT_ARCH(arm)
ENTRY(_start)
SECTIONS
{
    . = 0x40010000;
    .text : ALIGN(4096) { KEEP(*(.text.boot)) *(.text .text.*) }
    .rodata : ALIGN(4096) { *(.rodata .rodata.*) }
    .data : ALIGN(4096) { *(.data .data.*) }
    .bss (NOLOAD) : ALIGN(4096) {
        __bss_start = .;
        *(.bss .bss.* COMMON)
        __bss_end = .;
    }
    . = ALIGN(8);
    __stack_bottom = .;
    . += 32768;
    __stack_top = .;
    /DISCARD/ : { *(.ARM.exidx .ARM.extab .comment .note.*) }
}
