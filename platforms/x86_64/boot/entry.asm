; IRON OS x86-64 entry point.
; Path A: our BIOS boot sector loads this image at 0x100000 and enters _start32
;         in 32-bit protected mode (EAX = 0x49524F4E 'IRON', EBX = 0x1000 E820).
; Path B: GRUB or IRON Guardian loads the ELF using Multiboot2 and enters
;         _start32 in 32-bit protected mode (EAX = 0x36D76289, EBX = info).
; The 32-bit trampoline builds temporary identity paging and enters long mode.

BITS 32
section .boot32 progbits alloc exec nowrite align=16
global _start32
extern kernel_main
extern __bss_start
extern __bss_end

_start32:
    ; Multiboot2 guarantees only flat 32-bit protected mode, no paging, A20,
    ; and EAX/EBX: no usable stack or GDT.
    cli
    cld
    mov [boot_magic], eax
    mov [boot_info], ebx
    mov esp, early_stack_top
    lgdt [gdt_pointer]
    jmp 0x08:pm_continue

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
    times 24 db 0                ; room for tools/multiboot2-gfx.py

section .boot32
pm_continue:
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov fs, ax
    mov gs, ax
    mov ss, ax

    cmp dword [boot_magic], 0x36D76289   ; Multiboot2
    je .magic_ok
    cmp dword [boot_magic], 0x49524F4E   ; IRON bootloader
    mov esi, bad_magic_message
    jne early_fail
.magic_ok:
    ; CPUID exists if EFLAGS.ID can be flipped.
    mov esi, no_long_mode_message
    pushfd
    pop eax
    mov ecx, eax
    xor eax, 1 << 21
    push eax
    popfd
    pushfd
    pop eax
    cmp eax, ecx
    je early_fail
    mov eax, 0x80000000
    cpuid
    cmp eax, 0x80000001
    jb early_fail
    mov eax, 0x80000001
    cpuid
    test edx, 1 << 29                    ; long mode
    jz early_fail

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

; ESI = message. COM1 and VGA text, then halt.
early_fail:
    mov edi, 0xB8000
.print:
    lodsb
    test al, al
    jz .halt
    mov dx, 0x3F8
    out dx, al
    mov ah, 0x4F
    stosw
    jmp .print
.halt:
    cli
    hlt
    jmp .halt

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

bad_magic_message:
    db "IRON OS: unknown boot protocol (need Multiboot2 or the IRON loader)", 0
no_long_mode_message:
    db "IRON OS x86-64: this CPU has no long mode (use the x86_32 kernel)", 0

gdt_pointer:
    dw gdt64_end - gdt64 - 1
    dd gdt64

section .boot.data progbits alloc noexec write align=4
boot_magic:
    dd 0
boot_info:
    dd 0
align 16
    times 64 db 0
early_stack_top:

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
