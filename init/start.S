// Minimal freestanding ARM64 entry and Darwin syscall stubs for PID 1 shell.
//
// Copyright (c) 2026 haruka_apps. MIT License.

    .text
    .align 4
    .globl __start
__start:
    mov     x9, sp
    and     x9, x9, #-16
    mov     sp, x9
    bl      _shell_main
1:
    // PID 1 must never exit on XNU.
    wfi
    b       1b

    .globl _sys_read
_sys_read:
    mov     x16, #3
    svc     #0x80
    b.cc    1f
    mov     x0, #-1
1:
    ret

    .globl _sys_write
_sys_write:
    mov     x16, #4
    svc     #0x80
    b.cc    1f
    mov     x0, #-1
1:
    ret

    .globl _sys_open
_sys_open:
    mov     x16, #5
    svc     #0x80
    b.cc    1f
    mov     x0, #-1
1:
    ret

    .globl _sys_sysctl
_sys_sysctl:
    mov     x16, #202
    svc     #0x80
    b.cc    1f
    mov     x0, #-1
1:
    ret

    .globl _sys_sysctlbyname
_sys_sysctlbyname:
    mov     x16, #274
    svc     #0x80
    b.cc    1f
    mov     x0, #-1
1:
    ret
