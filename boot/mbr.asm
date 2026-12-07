; IRON OS's own BIOS/MBR bootloader.
; Default mode: collects BIOS E820 at 0x1000, reads KERNEL_SECTORS from LBA 1
; into physical 0x100000 (1 MiB) via a low bounce buffer, and enters 32-bit
; protected mode at 0x100000 (EAX = 0x49524F4E 'IRON', EBX = 0x1000).
; With -D LOAD_LOW: loads KERNEL_SECTORS at 0x10000 and jumps to 0x1000:0000
; in real mode (used by IRON Guardian, which handles its own E820/BIOS calls).

BITS 16
ORG 0x7C00

%ifndef KERNEL_SECTORS
    %error "KERNEL_SECTORS must be supplied by the build script"
%endif

E820_BUFFER equ 0x1000
E820_MAX    equ 128
BOUNCE_SEG  equ 0x2000
BOUNCE_PHYS equ 0x20000
KERNEL_PHYS equ 0x100000

start:
    cli
    xor ax, ax
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov sp, 0x7C00
    sti

    mov [boot_drive], dl

    ; Require BIOS Enhanced Disk Drive (EDD) LBA reads.
    mov bx, 0x55AA
    mov ah, 0x41
    int 0x13
    jc disk_error
    cmp bx, 0xAA55
    jne disk_error
    test cx, 1
    jz disk_error

%ifdef LOAD_LOW
    mov word [remaining], KERNEL_SECTORS
    mov word [destination_segment], 0x1000
    mov dword [current_lba], 1

read_next:
    mov ax, [remaining]
    test ax, ax
    jz launch_low

    cmp ax, 32
    jbe .count_ready
    mov ax, 32
.count_ready:
    mov [disk_packet_count], ax
    mov ax, [destination_segment]
    mov [disk_packet_segment], ax
    mov eax, [current_lba]
    mov [disk_packet_lba], eax
    mov dword [disk_packet_lba + 4], 0

    mov si, disk_packet
    mov dl, [boot_drive]
    mov ah, 0x42
    int 0x13
    jc disk_error

    mov ax, [disk_packet_count]
    sub [remaining], ax
    movzx eax, word [disk_packet_count]
    add [current_lba], eax
    shl ax, 5
    add [destination_segment], ax
    jmp read_next

launch_low:
    cli
    mov dl, [boot_drive]
    jmp 0x1000:0x0000

%else
    ; Collect BIOS E820 memory map at physical 0x1000 while still in real mode.
    mov di, E820_BUFFER + 8
    xor ebx, ebx
    xor bp, bp
.e820_next:
    mov eax, 0xE820
    mov edx, 0x534D4150
    mov ecx, 24
    mov dword [di + 20], 1
    int 0x15
    jc .e820_done
    cmp eax, 0x534D4150
    jne .e820_done
    jcxz .e820_skip
    inc bp
    add di, 24
.e820_skip:
    test ebx, ebx
    jz .e820_done
    cmp bp, E820_MAX
    jb .e820_next
.e820_done:
    mov word [E820_BUFFER], bp
    mov word [E820_BUFFER + 2], 0
    mov dword [E820_BUFFER + 4], 24

    ; Enable A20 so copies above 1 MiB reach odd megabytes.
    in al, 0x92
    or al, 0x02
    and al, 0xFE
    out 0x92, al

    mov word [remaining], KERNEL_SECTORS
    mov dword [current_lba], 1
    mov dword [dest_phys], KERNEL_PHYS

read_next:
    mov ax, [remaining]
    test ax, ax
    jz launch_high

    cmp ax, 32
    jbe .count_ready
    mov ax, 32
.count_ready:
    mov [disk_packet_count], ax
    mov word [disk_packet_segment], BOUNCE_SEG
    mov eax, [current_lba]
    mov [disk_packet_lba], eax
    mov dword [disk_packet_lba + 4], 0

    mov si, disk_packet
    mov dl, [boot_drive]
    mov ah, 0x42
    int 0x13
    jc disk_error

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

    mov ax, [disk_packet_count]
    sub [remaining], ax
    movzx eax, word [disk_packet_count]
    add [current_lba], eax
    jmp read_next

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
    mov eax, 0x49524F4E           ; 'IRON' native handoff magic
    mov ebx, E820_BUFFER
    jmp KERNEL_PHYS

BITS 16
%endif

disk_error:
    mov si, error_message
.print:
    lodsb
    test al, al
    jz .halt
    mov ah, 0x0E
    mov bx, 0x0007
    int 0x10
    jmp .print
.halt:
    cli
    hlt
    jmp .halt

boot_drive: db 0
remaining:  dw 0
%ifdef LOAD_LOW
destination_segment: dw 0
%else
dest_phys:  dd 0
%endif
current_lba: dd 0

align 4
disk_packet:
    db 0x10
    db 0
disk_packet_count:
    dw 0
    dw 0
disk_packet_segment:
    dw 0
disk_packet_lba:
    dq 0

%ifndef LOAD_LOW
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
%endif

error_message:
    db "IRON OS: disk read failed", 0

times 510 - ($ - $$) db 0
dw 0xAA55
