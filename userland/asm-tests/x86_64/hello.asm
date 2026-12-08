; IRON OS user-mode test program (Linux x86-64 ABI, static ELF).
; write(1, ...), uname(), brk() and exit_group(42).
BITS 64
section .text
global _start
_start:
    mov rax, 1                  ; write
    mov rdi, 1
    lea rsi, [rel greeting]
    mov rdx, greeting_len
    syscall

    ; argc must be 1 and argv[0] must be "hello".
    cmp qword [rsp], 1
    jne .fail
    mov rsi, [rsp + 8]
    cmp dword [rsi], 'hell'
    jne .fail

    mov rax, 63                 ; uname(&buffer)
    lea rdi, [rel uts]
    syscall
    test rax, rax
    jnz .fail
    mov rax, 1                  ; write(1, machine field, 6)
    mov rdi, 1
    lea rsi, [rel uts + 4 * 65]
    mov rdx, 6
    syscall
    mov rax, 1
    mov rdi, 1
    lea rsi, [rel newline]
    mov rdx, 1
    syscall

    mov rax, 12                 ; brk(0) -> current break
    xor rdi, rdi
    syscall
    mov rbx, rax
    lea rdi, [rax + 8192]       ; grow by 8 KiB
    mov rax, 12
    syscall
    lea rcx, [rbx + 8192]
    cmp rax, rcx
    jne .fail
    mov qword [rbx + 8000], 0x1234   ; new memory is writable
    cmp qword [rbx + 8000], 0x1234
    jne .fail

    mov rax, 231                ; exit_group(42)
    mov rdi, 42
    syscall
.fail:
    mov rax, 231
    mov rdi, 1
    syscall

section .rodata
greeting: db "Hola desde el espacio de usuario de IRON OS (", 0xc3, 0xb1, 0xe2, 0x82, 0xac, 0xf0, 0x9f, 0x98, 0x80, ")", 10, "machine: "
greeting_len equ $ - greeting
newline: db 10

section .bss
uts: resb 6 * 65
