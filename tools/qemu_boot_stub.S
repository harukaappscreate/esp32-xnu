// Minimal AArch64 boot stub for launching XNU Target A (EL1) and Target B (EL2->EL1)
// under QEMU virt.
//
// Copyright (c) 2026 haruka_apps. MIT License.
//
// The HVC numbers follow osfmk/arm64/hv_hvc.h of Apple's XNU (no code copied).
//
// Loaded at 0x4000_0000. Configuration block sits at offset 0x0200 (patched by
// tools/pack_xnu_qemu.py):
//   +0x00: u64 kernel_entry_pa
//   +0x08: u64 boot_args_pa
//   +0x10: u64 flags  (bit 0: enable EL2 HVC shim for VMAPPLE)

.text
.global _start
_start:
    // Save nothing needed; load config block from _config.
    adr     x19, _config
    ldr     x20, [x19, #0x00]   // kernel_entry_pa
    ldr     x21, [x19, #0x08]   // boot_args_pa
    ldr     x22, [x19, #0x10]   // flags

    // Set up a tiny stack below 0x4001_0000 (just in case EL2 trap prints).
    adr     x0, _stack_top
    mov     sp, x0

    mrs     x0, CurrentEL
    lsr     x0, x0, #2
    cmp     x0, #2
    b.eq    from_el2
    cmp     x0, #1
    b.eq    from_el1

    // Unexpected EL (e.g. EL3): print and halt.
    adr     x0, msg_bad_el
    bl      pl011_puts
halt:
    wfe
    b       halt

from_el1:
    // Enable FP/SIMD and jump straight to XNU.
    mov     x0, #(3 << 20)
    msr     CPACR_EL1, x0
    isb
    mov     x0, x21
    br      x20

from_el2:
    // Install EL2 exception vectors.
    adr     x0, el2_vectors
    msr     VBAR_EL2, x0

    // Configure EL2 -> EL1 environment.
    // HCR_EL2.RW = 1 (bit 31), APK = 1 (bit 40), API = 1 (bit 41):
    // EL1 executes in AArch64 with PAC instructions/keys enabled (no EL2 trap).
    movz    x0, #0x8000, lsl #16
    movk    x0, #0x0300, lsl #32
    msr     HCR_EL2, x0

    // Allow EL1 access to physical timer & counter.
    mov     x0, #3
    msr     CNTHCTL_EL2, x0
    msr     CNTVOFF_EL2, xzr

    // Do not trap FP/SIMD/SVE/SME from EL1 into EL2.
    msr     CPTR_EL2, xzr

    // Pass through MIDR/MPIDR.
    mrs     x0, MIDR_EL1
    msr     VPIDR_EL2, x0
    mrs     x0, MPIDR_EL1
    msr     VMPIDR_EL2, x0

    // Enable GICv3 system register interface if present (ID_AA64PFR0_EL1.GIC != 0).
    mrs     x0, ID_AA64PFR0_EL1
    ubfx    x0, x0, #24, #4
    cbz     x0, 1f
    mov     x0, #0xF
    msr     S3_4_C12_C9_5, x0   // ICC_SRE_EL2
    msr     S3_4_C12_C11_0, xzr // ICH_HCR_EL2
1:
    // Safe EL1 reset state (MMU off, caches off, little-endian, RES1 bits set).
    movz    x0, #0x0800
    movk    x0, #0x30D0, lsl #16
    msr     SCTLR_EL1, x0

    // Enable FP/SIMD at EL1.
    mov     x0, #(3 << 20)
    msr     CPACR_EL1, x0

    // Return to EL1h with DAIF masked.
    mov     x0, #0x3C5
    msr     SPSR_EL2, x0
    msr     ELR_EL2, x20
    isb
    mov     x0, x21
    eret

// PL011 helpers (QEMU virt PL011 at 0x0900_0000).
pl011_putc:
    movz    x9, #0x0900, lsl #16
1:  ldr     w10, [x9, #0x18]    // UARTFR
    tbnz    w10, #5, 1b         // TXFF
    str     w0, [x9, #0x00]     // UARTDR
    ret

pl011_puts:
    mov     x11, lr
    mov     x12, x0
1:  ldrb    w0, [x12], #1
    cbz     w0, 2f
    bl      pl011_putc
    b       1b
2:  mov     lr, x11
    ret

// Print 64-bit hex in x0.
pl011_hex64:
    mov     x13, lr
    mov     x14, x0
    mov     w15, #60
1:  lsr     x16, x14, x15
    and     x16, x16, #0xF
    cmp     x16, #10
    b.lt    2f
    add     w0, w16, #('a' - 10)
    b       3f
2:  add     w0, w16, #'0'
3:  bl      pl011_putc
    subs    w15, w15, #4
    b.ge    1b
    mov     lr, x13
    ret

// Fixed offset 0x0200 (strictly before el2_vectors at 0x0800).
.org 0x0200
_config:
    .quad 0   // kernel_entry_pa
    .quad 0   // boot_args_pa
    .quad 0   // flags

.balign 2048
el2_vectors:
    // Current EL with SP0
    .balign 128
    b el2_unhandled
    .balign 128
    b el2_unhandled
    .balign 128
    b el2_unhandled
    .balign 128
    b el2_unhandled
    // Current EL with SPx
    .balign 128
    b el2_unhandled
    .balign 128
    b el2_unhandled
    .balign 128
    b el2_unhandled
    .balign 128
    b el2_unhandled
    // Lower EL using AArch64
    .balign 128
    b el2_sync_lower64
    .balign 128
    b el2_unhandled
    .balign 128
    b el2_unhandled
    .balign 128
    b el2_unhandled
    // Lower EL using AArch32
    .balign 128
    b el2_unhandled
    .balign 128
    b el2_unhandled
    .balign 128
    b el2_unhandled
    .balign 128
    b el2_unhandled
    .balign 128

el2_sync_lower64:
    // Save scratch registers.
    stp     x1, x2, [sp, #-16]!
    stp     x9, x10, [sp, #-16]!
    stp     x11, x12, [sp, #-16]!
    stp     x13, x14, [sp, #-16]!
    stp     x15, x16, [sp, #-16]!
    stp     x17, lr, [sp, #-16]!

    mrs     x17, ESR_EL2
    lsr     x1, x17, #26        // EC
    cmp     x1, #0x16           // HVC64
    b.ne    el2_unexpected_sync

    // VMAPPLE_PAC_* (0xC100_0000 .. 0xC100_FFFF): return x0 = 0 silently.
    lsr     x1, x0, #16
    movz    x2, #0xC100
    cmp     x1, x2
    b.eq    hvc_ok

    // Other HVC calls: log once per call and return x0 = 0.
    mov     x1, x0
    adr     x0, msg_hvc
    bl      pl011_puts
    mov     x0, x1
    bl      pl011_hex64
    mov     w0, #'\n'
    bl      pl011_putc
hvc_ok:
    mov     x0, xzr
    ldp     x17, lr, [sp], #16
    ldp     x15, x16, [sp], #16
    ldp     x13, x14, [sp], #16
    ldp     x11, x12, [sp], #16
    ldp     x9, x10, [sp], #16
    ldp     x1, x2, [sp], #16
    eret

el2_unexpected_sync:
    adr     x0, msg_trap
    bl      pl011_puts
    mov     x0, x17
    bl      pl011_hex64
    adr     x0, msg_elr
    bl      pl011_puts
    mrs     x0, ELR_EL2
    bl      pl011_hex64
    adr     x0, msg_far
    bl      pl011_puts
    mrs     x0, FAR_EL2
    bl      pl011_hex64
    mov     w0, #'\n'
    bl      pl011_putc
    b       halt

el2_unhandled:
    adr     x0, msg_unh
    bl      pl011_puts
    mrs     x0, ESR_EL2
    bl      pl011_hex64
    adr     x0, msg_elr
    bl      pl011_puts
    mrs     x0, ELR_EL2
    bl      pl011_hex64
    mov     w0, #'\n'
    bl      pl011_putc
    b       halt

msg_bad_el: .asciz "[STUB] bad EL\n"
msg_hvc:    .asciz "[EL2 HVC] x0="
msg_trap:   .asciz "[EL2 TRAP] ESR="
msg_unh:    .asciz "[EL2 UNHANDLED] ESR="
msg_elr:    .asciz " ELR="
msg_far:    .asciz " FAR="

.balign 16
.space 2048
_stack_top:
