; IRON OS user-mode test: reads address 0. The kernel must kill this process
; with a segmentation fault and keep running.
BITS 64
section .text
global _start
_start:
    mov rax, 1
    mov rdi, 1
    lea rsi, [rel message]
    mov rdx, message_len
    syscall
    xor rbx, rbx
    mov rax, [rbx]              ; page fault from user mode
    mov rax, 231
    xor rdi, rdi
    syscall

section .rodata
message: db "crash: about to dereference NULL", 10
message_len equ $ - message
