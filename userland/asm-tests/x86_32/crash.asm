; IRON OS user-mode test: reads address 0. The kernel must kill this process
; with a segmentation fault and keep running.
BITS 32
section .text
global _start
_start:
    mov eax, 4
    mov ebx, 1
    mov ecx, message
    mov edx, message_len
    int 0x80
    xor ebx, ebx
    mov eax, [ebx]              ; page fault from user mode
    mov eax, 252
    xor ebx, ebx
    int 0x80

section .rodata
message: db "crash: about to dereference NULL", 10
message_len equ $ - message
