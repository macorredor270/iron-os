; IRON OS's own BIOS/MBR bootloader.
; It loads the kernel payload from LBA 1 into physical 0x10000 using INT 13h extensions.
; KERNEL_SECTORS is supplied by scripts/build.sh.

BITS 16
ORG 0x7C00

%ifndef KERNEL_SECTORS
    %error "KERNEL_SECTORS must be supplied by the build script"
%endif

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

    mov word [remaining], KERNEL_SECTORS
    mov word [destination_segment], 0x1000
    mov dword [current_lba], 1

read_next:
    mov ax, [remaining]
    test ax, ax
    jz launch_kernel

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

    ; 512-byte sectors => 32 paragraphs per sector.
    mov ax, [disk_packet_count]
    shl ax, 5
    add [destination_segment], ax
    jmp read_next

launch_kernel:
    cli
    mov dl, [boot_drive]
    jmp 0x1000:0x0000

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

boot_drive:
    db 0
remaining:
    dw 0
destination_segment:
    dw 0
current_lba:
    dd 0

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

error_message:
    db "IRON OS: BIOS disk read failed", 0

times 510 - ($ - $$) db 0
dw 0xAA55
