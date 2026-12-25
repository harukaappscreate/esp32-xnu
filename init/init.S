// Minimal static ARM64 PID 1 (init) for XNU mockfs root.
//
// Copyright (c) 2026 haruka_apps. MIT License.
//
// Opens /dev/console (SYS_open = 5), writes "hello from haruka_apps\n"
// (SYS_write = 4), and sleeps forever via SYS_select (93) because PID 1
// must never exit on XNU.

    .text
    .align 4
    .globl __start
__start:
    // Guarantee 16-byte stack alignment per AAPCS64.
    mov     x9, sp
    and     x9, x9, #-16
    mov     sp, x9

    // fd = open("/dev/console", O_RDWR = 2, 0)
    adrp    x0, console_path@PAGE
    add     x0, x0, console_path@PAGEOFF
    mov     x1, #2
    mov     x2, #0
    mov     x16, #5
    svc     #0x80
    // Fall back to fd 1 if open failed (carry flag set on Darwin syscall error).
    csel    x19, x0, xzr, cc
    b.cc    1f
    mov     x19, #1
1:

    // write(fd, msg, msg_len)
    mov     x0, x19
    adrp    x1, hello_msg@PAGE
    add     x1, x1, hello_msg@PAGEOFF
    mov     x2, #23
    mov     x16, #4
    svc     #0x80

    // Reserve 16-byte aligned struct timeval { tv_sec = 60, tv_usec = 0 }.
    sub     sp, sp, #16
2:
    mov     x9, #60
    stp     x9, xzr, [sp]
    mov     x0, #0              // nd = 0
    mov     x1, #0              // in = NULL
    mov     x2, #0              // ou = NULL
    mov     x3, #0              // ex = NULL
    mov     x4, sp              // tv = &{60, 0}
    mov     x16, #93            // SYS_select
    svc     #0x80
    b       2b

    .data
console_path:
    .asciz "/dev/console"
hello_msg:
    .ascii "hello from haruka_apps\n"
