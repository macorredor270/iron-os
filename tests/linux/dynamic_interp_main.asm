BITS 64
default rel
global _start

section .text
_start:
    mov eax, 1                  ; write
    mov edi, 1                  ; stdout
    lea rsi, [rel message]
    mov edx, message_end - message
    syscall

    mov eax, 60                 ; exit
    mov edi, 23
    syscall

section .rodata
message: db "DYNAMIC-PT-INTERP-OK", 10
message_end:
