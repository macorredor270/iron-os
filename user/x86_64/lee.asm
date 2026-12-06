; IRON OS test: read(0) one line through the TTY and print it back.
; Exit code: number of bytes read.
BITS 64
section .text
global _start
_start:
    mov rax, 1
    mov rdi, 1
    lea rsi, [rel prompt]
    mov rdx, prompt_len
    syscall
    xor eax, eax                ; read(0, line, 128)
    xor edi, edi
    lea rsi, [rel line]
    mov rdx, 128
    syscall
    mov rbx, rax
    mov rax, 1
    mov rdi, 1
    lea rsi, [rel answer]
    mov rdx, answer_len
    syscall
    mov rax, 1
    mov rdi, 1
    lea rsi, [rel line]
    mov rdx, rbx
    syscall
    mov rax, 231
    mov rdi, rbx
    syscall

section .rodata
prompt: db "Escribe algo: "
prompt_len equ $ - prompt
answer: db "Has escrito: "
answer_len equ $ - answer

section .bss
line: resb 128
