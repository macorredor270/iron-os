; IRON OS user-mode test program (Linux i386 ABI, static ELF, int 0x80).
; write(), uname(), brk(), set_thread_area() + %gs TLS, clock_gettime64()
; and exit_group(42).
BITS 32
section .text
global _start
_start:
    mov eax, 4                  ; write(1, greeting, len)
    mov ebx, 1
    mov ecx, greeting
    mov edx, greeting_len
    int 0x80

    ; argc must be 1 and argv[0] must be "hello".
    cmp dword [esp], 1
    jne .fail
    mov esi, [esp + 4]
    cmp dword [esi], 'hell'
    jne .fail

    mov eax, 122                ; uname(&uts)
    mov ebx, uts
    int 0x80
    test eax, eax
    jnz .fail
    mov eax, 4                  ; write(1, machine field, 4)
    mov ebx, 1
    mov ecx, uts + 4 * 65
    mov edx, 4
    int 0x80
    mov eax, 4
    mov ebx, 1
    mov ecx, newline
    mov edx, 1
    int 0x80

    mov eax, 45                 ; brk(0) -> current break
    xor ebx, ebx
    int 0x80
    mov edi, eax
    lea ebx, [eax + 8192]       ; grow by 8 KiB
    mov eax, 45
    int 0x80
    lea ecx, [edi + 8192]
    cmp eax, ecx
    jne .fail
    mov dword [edi + 8000], 0x1234   ; new memory is writable
    cmp dword [edi + 8000], 0x1234
    jne .fail

    ; TLS: set_thread_area(&desc) picks the entry, then %gs reaches tls_block.
    mov dword [desc + 4], tls_block
    mov eax, 243
    mov ebx, desc
    int 0x80
    test eax, eax
    jnz .fail
    mov eax, [desc]
    shl eax, 3
    or eax, 3
    mov gs, ax
    mov eax, [gs:0]
    cmp eax, 0x49524f4e         ; 'IRON'
    jne .fail
    mov eax, 20                 ; a syscall in between must keep the TLS
    int 0x80
    cmp dword [gs:0], 0x49524f4e
    jne .fail

    mov eax, 403                ; clock_gettime64(CLOCK_MONOTONIC, &ts)
    mov ebx, 1
    mov ecx, timespec
    int 0x80
    test eax, eax
    jnz .fail

    mov eax, 252                ; exit_group(42)
    mov ebx, 42
    int 0x80
.fail:
    mov eax, 252
    mov ebx, 1
    int 0x80

section .rodata
greeting: db "Hola desde el espacio de usuario de IRON OS (", 0xc3, 0xb1, 0xe2, 0x82, 0xac, 0xf0, 0x9f, 0x98, 0x80, ")", 10, "machine: "
greeting_len equ $ - greeting
newline: db 10

section .data
align 4
desc:   dd -1, 0, 0xfffff, 0x51  ; entry, base, limit, 32-bit|pages|useable
tls_block: dd 0x49524f4e

section .bss
alignb 8
timespec: resb 16
uts: resb 6 * 65
