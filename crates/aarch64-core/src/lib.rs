//! Independently written `#![no_std]` AArch64 EL1 interpreter core.
//!
//! Copyright (c) 2026 haruka_apps. MIT License.

#![no_std]

pub mod exec;
pub mod memory;
pub mod mmu;
pub mod simd;
pub mod sysreg;

pub use exec::{Cpu, HvcHandler, StepError, ZeroHvcHandler};
pub use memory::{Bus, MemFault};
pub use sysreg::{SysRegs, TimerSource, VirtualTimer};

#[cfg(test)]
mod tests {
    use super::*;

    struct TestRam {
        base: u64,
        data: [u8; 65536],
    }

    impl TestRam {
        fn new(base: u64) -> Self {
            Self {
                base,
                data: [0; 65536],
            }
        }
        fn off(&self, pa: u64) -> Result<usize, MemFault> {
            if pa < self.base || pa >= self.base + self.data.len() as u64 {
                return Err(MemFault::BusError { pa });
            }
            Ok((pa - self.base) as usize)
        }
    }

    impl Bus for TestRam {
        fn read_u8(&mut self, pa: u64) -> Result<u8, MemFault> {
            Ok(self.data[self.off(pa)?])
        }
        fn read_u16(&mut self, pa: u64) -> Result<u16, MemFault> {
            let o = self.off(pa)?;
            Ok(u16::from_le_bytes([self.data[o], self.data[o + 1]]))
        }
        fn read_u32(&mut self, pa: u64) -> Result<u32, MemFault> {
            let o = self.off(pa)?;
            Ok(u32::from_le_bytes([self.data[o], self.data[o + 1], self.data[o + 2], self.data[o + 3]]))
        }
        fn read_u64(&mut self, pa: u64) -> Result<u64, MemFault> {
            let o = self.off(pa)?;
            Ok(u64::from_le_bytes(self.data[o..o + 8].try_into().unwrap()))
        }
        fn write_u8(&mut self, pa: u64, val: u8) -> Result<(), MemFault> {
            let o = self.off(pa)?;
            self.data[o] = val;
            Ok(())
        }
        fn write_u16(&mut self, pa: u64, val: u16) -> Result<(), MemFault> {
            let o = self.off(pa)?;
            self.data[o..o + 2].copy_from_slice(&val.to_le_bytes());
            Ok(())
        }
        fn write_u32(&mut self, pa: u64, val: u32) -> Result<(), MemFault> {
            let o = self.off(pa)?;
            self.data[o..o + 4].copy_from_slice(&val.to_le_bytes());
            Ok(())
        }
        fn write_u64(&mut self, pa: u64, val: u64) -> Result<(), MemFault> {
            let o = self.off(pa)?;
            self.data[o..o + 8].copy_from_slice(&val.to_le_bytes());
            Ok(())
        }
    }

    #[test]
    fn alu_flags_and_bitmasks() {
        let (r, f) = exec::add_with_carry(u64::MAX, 1, false, true);
        assert_eq!(r, 0);
        assert_eq!(f, 0x6000_0000); // Z=1, C=1
        let (w, t) = exec::decode_bit_masks(1, 3, 0, true, 64).unwrap();
        assert_eq!(w, 0xF);
        assert_eq!(t, 0xF);
        let (w2, _) = exec::decode_bit_masks(0, 0x34, 0, true, 64).unwrap();
        assert_eq!(w2, 0x1F1F_1F1F_1F1F_1F1F);
    }

    #[test]
    fn simd_movi_uminv_tbl_and_ld4() {
        let mut cpu = Cpu::new();
        let mut ram = TestRam::new(0x1000);
        let mut t = VirtualTimer::default();
        let mut h = ZeroHvcHandler;
        // movi v0.2d, #0
        cpu.v[0] = [u64::MAX, u64::MAX];
        cpu.step_with_opcode(0x6F00_E400, &mut ram, &mut t, &mut h).unwrap();
        assert_eq!(cpu.v[0], [0, 0]);
        // dup v1.16b, w0 (w0 = 0x42)
        cpu.x[0] = 0x42;
        cpu.step_with_opcode(0x4E01_0C01, &mut ram, &mut t, &mut h).unwrap();
        assert_eq!(cpu.v[1], [0x4242_4242_4242_4242; 2]);
        // uminv b2, v1.16b
        cpu.v[1][0] = 0x4242_4207_4242_4242;
        cpu.step_with_opcode(0x6E31_A822, &mut ram, &mut t, &mut h).unwrap();
        assert_eq!(cpu.v[2], [0x07, 0]);
        // tbl v3.16b, {v1.16b}, v0.16b (v0 all zeros -> repeats byte 0 = 0x42)
        cpu.step_with_opcode(0x4E00_0023, &mut ram, &mut t, &mut h).unwrap();
        assert_eq!(cpu.v[3], [0x4242_4242_4242_4242; 2]);
    }

    #[test]
    fn atomics_cas_ldadd_swpb() {
        let mut cpu = Cpu::new();
        let mut ram = TestRam::new(0x1000);
        let mut t = VirtualTimer::default();
        let mut h = ZeroHvcHandler;
        ram.write_u64(0x2000, 10).unwrap();
        cpu.x[0] = 0x2000;
        cpu.x[1] = 10;
        cpu.x[2] = 99;
        // cas x1, x2, [x0]
        cpu.step_with_opcode(0xC8A1_7C02, &mut ram, &mut t, &mut h).unwrap();
        assert_eq!(ram.read_u64(0x2000).unwrap(), 99);
        assert_eq!(cpu.x[1], 10);
        // ldadd x1, x3, [x0]
        cpu.step_with_opcode(0xF821_0003, &mut ram, &mut t, &mut h).unwrap();
        assert_eq!(cpu.x[3], 99);
        assert_eq!(ram.read_u64(0x2000).unwrap(), 109);
    }

    #[test]
    fn mmu_16k_walk_and_at_s1e1r() {
        let mut cpu = Cpu::new();
        let mut ram = TestRam::new(0x10000);
        // 16 KiB granule, T1SZ=28 (36-bit VA -> starts at level 2), TTBR1 = 0x10000
        cpu.sys.tcr_el1 = (28 << 16) | (0b01 << 30);
        cpu.sys.ttbr1_el1 = 0x10000;
        cpu.sys.mair_el1 = 0xFF;
        cpu.sys.sctlr_el1 = 0x30D0_0801; // M=1
        // VA = 0xfffffe00_0700_4123 -> L2 idx = (va >> 25) & 0x7FF, L3 idx = (va >> 14) & 0x7FF
        let va: u64 = 0xFFFF_FE00_0700_4123;
        let l2_idx = (va >> 25) & 0x7FF;
        let l3_idx = (va >> 14) & 0x7FF;
        // L2 table entry -> L3 table at 0x14000
        ram.write_u64(0x10000 + l2_idx * 8, 0x14000 | 0b11).unwrap();
        // L3 page entry -> PA 0x18000, attr_idx=0, SH=3
        ram.write_u64(0x14000 + l3_idx * 8, 0x18000 | (3 << 8) | 0b11).unwrap();
        assert_eq!(cpu.translate(&mut ram, va).unwrap(), 0x18123);
        let par = mmu::at_s1e1r(&mut ram, &cpu.sys, va);
        assert_eq!(par, 0xFF00_0000_0001_8B80);
    }

    #[test]
    fn simd_v030_ops() {
        let mut cpu = Cpu::new();
        let mut ram = TestRam::new(0x1000);
        let mut t = VirtualTimer::default();
        let mut h = ZeroHvcHandler;

        // st2.2d {v0, v1}, [x15] (0x4C008DE0)
        cpu.x[15] = 0x2000;
        cpu.v[0] = [0x1111_2222_3333_4444, 0xAAAA_BBBB_CCCC_DDDD];
        cpu.v[1] = [0x5555_6666_7777_8888, 0xEEEE_FFFF_0000_1111];
        cpu.step_with_opcode(0x4C00_8DE0, &mut ram, &mut t, &mut h).unwrap();
        assert_eq!(ram.read_u64(0x2000).unwrap(), 0x1111_2222_3333_4444);
        assert_eq!(ram.read_u64(0x2008).unwrap(), 0x5555_6666_7777_8888);
        assert_eq!(ram.read_u64(0x2010).unwrap(), 0xAAAA_BBBB_CCCC_DDDD);
        assert_eq!(ram.read_u64(0x2018).unwrap(), 0xEEEE_FFFF_0000_1111);

        // ld1r.2d {v0}, [x10] (0x4D40CD40)
        cpu.x[10] = 0x2008;
        cpu.step_with_opcode(0x4D40_CD40, &mut ram, &mut t, &mut h).unwrap();
        assert_eq!(cpu.v[0], [0x5555_6666_7777_8888, 0x5555_6666_7777_8888]);

        // shrn.2s v6, v2, #6 (0x0F3A8446) and shrn2.4s v6, v3, #6 (0x4F3A8466)
        cpu.v[2] = [0x0000_0000_0000_0040, 0x0000_0000_0000_0080];
        cpu.v[3] = [0x0000_0000_0000_00C0, 0x0000_0000_0000_0100];
        cpu.step_with_opcode(0x0F3A_8446, &mut ram, &mut t, &mut h).unwrap();
        cpu.step_with_opcode(0x4F3A_8466, &mut ram, &mut t, &mut h).unwrap();
        assert_eq!(cpu.v[6], [0x0000_0002_0000_0001, 0x0000_0004_0000_0003]);

        // mov.s w15, v16[2] (0x0E143E0F)
        cpu.v[16] = [0, 0xDEAD_BEEF_1234_5678];
        cpu.step_with_opcode(0x0E14_3E0F, &mut ram, &mut t, &mut h).unwrap();
        assert_eq!(cpu.x[15], 0x1234_5678);

        // mov.d v0[1], v1[0] (0x6E180420)
        cpu.v[0] = [0x01, 0x02];
        cpu.v[1] = [0x99, 0xAA];
        cpu.step_with_opcode(0x6E18_0420, &mut ram, &mut t, &mut h).unwrap();
        assert_eq!(cpu.v[0], [0x01, 0x99]);

        // uzp1.4s v4, v4, v5 (0x4E851884)
        cpu.v[4] = [0x0000_0002_0000_0001, 0x0000_0004_0000_0003];
        cpu.v[5] = [0x0000_0006_0000_0005, 0x0000_0008_0000_0007];
        cpu.step_with_opcode(0x4E85_1884, &mut ram, &mut t, &mut h).unwrap();
        assert_eq!(cpu.v[4], [0x0000_0003_0000_0001, 0x0000_0007_0000_0005]);

        // zip1.2s v3, v4, v2 (0x0E823883) and zip2.2s v3, v4, v2 (0x0E827883)
        cpu.v[2] = [0x0000_0022_0000_0021, 0];
        cpu.step_with_opcode(0x0E82_3883, &mut ram, &mut t, &mut h).unwrap();
        assert_eq!(cpu.v[3], [0x0000_0021_0000_0001, 0]);
        cpu.step_with_opcode(0x0E82_7883, &mut ram, &mut t, &mut h).unwrap();
        assert_eq!(cpu.v[3], [0x0000_0022_0000_0003, 0]);

        // ext.16b v2, v2, v2, #8 (0x6E024042)
        cpu.v[2] = [0xAAAA_AAAA_AAAA_AAAA, 0xBBBB_BBBB_BBBB_BBBB];
        cpu.step_with_opcode(0x6E02_4042, &mut ram, &mut t, &mut h).unwrap();
        assert_eq!(cpu.v[2], [0xBBBB_BBBB_BBBB_BBBB, 0xAAAA_AAAA_AAAA_AAAA]);
    }

    #[test]
    fn v040_fiq_eret_timer_and_ops() {
        let mut cpu = Cpu::new();
        let mut ram = TestRam::new(0x1000);
        let mut t = VirtualTimer { scale_num: 1, scale_den: 1, offset: 100 };
        let mut h = ZeroHvcHandler;

        // Timer TVAL/CTL/ISTATUS + ICC_IAR0/EOIR0
        cpu.sys.vbar_el1 = 0xFFFF_FE00_0745_9000;
        cpu.sys.write(sysreg::sys_id(3, 3, 14, 3, 0), 10, 0, &mut t); // CNTV_TVAL_EL0 = 10 -> cval=110
        cpu.sys.write(sysreg::sys_id(3, 3, 14, 3, 1), 1, 0, &mut t);  // CNTV_CTL_EL0 = ENABLE
        assert!(!cpu.sys.vtimer_irq_pending(105));
        assert!(cpu.sys.vtimer_irq_pending(110));
        assert_eq!(cpu.sys.read(sysreg::sys_id(3, 3, 14, 3, 1), 10, &mut t), 5); // ENABLE | ISTATUS
        assert_eq!(cpu.sys.read(sysreg::sys_id(3, 0, 12, 8, 0), 10, &mut t), 27); // IAR0 -> PPI 27
        assert_eq!(cpu.sys.read(sysreg::sys_id(3, 0, 12, 8, 0), 10, &mut t), 1023); // active -> spurious
        cpu.sys.write(sysreg::sys_id(3, 0, 12, 8, 1), 27, 10, &mut t); // EOIR0
        assert!(!cpu.sys.gic_ppi27_active);

        // take_fiq from SP0 -> ERET restores SP0, PC, DAIF
        cpu.pc = 0x1234;
        cpu.sp_el1 = 0x8888;
        cpu.sp = 0x4444;
        cpu.sp_sel = 0;
        cpu.sys.daif = 0; // FIQ unmasked
        assert!(cpu.maybe_take_fiq(true));
        assert_eq!(cpu.pc, 0xFFFF_FE00_0745_9100);
        assert_eq!(cpu.sp_sel, 1);
        assert_eq!(cpu.sp, 0x8888);
        assert_eq!(cpu.sp_el0, 0x4444);
        assert_eq!(cpu.sys.elr_el1, 0x1234);
        assert_eq!(cpu.sys.daif, 0x3C0);
        cpu.step_with_opcode(0xD69F_03E0, &mut ram, &mut t, &mut h).unwrap(); // ERET
        assert_eq!(cpu.pc, 0x1234);
        assert_eq!(cpu.sp_sel, 0);
        assert_eq!(cpu.sp, 0x4444);
        assert_eq!(cpu.sys.daif, 0);

        // CASP x0, x1, x2, x3, [x8] (0x48207d02)
        ram.write_u64(0x2000, 11).unwrap();
        ram.write_u64(0x2008, 22).unwrap();
        cpu.x[8] = 0x2000;
        cpu.x[0] = 11;
        cpu.x[1] = 22;
        cpu.x[2] = 33;
        cpu.x[3] = 44;
        cpu.step_with_opcode(0x4820_7D02, &mut ram, &mut t, &mut h).unwrap();
        assert_eq!(ram.read_u64(0x2000).unwrap(), 33);
        assert_eq!(ram.read_u64(0x2008).unwrap(), 44);
        assert_eq!(cpu.x[0], 11);
        assert_eq!(cpu.x[1], 22);

        // LDUMAX w1, w8, [x8] (0xb8216108) & LDSMAX x9, x8, [x8] (0xf8294108)
        ram.write_u32(0x2010, 5).unwrap();
        cpu.x[8] = 0x2010;
        cpu.x[1] = 12;
        cpu.step_with_opcode(0xB821_6108, &mut ram, &mut t, &mut h).unwrap();
        assert_eq!(cpu.x[8], 5);
        assert_eq!(ram.read_u32(0x2010).unwrap(), 12);

        ram.write_u64(0x2020, (-5i64) as u64).unwrap();
        cpu.x[8] = 0x2020;
        cpu.x[9] = 3;
        cpu.step_with_opcode(0xF829_4108, &mut ram, &mut t, &mut h).unwrap();
        assert_eq!(cpu.x[8], (-5i64) as u64);
        assert_eq!(ram.read_u64(0x2020).unwrap(), 3);

        // CNT v0.8b, v0.8b (0x0e205800)
        cpu.v[0] = [0xFF0F_0703_0100_8040, 0];
        cpu.step_with_opcode(0x0E20_5800, &mut ram, &mut t, &mut h).unwrap();
        assert_eq!(cpu.v[0], [0x0804_0302_0100_0101, 0]);

        // XTN v0.2s, v1.2d (0x0ea12820)
        cpu.v[1] = [0xDEAD_BEEF_1111_2222, 0xCAFE_BABE_3333_4444];
        cpu.step_with_opcode(0x0EA1_2820, &mut ram, &mut t, &mut h).unwrap();
        assert_eq!(cpu.v[0], [0x3333_4444_1111_2222, 0]);

        // ADDV s0, v0.4s (0x4eb1b800)
        cpu.v[0] = [0x0000_0002_0000_0001, 0x0000_0004_0000_0003];
        cpu.step_with_opcode(0x4EB1_B800, &mut ram, &mut t, &mut h).unwrap();
        assert_eq!(cpu.v[0], [10, 0]);

        // FNEG v0.2d, v0.2d (0x6ee0f800)
        cpu.v[0] = [0x0000_0000_0000_0001, 0x8000_0000_0000_0002];
        cpu.step_with_opcode(0x6EE0_F800, &mut ram, &mut t, &mut h).unwrap();
        assert_eq!(cpu.v[0], [0x8000_0000_0000_0001, 0x0000_0000_0000_0002]);

        // BFXIL x10, x20, #24, #12 (0xb3588e8a) — regression test for BFM tmask
        cpu.x[20] = 0x0010_0000_0000_0081;
        cpu.x[10] = 0xABCD_0000_0000_0000;
        cpu.step_with_opcode(0xB358_8E8A, &mut ram, &mut t, &mut h).unwrap();
        assert_eq!(cpu.x[10], 0xABCD_0000_0000_0000);
    }
}
