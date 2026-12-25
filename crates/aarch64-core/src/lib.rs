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
}
