// IRON OS user-mode test: reads address 0; must be killed, kernel survives.
    .text
    .global _start
_start:
    mov x8, #64
    mov x0, #1
    adr x1, message
    mov x2, #(message_end - message)
    svc #0
    mov x1, #0
    ldr x0, [x1]                // data abort from EL0
    mov x8, #94
    mov x0, #0
    svc #0
    .section .rodata
message:
    .ascii "crash: about to dereference NULL\n"
message_end:
