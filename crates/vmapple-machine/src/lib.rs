//! `#![no_std]` VMAPPLE machine bus integrating Guest RAM, PL011 UART, and GICv3.
//!
//! Copyright (c) 2026 haruka_apps. MIT License.

#![no_std]

pub mod compressed_ram;
pub mod gicv3;
pub mod lz4;
pub mod pl011;
pub mod sparse_ram;

pub use compressed_ram::{CompressedMeta, CompressedSparseRam};
pub use sparse_ram::SparseBootRam;

use aarch64_core::{Bus, MemFault, SysRegs};
use gicv3::{GicV3, GICD_BASE, GICD_SIZE, GICR_BASE, GICR_SIZE};
use pl011::{Pl011, Pl011Sink, PL011_BASE, PL011_SIZE};

/// Backing physical RAM (flat `Vec<u8>` on PC, Flash-RO-XIP + PSRAM page cache on ESP32-S3).
pub trait GuestRam {
    fn read_u8(&mut self, pa: u64) -> Result<u8, MemFault>;
    fn read_u16(&mut self, pa: u64) -> Result<u16, MemFault>;
    fn read_u32(&mut self, pa: u64) -> Result<u32, MemFault>;
    fn read_u64(&mut self, pa: u64) -> Result<u64, MemFault>;

    fn write_u8(&mut self, pa: u64, val: u8) -> Result<(), MemFault>;
    fn write_u16(&mut self, pa: u64, val: u16) -> Result<(), MemFault>;
    fn write_u32(&mut self, pa: u64, val: u32) -> Result<(), MemFault>;
    fn write_u64(&mut self, pa: u64, val: u64) -> Result<(), MemFault>;
}

/// Physical address bus for XNU `RELEASE_ARM64_VMAPPLE`.
pub struct VmAppleBus<M: GuestRam, S: Pl011Sink = ()> {
    pub ram: M,
    pub uart: Pl011,
    pub gic: GicV3,
    pub sink: S,
    pub io_reads: u64,
    pub io_writes: u64,
}

impl<M: GuestRam, S: Pl011Sink> VmAppleBus<M, S> {
    pub fn new(ram: M, sink: S) -> Self {
        Self {
            ram,
            uart: Pl011::new(),
            gic: GicV3::new(),
            sink,
            io_reads: 0,
            io_writes: 0,
        }
    }

    /// Return `true` when the GICv3 Group-0 FIQ line for PPI 27 (virtual timer) is asserted.
    #[inline]
    pub fn fiq_pending(&self, sys: &SysRegs, now: u64) -> bool {
        sys.vtimer_irq_pending(now)
            && !sys.gic_ppi27_active
            && (self.gic.gicd_ctlr & 1) != 0
            && (sys.icc_igrpen0_el1 & 1) != 0
            && sys.icc_pmr_el1 > 0
            && (self.gic.gicr_isenabler0 & (1 << 27)) != 0
            && (self.gic.gicr_igroupr0 & (1 << 27)) == 0
    }
}

impl<M: GuestRam, S: Pl011Sink> Bus for VmAppleBus<M, S> {
    #[inline]
    fn read_u8(&mut self, pa: u64) -> Result<u8, MemFault> {
        if (PL011_BASE..PL011_BASE + PL011_SIZE).contains(&pa) {
            self.io_reads += 1;
            return Ok(self.uart.read(pa - PL011_BASE) as u8);
        }
        self.ram.read_u8(pa)
    }

    #[inline]
    fn read_u16(&mut self, pa: u64) -> Result<u16, MemFault> {
        if (PL011_BASE..PL011_BASE + PL011_SIZE).contains(&pa) {
            self.io_reads += 1;
            return Ok(self.uart.read(pa - PL011_BASE) as u16);
        }
        self.ram.read_u16(pa)
    }

    #[inline]
    fn read_u32(&mut self, pa: u64) -> Result<u32, MemFault> {
        if (PL011_BASE..PL011_BASE + PL011_SIZE).contains(&pa) {
            self.io_reads += 1;
            return Ok(self.uart.read(pa - PL011_BASE));
        }
        if (GICD_BASE..GICD_BASE + GICD_SIZE).contains(&pa) {
            self.io_reads += 1;
            return Ok(self.gic.read_dist_u32(pa - GICD_BASE));
        }
        if (GICR_BASE..GICR_BASE + GICR_SIZE).contains(&pa) {
            self.io_reads += 1;
            return Ok(self.gic.read_redist_u32(pa - GICR_BASE));
        }
        self.ram.read_u32(pa)
    }

    #[inline]
    fn read_u64(&mut self, pa: u64) -> Result<u64, MemFault> {
        if (GICR_BASE..GICR_BASE + GICR_SIZE).contains(&pa) {
            self.io_reads += 1;
            return Ok(self.gic.read_redist_u64(pa - GICR_BASE));
        }
        self.ram.read_u64(pa)
    }

    #[inline]
    fn write_u8(&mut self, pa: u64, val: u8) -> Result<(), MemFault> {
        if (PL011_BASE..PL011_BASE + PL011_SIZE).contains(&pa) {
            self.io_writes += 1;
            self.uart.write(pa - PL011_BASE, val as u32, &mut self.sink);
            return Ok(());
        }
        self.ram.write_u8(pa, val)
    }

    #[inline]
    fn write_u16(&mut self, pa: u64, val: u16) -> Result<(), MemFault> {
        if (PL011_BASE..PL011_BASE + PL011_SIZE).contains(&pa) {
            self.io_writes += 1;
            self.uart.write(pa - PL011_BASE, val as u32, &mut self.sink);
            return Ok(());
        }
        self.ram.write_u16(pa, val)
    }

    #[inline]
    fn write_u32(&mut self, pa: u64, val: u32) -> Result<(), MemFault> {
        if (PL011_BASE..PL011_BASE + PL011_SIZE).contains(&pa) {
            self.io_writes += 1;
            self.uart.write(pa - PL011_BASE, val, &mut self.sink);
            return Ok(());
        }
        if (GICD_BASE..GICD_BASE + GICD_SIZE).contains(&pa) {
            self.io_writes += 1;
            self.gic.write_dist_u32(pa - GICD_BASE, val);
            return Ok(());
        }
        if (GICR_BASE..GICR_BASE + GICR_SIZE).contains(&pa) {
            self.io_writes += 1;
            self.gic.write_redist_u32(pa - GICR_BASE, val);
            return Ok(());
        }
        self.ram.write_u32(pa, val)
    }

    #[inline]
    fn write_u64(&mut self, pa: u64, val: u64) -> Result<(), MemFault> {
        self.ram.write_u64(pa, val)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::vec;

    use super::{GuestRam, SparseBootRam};
    use crate::sparse_ram::PAGE_SIZE;
    use aarch64_core::MemFault;

    #[test]
    fn sparse_ram_ro_and_zero_read() {
        let mut flash = vec![0u8; PAGE_SIZE * 2];
        flash[0x10..0x14].copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
        let ro = [(0x4100_0000, 0x4100_4000)];
        let mut pool = vec![0xAAu8; PAGE_SIZE * 4];
        let mut ram = SparseBootRam::new(0x4000_0000, 0x0400_0000, 0x4100_0000, &flash, &ro, &mut pool);

        assert_eq!(ram.read_u32(0x4100_0010).unwrap(), 0xDEAD_BEEF);
        assert_eq!(ram.read_u64(0x4200_0000).unwrap(), 0);
        assert_eq!(ram.allocated_slots, 0);
    }

    #[test]
    fn sparse_ram_cow_write() {
        let mut flash = vec![0u8; PAGE_SIZE * 2];
        flash[PAGE_SIZE + 0x20..PAGE_SIZE + 0x28].copy_from_slice(&0x1122_3344_5566_7788u64.to_le_bytes());
        let ro = [(0x4100_0000, 0x4100_4000)];
        let mut pool = vec![0xAAu8; PAGE_SIZE * 4];
        let mut ram = SparseBootRam::new(0x4000_0000, 0x0400_0000, 0x4100_0000, &flash, &ro, &mut pool);

        ram.write_u32(0x4100_4020, 0xCAFE_BABE).unwrap();
        assert_eq!(ram.allocated_slots, 1);
        assert_eq!(ram.cow_copies, 1);
        assert_eq!(ram.read_u64(0x4100_4020).unwrap(), 0x1122_3344_CAFE_BABE);
        // Flash backing slice remains unmodified.
        assert_eq!(
            u64::from_le_bytes(flash[PAGE_SIZE + 0x20..PAGE_SIZE + 0x28].try_into().unwrap()),
            0x1122_3344_5566_7788
        );
    }

    #[test]
    fn sparse_ram_ro_write_faults() {
        let flash = vec![0u8; PAGE_SIZE * 2];
        // Page 0 writable, page 1 immutable RO.
        let ro = [(0x4100_4000, 0x4100_8000)];
        let mut pool = vec![0u8; PAGE_SIZE * 4];
        let mut ram = SparseBootRam::new(0x4000_0000, 0x0400_0000, 0x4100_0000, &flash, &ro, &mut pool);

        assert_eq!(
            ram.write_u32(0x4100_4008, 0x1234),
            Err(MemFault::ReadOnlyWrite { pa: 0x4100_4008, size: 4, val: 0x1234 })
        );
        // Cross-page write straddling from writable page 0 into RO page 1 must fail cleanly with 0 slots allocated.
        assert_eq!(
            ram.write_u64(0x4100_3FFC, 0x0102_0304_0506_0708),
            Err(MemFault::ReadOnlyWrite {
                pa: 0x4100_4000,
                size: 8,
                val: 0x0102_0304_0506_0708
            })
        );
        assert_eq!(ram.allocated_slots, 0);
    }

    #[test]
    fn sparse_ram_cross_page_unaligned_rw() {
        let flash = vec![0u8; PAGE_SIZE * 2];
        let ro = [];
        let mut pool = vec![0u8; PAGE_SIZE * 4];
        let mut ram = SparseBootRam::new(0x4000_0000, 0x0400_0000, 0x4100_0000, &flash, &ro, &mut pool);

        let v = 0x0102_0304_0506_0708u64;
        ram.write_u64(0x4100_3FFD, v).unwrap();
        assert_eq!(ram.allocated_slots, 2);
        assert_eq!(ram.read_u64(0x4100_3FFD).unwrap(), v);
    }
}
