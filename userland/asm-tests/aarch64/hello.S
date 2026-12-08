// IRON OS user-mode test program (Linux AArch64 ABI, static ELF).
// write, uname, brk, TLS register and exit_group(42).
    .text
    .global _start
_start:
    mov x8, #64                 // write(1, greeting, len)
    mov x0, #1
    adr x1, greeting
    mov x2, #(greeting_end - greeting)
    svc #0

    ldr x9, [sp]                // argc == 1 and argv[0] starts with 'h'
    cmp x9, #1
    b.ne fail
    ldr x10, [sp, #8]
    ldrb w11, [x10]
    cmp w11, #'h'
    b.ne fail

    mov x8, #160                // uname(&uts)
    adrp x0, uts
    add x0, x0, :lo12:uts
    svc #0
    cbnz x0, fail
    mov x8, #64                 // write(1, uts.machine, 7)
    mov x0, #1
    adrp x1, uts
    add x1, x1, :lo12:uts
    add x1, x1, #260
    mov x2, #7
    svc #0
    mov x8, #64
    mov x0, #1
    adr x1, newline
    mov x2, #1
    svc #0

    mov x8, #214                // brk(0)
    mov x0, #0
    svc #0
    mov x19, x0
    add x0, x19, #8192          // brk(+8 KiB)
    mov x8, #214
    svc #0
    add x9, x19, #8192
    cmp x0, x9
    b.ne fail
    mov x9, #0x1234
    str x9, [x19, #8000]
    ldr x10, [x19, #8000]
    cmp x10, x9
    b.ne fail

    mov x20, #0x5a5a            // TLS register survives syscalls
    msr tpidr_el0, x20
    mov x8, #172                // getpid
    svc #0
    mrs x21, tpidr_el0
    cmp x21, x20
    b.ne fail

    mov x8, #94                 // exit_group(42)
    mov x0, #42
    svc #0
fail:
    mov x8, #94
    mov x0, #1
    svc #0

    .section .rodata
greeting:
    .ascii "Hola desde el espacio de usuario de IRON OS (\303\261\342\202\254\360\237\230\200)\nmachine: "
greeting_end:
newline:
    .ascii "\n"

    .bss
    .balign 8
uts:
    .space 6 * 65
