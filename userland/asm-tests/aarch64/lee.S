// IRON OS test: read(0) one line through the TTY and print it back.
// Exit code: number of bytes read.
    .text
    .global _start
_start:
    mov x0, #1
    adr x1, prompt
    mov x2, #(prompt_end - prompt)
    mov x8, #64                 // write
    svc #0
    mov x0, #0
    adrp x1, line
    add x1, x1, :lo12:line
    mov x2, #128
    mov x8, #63                 // read
    svc #0
    mov x19, x0
    mov x0, #1
    adr x1, answer
    mov x2, #(answer_end - answer)
    mov x8, #64
    svc #0
    mov x0, #1
    adrp x1, line
    add x1, x1, :lo12:line
    mov x2, x19
    mov x8, #64
    svc #0
    mov x0, x19
    mov x8, #94                 // exit_group
    svc #0

prompt: .ascii "Escribe algo: "
prompt_end:
answer: .ascii "Has escrito: "
answer_end:

    .bss
    .balign 16
line: .space 128
