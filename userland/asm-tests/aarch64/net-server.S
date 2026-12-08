// IRON OS user-mode test program (Linux AArch64 ABI, static ELF, no libc).
// Exercises the server side of the socket ABI over IPv6 loopback: a listener
// on [::1]:45690 accepts a connection and exchanges ping/pong, and a bound UDP
// socket on [::1]:45691 receives its own datagram.
    .text
    .global _start
_start:
    // listener = socket(AF_INET6, SOCK_STREAM, 0)
    mov x8, #198
    mov x0, #10
    mov x1, #1
    mov x2, #0
    svc #0
    cmp x0, #0
    b.lt fail
    mov x19, x0

    // bind(listener, &tcp_addr, 28)
    mov x8, #200
    mov x0, x19
    adrp x1, tcp_addr
    add x1, x1, :lo12:tcp_addr
    mov x2, #28
    svc #0
    cbnz x0, fail

    // listen(listener, 4)
    mov x8, #201
    mov x0, x19
    mov x1, #4
    svc #0
    cbnz x0, fail

    // client = socket(AF_INET6, SOCK_STREAM, 0)
    mov x8, #198
    mov x0, #10
    mov x1, #1
    mov x2, #0
    svc #0
    cmp x0, #0
    b.lt fail
    mov x20, x0

    // connect(client, &tcp_addr, 28)
    mov x8, #203
    mov x0, x20
    adrp x1, tcp_addr
    add x1, x1, :lo12:tcp_addr
    mov x2, #28
    svc #0
    cbnz x0, fail

    // accepted = accept(listener, NULL, NULL)
    mov x8, #202
    mov x0, x19
    mov x1, #0
    mov x2, #0
    svc #0
    cmp x0, #0
    b.lt fail
    mov x21, x0

    // send "ping" from the client
    mov x8, #64
    mov x0, x20
    adrp x1, ping
    add x1, x1, :lo12:ping
    mov x2, #4
    svc #0
    cmp x0, #4
    b.ne fail

    // accepted side reads the four bytes
    mov x8, #63
    mov x0, x21
    adrp x1, buf
    add x1, x1, :lo12:buf
    mov x2, #4
    svc #0
    cmp x0, #4
    b.ne fail
    adrp x9, buf
    add x9, x9, :lo12:buf
    ldr w10, [x9]
    ldr w11, =0x676e6970          // "ping" little-endian
    cmp w10, w11
    b.ne fail

    // accepted side answers "pong"
    mov x8, #64
    mov x0, x21
    adrp x1, pong
    add x1, x1, :lo12:pong
    mov x2, #4
    svc #0
    cmp x0, #4
    b.ne fail

    mov x8, #63
    mov x0, x20
    adrp x1, buf
    add x1, x1, :lo12:buf
    mov x2, #4
    svc #0
    cmp x0, #4
    b.ne fail
    adrp x9, buf
    add x9, x9, :lo12:buf
    ldr w10, [x9]
    ldr w11, =0x676e6f70          // "pong" little-endian
    cmp w10, w11
    b.ne fail

    // datagram = socket(AF_INET6, SOCK_DGRAM, 0)
    mov x8, #198
    mov x0, #10
    mov x1, #2
    mov x2, #0
    svc #0
    cmp x0, #0
    b.lt fail
    mov x22, x0

    // bind(datagram, &udp_addr, 28)
    mov x8, #200
    mov x0, x22
    adrp x1, udp_addr
    add x1, x1, :lo12:udp_addr
    mov x2, #28
    svc #0
    cbnz x0, fail

    // sendto(datagram, "u", 1, 0, &udp_addr, 28)
    mov x8, #206
    mov x0, x22
    adrp x1, one
    add x1, x1, :lo12:one
    mov x2, #1
    mov x3, #0
    adrp x4, udp_addr
    add x4, x4, :lo12:udp_addr
    mov x5, #28
    svc #0
    cmp x0, #1
    b.ne fail

    // recvfrom(datagram, buf, 1, 0, NULL, NULL)
    mov x8, #207
    mov x0, x22
    adrp x1, buf
    add x1, x1, :lo12:buf
    mov x2, #1
    mov x3, #0
    mov x4, #0
    mov x5, #0
    svc #0
    cmp x0, #1
    b.ne fail
    adrp x9, buf
    add x9, x9, :lo12:buf
    ldrb w10, [x9]
    mov w11, #'u'
    cmp w10, w11
    b.ne fail

    // write(1, ok, len)
    mov x8, #64
    mov x0, #1
    adrp x1, ok
    add x1, x1, :lo12:ok
    mov x2, #(ok_end - ok)
    svc #0

    mov x8, #93                 // exit(0)
    mov x0, #0
    svc #0
fail:
    mov x8, #64
    mov x0, #1
    adrp x1, bad
    add x1, x1, :lo12:bad
    mov x2, #(bad_end - bad)
    svc #0
    mov x8, #93
    mov x0, #1
    svc #0

    .section .rodata
    .balign 4
ping:
    .ascii "ping"
pong:
    .ascii "pong"
one:
    .ascii "u"
tcp_addr:
    .hword 10                   // AF_INET6
    .hword 0x7ab2               // port 45690, big-endian
    .word 0
    .byte 0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,1   // ::1
    .word 0
udp_addr:
    .hword 10
    .hword 0xb2b3               // port 45691, big-endian
    .word 0
    .byte 0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,1
    .word 0
ok:
    .ascii "AARCH64-NET-SERVER-OK tcp6=[::1]:45690 udp6=[::1]:45691\n"
ok_end:
bad:
    .ascii "AARCH64-NET-SERVER-FAIL\n"
bad_end:

    .bss
    .balign 8
buf:
    .space 16
