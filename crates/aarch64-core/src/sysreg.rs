//! AArch64 EL1 system registers and instruction-counted virtual timer.
//!
//! Copyright (c) 2026 haruka_apps. MIT License.

/// Counter/timer backend for `CNTVCT_EL0` / `CNTPCT_EL0`.
pub trait TimerSource {
    fn read_cntvct(&mut self, insns: u64) -> u64;
}

/// Deterministic virtual timer driven strictly by executed instruction count.
#[derive(Debug, Clone, Copy)]
pub struct VirtualTimer {
    pub scale_num: u64,
    pub scale_den: u64,
    pub offset: u64,
}

impl Default for VirtualTimer {
    fn default() -> Self {
        Self {
            scale_num: 1,
            scale_den: 1,
            offset: 0,
        }
    }
}

impl TimerSource for VirtualTimer {
    #[inline]
    fn read_cntvct(&mut self, insns: u64) -> u64 {
        let num = (insns as u128).saturating_mul(self.scale_num as u128);
        let den = (self.scale_den.max(1)) as u128;
        self.offset.wrapping_add((num / den) as u64)
    }
}

/// Packed system register encoding key `(op0, op1, CRn, CRm, op2)`.
#[inline]
pub const fn sys_id(op0: u32, op1: u32, crn: u32, crm: u32, op2: u32) -> u32 {
    (op0 << 14) | (op1 << 11) | (crn << 7) | (crm << 3) | op2
}

/// Extract `sys_id` from an `MRS` / `MSR` / `SYS` instruction word.
#[inline]
pub const fn sys_id_from_insn(insn: u32) -> u32 {
    let op0 = 2 + ((insn >> 19) & 1);
    let op1 = (insn >> 16) & 7;
    let crn = (insn >> 12) & 0xF;
    let crm = (insn >> 8) & 0xF;
    let op2 = (insn >> 5) & 7;
    sys_id(op0, op1, crn, crm, op2)
}

/// Subset of EL1 system registers needed by XNU `RELEASE_ARM64_VMAPPLE`.
#[derive(Debug, Clone)]
pub struct SysRegs {
    pub sctlr_el1: u64,
    pub tcr_el1: u64,
    pub ttbr0_el1: u64,
    pub ttbr1_el1: u64,
    pub mair_el1: u64,
    pub vbar_el1: u64,
    pub cpacr_el1: u64,
    pub contextidr_el1: u64,
    pub tpidr_el0: u64,
    pub tpidrro_el0: u64,
    pub tpidr_el1: u64,
    pub daif: u64,
    pub pan: u64,

    // ID / cache / debug registers (initialized to match QEMU virt max,sme=off).
    pub midr_el1: u64,
    pub mpidr_el1: u64,
    pub id_aa64pfr0_el1: u64,
    pub id_aa64pfr1_el1: u64,
    pub id_aa64dfr0_el1: u64,
    pub id_aa64mmfr0_el1: u64,
    pub clidr_el1: u64,
    pub csselr_el1: u64,
    pub ccsidr_l1d: u64,
    pub ccsidr_l1i: u64,
    pub ccsidr_l2: u64,
    pub dczid_el0: u64,
    pub ctr_el0: u64,
    pub mdscr_el1: u64,
    pub oslar_el1: u64,

    // Generic timer
    pub cntfrq_el0: u64,
    pub cntkctl_el1: u64,
    pub cntv_ctl_el0: u64,
    pub cntv_tval_el0: u64,
    pub cntp_ctl_el0: u64,
    pub cntp_tval_el0: u64,

    // GICv3 CPU interface
    pub icc_sre_el1: u64,
    pub icc_ctlr_el1: u64,
    pub icc_pmr_el1: u64,
    pub icc_bpr0_el1: u64,
    pub icc_bpr1_el1: u64,
    pub icc_igrpen0_el1: u64,
    pub icc_igrpen1_el1: u64,

    // Address translation result
    pub par_el1: u64,
}

impl Default for SysRegs {
    fn default() -> Self {
        Self {
            sctlr_el1: 0x30D0_0800,
            tcr_el1: 0,
            ttbr0_el1: 0,
            ttbr1_el1: 0,
            mair_el1: 0,
            vbar_el1: 0,
            cpacr_el1: 3 << 20,
            contextidr_el1: 0,
            tpidr_el0: 0,
            tpidrro_el0: 0,
            tpidr_el1: 0,
            daif: 0x3C0,
            pan: 0,

            midr_el1: 0x0000_0000_000F_0510,
            mpidr_el1: 0x0000_0000_8000_0000,
            id_aa64pfr0_el1: 0x0000_0000_1101_1111,
            id_aa64pfr1_el1: 0x0010_1010_1000_0121, // SME = 0
            id_aa64dfr0_el1: 0x1000_00F0_1030_560A,
            id_aa64mmfr0_el1: 0x0000_0000_0010_1122, // 4K + 16K supported
            clidr_el1: 0x0000_0000_0000_0123,
            csselr_el1: 0,
            ccsidr_l1d: 0x0000_0000_701F_E01A,
            ccsidr_l1i: 0x0000_0000_201F_E01A,
            ccsidr_l2: 0x0000_0000_71FF_E03A,
            dczid_el0: 0x0000_0000_0000_0004, // 64-byte DC ZVA block
            ctr_el0: 0x0000_0000_8444_C004,
            mdscr_el1: 0,
            oslar_el1: 0,

            cntfrq_el0: 62_500_000,
            cntkctl_el1: 0,
            cntv_ctl_el0: 0,
            cntv_tval_el0: 0,
            cntp_ctl_el0: 0,
            cntp_tval_el0: 0,

            icc_sre_el1: 0x7,
            icc_ctlr_el1: 0x8C00,
            icc_pmr_el1: 0,
            icc_bpr0_el1: 0,
            icc_bpr1_el1: 0,
            icc_igrpen0_el1: 0,
            icc_igrpen1_el1: 0,

            par_el1: 0,
        }
    }
}

impl SysRegs {
    #[inline]
    pub fn read_ccsidr(&self) -> u64 {
        let level = (self.csselr_el1 >> 1) & 7;
        let is_icache = (self.csselr_el1 & 1) != 0;
        match (level, is_icache) {
            (0, false) => self.ccsidr_l1d,
            (0, true) => self.ccsidr_l1i,
            (2, _) => self.ccsidr_l2,
            _ => 0,
        }
    }

    pub fn read(&self, id: u32, insns: u64, timer: &mut dyn TimerSource) -> u64 {
        match id {
            // S2_0_C0_C2_2: MDSCR_EL1
            x if x == sys_id(2, 0, 0, 2, 2) => self.mdscr_el1,
            // S3_0_C0_C0_0: MIDR_EL1
            x if x == sys_id(3, 0, 0, 0, 0) => self.midr_el1,
            // S3_0_C0_C0_5: MPIDR_EL1
            x if x == sys_id(3, 0, 0, 0, 5) => self.mpidr_el1,
            // S3_0_C0_C4_0: ID_AA64PFR0_EL1
            x if x == sys_id(3, 0, 0, 4, 0) => self.id_aa64pfr0_el1,
            // S3_0_C0_C4_1: ID_AA64PFR1_EL1
            x if x == sys_id(3, 0, 0, 4, 1) => self.id_aa64pfr1_el1,
            // S3_0_C0_C5_0: ID_AA64DFR0_EL1
            x if x == sys_id(3, 0, 0, 5, 0) => self.id_aa64dfr0_el1,
            // S3_0_C0_C7_0: ID_AA64MMFR0_EL1
            x if x == sys_id(3, 0, 0, 7, 0) => self.id_aa64mmfr0_el1,
            // S3_0_C1_C0_0: SCTLR_EL1
            x if x == sys_id(3, 0, 1, 0, 0) => self.sctlr_el1,
            // S3_0_C1_C0_2: CPACR_EL1
            x if x == sys_id(3, 0, 1, 0, 2) => self.cpacr_el1,
            // S3_0_C2_C0_0: TTBR0_EL1
            x if x == sys_id(3, 0, 2, 0, 0) => self.ttbr0_el1,
            // S3_0_C2_C0_1: TTBR1_EL1
            x if x == sys_id(3, 0, 2, 0, 1) => self.ttbr1_el1,
            // S3_0_C2_C0_2: TCR_EL1
            x if x == sys_id(3, 0, 2, 0, 2) => self.tcr_el1,
            // S3_0_C7_C4_0: PAR_EL1
            x if x == sys_id(3, 0, 7, 4, 0) => self.par_el1,
            // S3_0_C10_C2_0: MAIR_EL1
            x if x == sys_id(3, 0, 10, 2, 0) => self.mair_el1,
            // S3_0_C12_C0_0: VBAR_EL1
            x if x == sys_id(3, 0, 12, 0, 0) => self.vbar_el1,
            // S3_0_C12_C4_0.. etc: ICC_*
            x if x == sys_id(3, 0, 12, 12, 4) => self.icc_ctlr_el1,
            x if x == sys_id(3, 0, 12, 12, 5) => self.icc_sre_el1,
            x if x == sys_id(3, 0, 4, 6, 0) => self.icc_pmr_el1,
            x if x == sys_id(3, 0, 12, 8, 3) => self.icc_bpr0_el1,
            x if x == sys_id(3, 0, 12, 12, 3) => self.icc_bpr1_el1,
            x if x == sys_id(3, 0, 12, 12, 6) => self.icc_igrpen0_el1,
            x if x == sys_id(3, 0, 12, 12, 7) => self.icc_igrpen1_el1,
            // S3_0_C13_C0_1: CONTEXTIDR_EL1
            x if x == sys_id(3, 0, 13, 0, 1) => self.contextidr_el1,
            // S3_0_C13_C0_4: TPIDR_EL1
            x if x == sys_id(3, 0, 13, 0, 4) => self.tpidr_el1,
            // S3_0_C14_C1_0: CNTKCTL_EL1
            x if x == sys_id(3, 0, 14, 1, 0) => self.cntkctl_el1,
            // S3_1_C0_C0_0: CCSIDR_EL1
            x if x == sys_id(3, 1, 0, 0, 0) => self.read_ccsidr(),
            // S3_1_C0_C0_1: CLIDR_EL1
            x if x == sys_id(3, 1, 0, 0, 1) => self.clidr_el1,
            // S3_2_C0_C0_0: CSSELR_EL1
            x if x == sys_id(3, 2, 0, 0, 0) => self.csselr_el1,
            // S3_3_C0_C0_1: CTR_EL0
            x if x == sys_id(3, 3, 0, 0, 1) => self.ctr_el0,
            // S3_3_C0_C0_7: DCZID_EL0
            x if x == sys_id(3, 3, 0, 0, 7) => self.dczid_el0,
            // S3_3_C4_C2_1: DAIF
            x if x == sys_id(3, 3, 4, 2, 1) => self.daif,
            // S3_3_C4_C2_2: CurrentEL (EL1 = 1 << 2)
            x if x == sys_id(3, 0, 4, 2, 2) => 0x4,
            // S3_3_C4_C2_3: PAN
            x if x == sys_id(3, 0, 4, 2, 3) => self.pan,
            // S3_3_C13_C0_2: TPIDR_EL0
            x if x == sys_id(3, 3, 13, 0, 2) => self.tpidr_el0,
            // S3_3_C13_C0_3: TPIDRRO_EL0
            x if x == sys_id(3, 3, 13, 0, 3) => self.tpidrro_el0,
            // S3_3_C14_C0_0: CNTFRQ_EL0
            x if x == sys_id(3, 3, 14, 0, 0) => self.cntfrq_el0,
            // S3_3_C14_C0_1: CNTPCT_EL0 / S3_3_C14_C0_2: CNTVCT_EL0
            x if x == sys_id(3, 3, 14, 0, 1) || x == sys_id(3, 3, 14, 0, 2) => {
                timer.read_cntvct(insns)
            }
            // S3_3_C14_C2_0: CNTP_TVAL_EL0 / S3_3_C14_C2_1: CNTP_CTL_EL0
            x if x == sys_id(3, 3, 14, 2, 0) => self.cntp_tval_el0,
            x if x == sys_id(3, 3, 14, 2, 1) => self.cntp_ctl_el0,
            // S3_3_C14_C3_0: CNTV_TVAL_EL0 / S3_3_C14_C3_1: CNTV_CTL_EL0
            x if x == sys_id(3, 3, 14, 3, 0) => self.cntv_tval_el0,
            x if x == sys_id(3, 3, 14, 3, 1) => self.cntv_ctl_el0,
            _ => 0,
        }
    }

    /// Write a system register; returns `true` if the TLB must be flushed.
    pub fn write(&mut self, id: u32, val: u64) -> bool {
        let mut flush_tlb = false;
        match id {
            // S2_0_C0_C2_2: MDSCR_EL1
            x if x == sys_id(2, 0, 0, 2, 2) => self.mdscr_el1 = val,
            // S2_0_C1_C0_4: OSLAR_EL1 (write-only)
            x if x == sys_id(2, 0, 1, 0, 4) => self.oslar_el1 = val,
            // S3_0_C1_C0_0: SCTLR_EL1
            x if x == sys_id(3, 0, 1, 0, 0) => {
                if ((self.sctlr_el1 ^ val) & 1) != 0 {
                    flush_tlb = true;
                }
                self.sctlr_el1 = val;
            }
            // S3_0_C1_C0_2: CPACR_EL1
            x if x == sys_id(3, 0, 1, 0, 2) => self.cpacr_el1 = val,
            // S3_0_C2_C0_0: TTBR0_EL1
            x if x == sys_id(3, 0, 2, 0, 0) => {
                if self.ttbr0_el1 != val {
                    flush_tlb = true;
                }
                self.ttbr0_el1 = val;
            }
            // S3_0_C2_C0_1: TTBR1_EL1
            x if x == sys_id(3, 0, 2, 0, 1) => {
                if self.ttbr1_el1 != val {
                    flush_tlb = true;
                }
                self.ttbr1_el1 = val;
            }
            // S3_0_C2_C0_2: TCR_EL1
            x if x == sys_id(3, 0, 2, 0, 2) => {
                if self.tcr_el1 != val {
                    flush_tlb = true;
                }
                self.tcr_el1 = val;
            }
            // S3_0_C4_C2_3: PAN
            x if x == sys_id(3, 0, 4, 2, 3) => self.pan = val & (1 << 22),
            // S3_0_C4_C6_0: ICC_PMR_EL1
            x if x == sys_id(3, 0, 4, 6, 0) => self.icc_pmr_el1 = val & 0xFF,
            // S3_0_C7_C4_0: PAR_EL1
            x if x == sys_id(3, 0, 7, 4, 0) => self.par_el1 = val,
            // S3_0_C10_C2_0: MAIR_EL1
            x if x == sys_id(3, 0, 10, 2, 0) => {
                if self.mair_el1 != val {
                    flush_tlb = true;
                }
                self.mair_el1 = val;
            }
            // S3_0_C12_C0_0: VBAR_EL1
            x if x == sys_id(3, 0, 12, 0, 0) => self.vbar_el1 = val,
            // ICC_*
            x if x == sys_id(3, 0, 12, 8, 3) => self.icc_bpr0_el1 = val & 7,
            x if x == sys_id(3, 0, 12, 12, 3) => self.icc_bpr1_el1 = val & 7,
            x if x == sys_id(3, 0, 12, 12, 4) => self.icc_ctlr_el1 = (self.icc_ctlr_el1 & !0x2) | (val & 0x2),
            x if x == sys_id(3, 0, 12, 12, 5) => self.icc_sre_el1 = (val & 0x7) | 0x1,
            x if x == sys_id(3, 0, 12, 12, 6) => self.icc_igrpen0_el1 = val & 1,
            x if x == sys_id(3, 0, 12, 12, 7) => self.icc_igrpen1_el1 = val & 1,
            // S3_0_C13_C0_1: CONTEXTIDR_EL1
            x if x == sys_id(3, 0, 13, 0, 1) => self.contextidr_el1 = val,
            // S3_0_C13_C0_4: TPIDR_EL1
            x if x == sys_id(3, 0, 13, 0, 4) => self.tpidr_el1 = val,
            // S3_0_C14_C1_0: CNTKCTL_EL1
            x if x == sys_id(3, 0, 14, 1, 0) => self.cntkctl_el1 = val,
            // S3_2_C0_C0_0: CSSELR_EL1
            x if x == sys_id(3, 2, 0, 0, 0) => self.csselr_el1 = val & 0xF,
            // S3_3_C4_C2_1: DAIF
            x if x == sys_id(3, 3, 4, 2, 1) => self.daif = val & 0x3C0,
            // S3_3_C13_C0_2: TPIDR_EL0
            x if x == sys_id(3, 3, 13, 0, 2) => self.tpidr_el0 = val,
            // S3_3_C13_C0_3: TPIDRRO_EL0
            x if x == sys_id(3, 3, 13, 0, 3) => self.tpidrro_el0 = val,
            // Generic timer
            x if x == sys_id(3, 3, 14, 2, 0) => self.cntp_tval_el0 = val & 0xFFFF_FFFF,
            x if x == sys_id(3, 3, 14, 2, 1) => self.cntp_ctl_el0 = val,
            x if x == sys_id(3, 3, 14, 3, 0) => self.cntv_tval_el0 = val & 0xFFFF_FFFF,
            x if x == sys_id(3, 3, 14, 3, 1) => self.cntv_ctl_el0 = val,
            _ => {}
        }
        flush_tlb
    }
}
