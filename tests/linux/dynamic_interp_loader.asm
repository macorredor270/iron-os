BITS 64
default rel
global _start

section .text
_start:
    ; Skip argc, argv[], and the terminating NULL.
    lea rdi, [rsp + 8]
.scan_argv:
    cmp qword [rdi], 0
    je .argv_end
    add rdi, 8
    jmp .scan_argv
.argv_end:
    add rdi, 8

    ; Skip envp[] and its terminating NULL.
.scan_env:
    cmp qword [rdi], 0
    je .env_end
    add rdi, 8
    jmp .scan_env
.env_end:
    add rdi, 8

    ; Find AT_BASE and AT_ENTRY in auxv.
    xor r8d, r8d
    xor r9d, r9d
.scan_aux:
    mov rax, [rdi]
    test rax, rax
    jz .validate
    cmp rax, 7                  ; AT_BASE
    jne .check_entry
    mov r9, [rdi + 8]
    jmp .next_aux
.check_entry:
    cmp rax, 9                  ; AT_ENTRY
    jne .next_aux
    mov r8, [rdi + 8]
.next_aux:
    add rdi, 16
    jmp .scan_aux

.validate:
    test r8, r8
    jz .fail
    test r9, r9
    jz .fail
    jmp r8

.fail:
    mov eax, 60                 ; exit
    mov edi, 99
    syscall
