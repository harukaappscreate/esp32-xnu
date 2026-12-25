//! ARMv8 Stage-1 EL1 software TLB and translation table walker (16 KiB & 4 KiB).
//!
//! Copyright (c) 2026 haruka_apps. MIT License.

use crate::memory::{Bus, MemFault};
use crate::sysreg::SysRegs;

pub const TLB_ENTRIES: usize = 256;
const PA_MASK: u64 = 0x0000_FFFF_FFFF_F000;

#[derive(Debug, Clone, Copy, Default)]
pub struct TlbEntry {
    /// Virtual page number (aligned to `page_shift`), with `u64::MAX` meaning invalid.
    pub vpn: u64,
    /// Physical base address aligned to `page_shift`.
    pub pfn_pa: u64,
    pub page_shift: u8,
    pub attr_idx: u8,
    pub sh: u8,
    pub valid: bool,
}

#[derive(Debug, Clone)]
pub struct Tlb {
    entries: [TlbEntry; TLB_ENTRIES],
}

impl Default for Tlb {
    fn default() -> Self {
        Self::new()
    }
}

impl Tlb {
    pub const fn new() -> Self {
        Self {
            entries: [TlbEntry {
                vpn: u64::MAX,
                pfn_pa: 0,
                page_shift: 14,
                attr_idx: 0,
                sh: 0,
                valid: false,
            }; TLB_ENTRIES],
        }
    }

    #[inline]
    pub fn flush_all(&mut self) {
        for e in &mut self.entries {
            e.valid = false;
        }
    }

    #[inline]
    pub fn lookup(&self, va: u64) -> Option<u64> {
        let idx = ((va >> 14) as usize) & (TLB_ENTRIES - 1);
        let e = &self.entries[idx];
        if e.valid {
            let mask = !((1u64 << e.page_shift) - 1);
            if (va & mask) == e.vpn {
                return Some(e.pfn_pa | (va & !mask));
            }
        }
        None
    }

    #[inline]
    pub fn insert(&mut self, va: u64, pa_base: u64, page_shift: u8, attr_idx: u8, sh: u8) {
        // Cache only when page_shift >= 14 (16 KiB or larger blocks) directly,
        // or 4 KiB pages (still safe to tag with exact 4 KiB VPN).
        let idx = ((va >> 14) as usize) & (TLB_ENTRIES - 1);
        let mask = !((1u64 << page_shift) - 1);
        self.entries[idx] = TlbEntry {
            vpn: va & mask,
            pfn_pa: pa_base & mask,
            page_shift,
            attr_idx,
            sh,
            valid: true,
        };
    }
}

#[derive(Debug, Clone, Copy)]
pub struct WalkResult {
    pub pa: u64,
    pub page_shift: u8,
    pub attr_idx: u8,
    pub sh: u8,
}

/// Perform an ARMv8 Stage-1 EL1 translation table walk for `va`.
pub fn walk_s1e1<B: Bus>(bus: &mut B, sys: &SysRegs, va: u64) -> Result<WalkResult, MemFault> {
    let tcr = sys.tcr_el1;
    let use_ttbr1 = (va >> 55) & 1 != 0;

    let (ttbr, tsz, tg_bits, granule_shift) = if use_ttbr1 {
        let t1sz = ((tcr >> 16) & 0x3F) as u32;
        let tg1 = ((tcr >> 30) & 0x3) as u32;
        let gs = match tg1 {
            0b10 => 12u32, // 4 KiB
            0b01 => 14u32, // 16 KiB
            0b11 => 16u32, // 64 KiB
            _ => return Err(MemFault::TranslationFault { va, level: 0 }),
        };
        (sys.ttbr1_el1, t1sz, tg1, gs)
    } else {
        let t0sz = (tcr & 0x3F) as u32;
        let tg0 = ((tcr >> 14) & 0x3) as u32;
        let gs = match tg0 {
            0b00 => 12u32, // 4 KiB
            0b10 => 14u32, // 16 KiB
            0b01 => 16u32, // 64 KiB
            _ => return Err(MemFault::TranslationFault { va, level: 0 }),
        };
        (sys.ttbr0_el1, t0sz, tg0, gs)
    };
    let _ = tg_bits;

    let va_bits = 64u32.saturating_sub(tsz);
    let stride = granule_shift - 3; // 9 for 4K, 11 for 16K, 13 for 64K
    let idx_mask = (1u64 << stride) - 1;

    // Determine starting lookup level per ARMv8-A rules.
    let mut level: u32 = match granule_shift {
        12 => {
            if va_bits > 39 {
                0
            } else if va_bits > 30 {
                1
            } else {
                2
            }
        }
        14 => {
            if va_bits > 47 {
                0
            } else if va_bits > 36 {
                1
            } else if va_bits > 25 {
                2
            } else {
                3
            }
        }
        16 => {
            if va_bits > 42 {
                1
            } else if va_bits > 29 {
                2
            } else {
                3
            }
        }
        _ => return Err(MemFault::TranslationFault { va, level: 0 }),
    };

    // Mask out ASID (bits 63:48) and CnP bit 0.
    let mut table_pa = ttbr & 0x0000_FFFF_FFFF_F000 & !((1u64 << granule_shift) - 1);
    if granule_shift == 14 && level == 0 {
        // Level 0 for 16 KiB resolves only 1 bit (bit 47).
        table_pa = ttbr & 0x0000_FFFF_FFFF_FFE0;
    }

    loop {
        let shift = granule_shift + stride * (3 - level);
        let index = (va >> shift) & idx_mask;
        let desc_pa = table_pa | (index << 3);
        let desc = bus.read_u64(desc_pa)?;

        let dtype = desc & 0x3;
        if dtype == 0 || dtype == 2 {
            return Err(MemFault::TranslationFault {
                va,
                level: level as u8,
            });
        }

        if level == 3 {
            if dtype != 0b11 {
                return Err(MemFault::TranslationFault {
                    va,
                    level: level as u8,
                });
            }
            let page_mask = (1u64 << granule_shift) - 1;
            let pa_base = desc & PA_MASK & !page_mask;
            let attr_idx = ((desc >> 2) & 7) as u8;
            let sh = ((desc >> 8) & 3) as u8;
            return Ok(WalkResult {
                pa: pa_base | (va & page_mask),
                page_shift: granule_shift as u8,
                attr_idx,
                sh,
            });
        } else if dtype == 0b01 {
            // Block descriptor (level 1 or 2)
            let block_mask = (1u64 << shift) - 1;
            let pa_base = desc & PA_MASK & !block_mask;
            let attr_idx = ((desc >> 2) & 7) as u8;
            let sh = ((desc >> 8) & 3) as u8;
            return Ok(WalkResult {
                pa: pa_base | (va & block_mask),
                page_shift: shift as u8,
                attr_idx,
                sh,
            });
        } else {
            // Table descriptor (0b11)
            table_pa = desc & PA_MASK & !((1u64 << granule_shift) - 1);
            level += 1;
        }
    }
}

/// Execute `AT S1E1R, <Xt>` and return the resulting `PAR_EL1` value.
pub fn at_s1e1r<B: Bus>(bus: &mut B, sys: &SysRegs, va: u64) -> u64 {
    if (sys.sctlr_el1 & 1) == 0 {
        let pa = va & 0x0000_FFFF_FFFF_F000;
        return pa | (0xFFu64 << 56);
    }
    match walk_s1e1(bus, sys, va) {
        Ok(res) => {
            let attr = ((sys.mair_el1 >> ((res.attr_idx as u32) * 8)) & 0xFF) as u64;
            let pa_field = res.pa & 0x0000_FFFF_FFFF_F000;
            let sh_field = (res.sh as u64) << 7;
            // Match QEMU ARMv8 PAR_EL1 (F=0): bit 11 (RES1/LPAE) and bit 9 (NS=1) set.
            (attr << 56) | pa_field | (1u64 << 11) | (1u64 << 9) | sh_field
        }
        Err(MemFault::TranslationFault { level, .. }) => {
            // F=1, bit 11 (RES1/LPAE), FST = 0b000100 | level
            1 | (1u64 << 11) | ((0b00_0100u64 | (level as u64 & 3)) << 1)
        }
        Err(_) => 1 | (1u64 << 11) | (0b00_1100u64 << 1),
    }
}
