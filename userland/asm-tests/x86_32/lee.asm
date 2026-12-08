; IRON OS test: read(0) one line through the TTY and print it back.
; Exit code: number of bytes read.
BITS 32
section .text
global _start
_start:
    mov eax, 4
    mov ebx, 1
    mov ecx, prompt
    mov edx, prompt_len
    int 0x80
    mov eax, 3                  ; read(0, line, 128)
    xor ebx, ebx
    mov ecx, line
    mov edx, 128
    int 0x80
    mov esi, eax
    mov eax, 4
    mov ebx, 1
    mov ecx, answer
    mov edx, answer_len
    int 0x80
    mov eax, 4
    mov ebx, 1
    mov ecx, line
    mov edx, esi
    int 0x80
    mov eax, 252
    mov ebx, esi
    int 0x80

section .rodata
prompt: db "Escribe algo: "
prompt_len equ $ - prompt
answer: db "Has escrito: "
answer_len equ $ - answer

section .bss
line: resb 128
