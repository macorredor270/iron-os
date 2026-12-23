; IRON OS's own BIOS/MBR bootloader.
; Default mode: sector 0 loads a second stage (two sectors stored right after
; the kernel image, so the kernel stays at LBA 1). Stage 2 collects BIOS E820
; at 0x1000, enables A20, copies KERNEL_SECTORS from LBA 1 to 0x100000, checks
; their CRC-32 and enters 32-bit protected mode there
; (EAX = 0x49524F4E 'IRON', EBX = 0x1000).
; With -D LOAD_LOW: one sector that loads KERNEL_SECTORS at 0x10000, checks the
; CRC-32 and jumps to 0x1000:0000 in real mode (used by IRON Guardian).
;
; Only the drive passed in DL is used, so GRUB (chainloader +1) and Limine
; (BIOS chainload) can start this sector too.
;
; The CRC detects a corrupted image. It is not secure boot: whoever can write
; the disk can also rewrite the loader and the checksum.
;
; Errors print "IRON En" on screen and COM1:
;   E1 no LBA BIOS    E2 disk read    E3 A20       E4 E820 memory map
;   E5 no stage 2     E6 image checksum mismatch

BITS 16
ORG 0x7C00

%ifndef KERNEL_SECTORS
    %error "KERNEL_SECTORS must be supplied by the build script"
%endif
%ifndef KERNEL_BYTES
    %error "KERNEL_BYTES must be supplied by the build script"
%endif
%ifndef KERNEL_CRC
    %error "KERNEL_CRC must be supplied by the build script"
%endif

E820_BUFFER   equ 0x1000
E820_MAX      equ 128
BOUNCE_SEG    equ 0x2000
BOUNCE_PHYS   equ 0x20000
KERNEL_PHYS   equ 0x100000
STAGE2_MAGIC  equ 0x32535249      ; 'IRS2'
READ_ATTEMPTS equ 4
CRC_POLY      equ 0xEDB88320      ; CRC-32 as in zlib

start:
    cli
    jmp 0x0000:flat               ; some BIOSes and chainloaders enter at 07C0:0000
flat:
    xor ax, ax
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov sp, 0x7C00
    cld
    sti

    mov [boot_drive], dl

    ; Require BIOS Enhanced Disk Drive (EDD) LBA reads.
    mov bx, 0x55AA
    mov ah, 0x41
    int 0x13
    mov al, '1'
    jc fail
    cmp bx, 0xAA55
    jne fail
    test cx, 1
    jz fail

%ifdef LOAD_LOW
    mov word [remaining], KERNEL_SECTORS
    mov word [disk_packet_segment], 0x1000

read_next:
    mov ax, [remaining]
    test ax, ax
    jz verify

    cmp ax, 32
    jbe .count_ready
    mov ax, 32
.count_ready:
    mov [disk_packet_count], ax
    call read_disk

    mov ax, [disk_packet_count]
    sub [remaining], ax
    add [disk_packet_lba], ax     ; the image ends far below LBA 65536
    shl ax, 5
    add [disk_packet_segment], ax
    jmp read_next

verify:
    mov ax, 0x1000
    mov es, ax
    xor si, si
    mov ebp, KERNEL_BYTES
    or eax, -1
.byte:
    xor al, [es:si]
    mov cx, 8
.bit:
    shr eax, 1
    jnc .next_bit
    xor eax, CRC_POLY
.next_bit:
    loop .bit
    inc si
    cmp si, 16
    jne .same_paragraph
    xor si, si
    mov dx, es
    inc dx
    mov es, dx
.same_paragraph:
    dec ebp
    jnz .byte
    not eax
    cmp eax, KERNEL_CRC
    mov al, '6'
    jne fail

    cli
    mov dl, [boot_drive]
    jmp 0x1000:0x0000
%else
    mov word [disk_packet_count], 2
    mov word [disk_packet_offset], stage2
    mov dword [disk_packet_lba], 1 + KERNEL_SECTORS
    call read_disk
    cmp dword [stage2], STAGE2_MAGIC
    mov al, '5'
    jne fail
    jmp stage2_entry
%endif

; Reads the disk packet, resetting the drive between a bounded number of tries.
read_disk:
    mov bp, READ_ATTEMPTS
    mov di, [disk_packet_count]   ; a failed read may change it
.try:
    mov [disk_packet_count], di
    mov si, disk_packet
    mov dl, [boot_drive]
    mov ah, 0x42
    int 0x13
    jnc .done
    xor ah, ah
    mov dl, [boot_drive]
    int 0x13
    dec bp
    jnz .try
    mov al, '2'
    jmp fail
.done:
    ret

; AL = error code.
fail:
    mov [error_code], al
    xor ax, ax
    mov ds, ax
    mov si, error_message
.print:
    lodsb
    test al, al
    jz .halt
    mov ah, al
    mov dx, 0x3FD
    mov cx, 0xFFFF
.wait:
    in al, dx
    test al, 0x20
    loopz .wait
    mov al, ah
    mov dx, 0x3F8
    out dx, al
    mov ah, 0x0E
    mov bx, 0x0007
    int 0x10
    jmp .print
.halt:
    cli
    hlt
    jmp .halt

error_message: db "IRON E"
error_code:    db "?", 13, 10, 0
boot_drive:    db 0
remaining:     dw 0

align 4
disk_packet:
    db 0x10
    db 0
disk_packet_count:
    dw 0
disk_packet_offset:
    dw 0
disk_packet_segment:
    dw 0
disk_packet_lba:
    dq 1

times 446 - ($ - $$) db 0         ; fails to assemble if the code is too big
times 64 db 0                     ; partition table
dw 0xAA55

%ifndef LOAD_LOW
stage2:
    dd STAGE2_MAGIC
stage2_entry:
    ; BIOS E820 memory map at 0x1000. A failed, empty or oversized map stops
    ; the boot instead of handing the kernel a partial one.
    mov di, E820_BUFFER + 8
    xor ebx, ebx
    xor bp, bp
    mov si, 2 * E820_MAX          ; bounds a BIOS that never ends the list
.e820_next:
    mov eax, 0xE820
    mov edx, 0x534D4150
    mov ecx, 24
    mov dword [di + 20], 1
    int 0x15
    jc .e820_done
    cmp eax, 0x534D4150
    jne .e820_bad
    cmp cl, 20
    jb .e820_skip
    cmp bp, E820_MAX
    jae .e820_bad
    inc bp
    add di, 24
.e820_skip:
    test ebx, ebx
    jz .e820_done
    dec si
    jnz .e820_next
.e820_bad:
    mov al, '4'
    jmp fail
.e820_done:
    test bp, bp
    jz .e820_bad
    mov word [E820_BUFFER], bp
    mov word [E820_BUFFER + 2], 0
    mov dword [E820_BUFFER + 4], 24

    ; A20: verified after each method (BIOS, port 0x92, keyboard controller).
    call a20_on
    jnz a20_done
    mov ax, 0x2401
    int 0x15
    call a20_on
    jnz a20_done
    in al, 0x92
    or al, 0x02
    and al, 0xFE                  ; bit 0 would reset the machine
    out 0x92, al
    call a20_on
    jnz a20_done
    call kbc_wait
    mov al, 0xD1
    out 0x64, al
    call kbc_wait
    mov al, 0xDF
    out 0x60, al
    call kbc_wait
    mov cx, 0xFFFF
.a20_poll:
    call a20_on
    jnz a20_done
    loop .a20_poll
    mov al, '3'
    jmp fail
a20_done:

    mov word [remaining], KERNEL_SECTORS
    mov dword [disk_packet_lba], 1
    mov word [disk_packet_offset], 0

load_next:
    mov ax, [remaining]
    test ax, ax
    jz launch_high

    cmp ax, 32
    jbe .count_ready
    mov ax, 32
.count_ready:
    mov [disk_packet_count], ax
    mov word [disk_packet_segment], BOUNCE_SEG
    call read_disk

    ; Copy chunk from BOUNCE_PHYS to dest_phys in 16-bit protected mode
    ; using flat 32-bit data segments, then drop back to real mode.
    cli
    lgdt [gdt_ptr]
    mov eax, cr0
    or al, 1
    mov cr0, eax
    jmp 0x18:.pm16
.pm16:
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov esi, BOUNCE_PHYS
    mov edi, [dest_phys]
    movzx ecx, word [disk_packet_count]
    shl ecx, 7                    ; 128 dwords per 512-byte sector
    a32 rep movsd
    mov [dest_phys], edi
    mov ax, 0x20
    mov ds, ax
    mov es, ax
    mov eax, cr0
    and al, 0xFE
    mov cr0, eax
    jmp 0x0000:.real
.real:
    xor ax, ax
    mov ds, ax
    mov es, ax
    sti

    movzx eax, word [disk_packet_count]
    sub [remaining], ax
    add [disk_packet_lba], eax
    jmp load_next

; ZF clear if A20 is on: compares the boot signature with its 1 MiB alias.
a20_on:
    push es
    mov ax, 0xFFFF
    mov es, ax
    mov ax, [0x7DFE]
    cmp ax, [es:0x7E0E]
    jne .done
    not word [0x7DFE]             ; NOT leaves the flags alone
    mov ax, [0x7DFE]
    cmp ax, [es:0x7E0E]
    not word [0x7DFE]
.done:
    pop es
    ret

kbc_wait:
    mov cx, 0xFFFF
.wait:
    in al, 0x64
    test al, 0x02
    loopnz .wait
    ret

launch_high:
    cli
    lgdt [gdt_ptr]
    mov eax, cr0
    or al, 1
    mov cr0, eax
    jmp 0x08:pm32_launch

BITS 32
pm32_launch:
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov fs, ax
    mov gs, ax
    mov ss, ax
    mov esp, 0x7C00

    mov esi, KERNEL_PHYS
    mov ecx, KERNEL_BYTES
    or eax, -1
.byte:
    xor al, [esi]
    inc esi
    mov edx, 8
.bit:
    shr eax, 1
    jnc .next_bit
    xor eax, CRC_POLY
.next_bit:
    dec edx
    jnz .bit
    loop .byte
    not eax
    cmp eax, KERNEL_CRC
    jne .corrupt

    mov eax, 0x49524F4E           ; 'IRON' native handoff magic
    mov ebx, E820_BUFFER
    jmp KERNEL_PHYS

.corrupt:                         ; no BIOS here: write VGA text and COM1
    mov byte [error_code], '6'
    mov esi, error_message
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

BITS 16
dest_phys: dd KERNEL_PHYS

align 8
gdt:
    dq 0x0000000000000000         ; 0x00: null
    dq 0x00CF9A000000FFFF         ; 0x08: 32-bit flat code
    dq 0x00CF92000000FFFF         ; 0x10: 32-bit flat data
    dq 0x00009A000000FFFF         ; 0x18: 16-bit code (base 0)
    dq 0x000092000000FFFF         ; 0x20: 16-bit data (base 0)
gdt_end:
gdt_ptr:
    dw gdt_end - gdt - 1
    dd gdt

times 1536 - ($ - $$) db 0        ; sector 0 + two stage-2 sectors
%endif
