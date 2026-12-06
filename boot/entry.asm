; IRON OS entry points.
; Path A: our BIOS boot sector loads this image at 0x10000 and jumps to boot16_start.
; Path B: GRUB loads the ELF using Multiboot2 and enters _start32 in 32-bit protected mode.
; The common 32-bit trampoline builds temporary identity paging and enters long mode.

E820_BUFFER equ 0x1000
E820_MAX    equ 128

BITS 16
section .boot16 progbits alloc exec nowrite align=16
global boot16_start

boot16_start:
    cli
    cld
    mov ax, cs
    mov ds, ax
    mov es, ax
    ; Keep the real-mode stack below the MBR (0x7C00), never inside the
    ; kernel image that starts at 0x10000.
    xor ax, ax
    mov ss, ax
    mov sp, 0x7C00

    ; Enable A20 through the fast gate.
    in al, 0x92
    or al, 0x02
    and al, 0xFE
    out 0x92, al

    ; BIOS E820 memory map, the only reliable RAM map on BIOS machines.
    ; Layout at physical 0x1000 (IRON OS native boot info):
    ;   +0 u32 entry count, +4 u32 entry size (24), +8 entries[E820_MAX].
    ; The first MiB is always reserved by the kernel, so this stays intact.
    xor ax, ax
    mov es, ax
    mov di, E820_BUFFER + 8
    xor ebx, ebx
    xor bp, bp
    sti                          ; some BIOSes need interrupts during INT 15h
.e820_next:
    mov eax, 0xE820
    mov edx, 0x534D4150          ; 'SMAP'
    mov ecx, 24
    mov dword [es:di + 20], 1    ; valid ACPI 3.x attributes if only 20 bytes return
    int 0x15
    jc .e820_done                ; carry: unsupported, or end of list
    cmp eax, 0x534D4150
    jne .e820_done
    jcxz .e820_skip              ; zero-length reply: ignore
    inc bp
    add di, 24
.e820_skip:
    test ebx, ebx
    jz .e820_done
    cmp bp, E820_MAX
    jb .e820_next
.e820_done:
    cli
    mov word [es:E820_BUFFER], bp
    mov word [es:E820_BUFFER + 2], 0
    mov dword [es:E820_BUFFER + 4], 24

    ; Handoff values travel in ESI/EDI and are stored by 32-bit code, so no
    ; 16-bit (64 KiB-limited) address of kernel data is ever needed here.
    mov esi, 0x49524F4E          ; native IRON OS loader magic
    mov edi, E820_BUFFER

    ; Never trust a firmware/bootloader GDT.
    lgdt [gdt_pointer - 0x10000]

    mov eax, cr0
    or eax, 1
    mov cr0, eax
    jmp dword 0x08:pm_entry

BITS 32
section .multiboot2 progbits alloc noexec nowrite align=8
global multiboot2_header
multiboot2_header:
    dd 0xE85250D6
    dd 0
    dd header_end - multiboot2_header
    dd -(0xE85250D6 + (header_end - multiboot2_header))

    ; Ask GRUB for the Multiboot2 memory map.
    dw 1
    dw 1
    dd 12
    dd 6
    dd 0                         ; padding: every header tag must be 8-byte aligned

    dw 0
    dw 0
    dd 8
header_end:

section .boot32 progbits alloc exec nowrite align=16
global _start32
extern kernel_main
extern __bss_start
extern __bss_end

; GRUB Multiboot2 enters here in 32-bit protected mode.
_start32:
    cli
    cld
    mov [boot_magic], eax
    mov [boot_info], ebx
    lgdt [gdt_pointer]
    jmp 0x08:grub_pm_continue

pm_entry:
    ; Reached from our own 16-bit boot path after setting CR0.PE.
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov fs, ax
    mov gs, ax
    mov ss, ax
    mov esp, 0x90000
    mov [boot_magic], esi
    mov [boot_info], edi
    jmp setup_32

grub_pm_continue:
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov fs, ax
    mov gs, ax
    mov ss, ax
    mov esp, 0x90000

setup_32:
    cli
    cld

    ; Clear every NOLOAD byte before using BSS-backed page tables and stack.
    xor eax, eax
    mov edi, __bss_start
    mov ecx, __bss_end
    sub ecx, __bss_start
    rep stosb

    ; Four 2 MiB page directories identity-map the first 4 GiB.
    mov eax, pdpt
    or eax, 0x03
    mov [pml4], eax

    mov eax, pd0
    or eax, 0x03
    mov [pdpt + 0], eax
    mov eax, pd1
    or eax, 0x03
    mov [pdpt + 8], eax
    mov eax, pd2
    or eax, 0x03
    mov [pdpt + 16], eax
    mov eax, pd3
    or eax, 0x03
    mov [pdpt + 24], eax

    mov edi, pd0
    mov ecx, 2048
    xor ebx, ebx
.map_4g:
    mov eax, ebx
    or eax, 0x83                 ; present | writable | 2 MiB page
    mov [edi], eax
    mov dword [edi + 4], 0
    add ebx, 0x200000
    add edi, 8
    loop .map_4g

    ; Long-mode transition: PAE -> EFER.LME -> CR3 -> CR0.PG.
    mov eax, cr4
    or eax, (1 << 5)
    mov cr4, eax

    mov ecx, 0xC0000080          ; IA32_EFER
    rdmsr
    or eax, (1 << 8)             ; LME
    wrmsr

    mov eax, pml4
    mov cr3, eax

    mov eax, cr0
    or eax, (1 << 31) | (1 << 16) ; paging + supervisor write-protect
    mov cr0, eax

    jmp 0x18:long_mode_start

BITS 64
long_mode_start:
    cli
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov fs, ax
    mov gs, ax
    mov ss, ax

    mov rsp, stack_top
    and rsp, -16
    xor rbp, rbp

    mov edi, dword [rel boot_magic]
    mov esi, dword [rel boot_info]
    call kernel_main

.halt:
    cli
    hlt
    jmp .halt

section .bootro progbits alloc noexec nowrite align=8
gdt64:
    dq 0x0000000000000000
    dq 0x00CF9A000000FFFF        ; ring-0 32-bit protected-mode code
    dq 0x00CF92000000FFFF        ; ring-0 data
    dq 0x00AF9A000000FFFF        ; ring-0 64-bit long-mode code
gdt64_end:

gdt_pointer:
    dw gdt64_end - gdt64 - 1
    dd gdt64

section .boot.data progbits alloc noexec write align=4
boot_magic:
    dd 0
boot_info:
    dd 0

section .boot.bss nobits alloc noexec write align=4096
align 4096
pml4:       resq 512
pdpt:       resq 512
pd0:        resq 512
pd1:        resq 512
pd2:        resq 512
pd3:        resq 512

align 16
stack_bottom:
    resb 65536
stack_top:
