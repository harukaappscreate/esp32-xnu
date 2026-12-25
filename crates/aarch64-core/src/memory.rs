//! Physical memory bus trait and fault types for `aarch64-core`.
//!
//! Copyright (c) 2026 haruka_apps. MIT License.

/// Fault raised by memory translation or physical bus access.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemFault {
    TranslationFault { va: u64, level: u8 },
    PermissionFault { va: u64 },
    BusError { pa: u64 },
    ReadOnlyWrite { pa: u64, size: u8, val: u64 },
}

/// Physical address space implemented by the host machine (`VmAppleBus`, etc.).
pub trait Bus {
    fn read_u8(&mut self, pa: u64) -> Result<u8, MemFault>;
    fn read_u16(&mut self, pa: u64) -> Result<u16, MemFault>;
    fn read_u32(&mut self, pa: u64) -> Result<u32, MemFault>;
    fn read_u64(&mut self, pa: u64) -> Result<u64, MemFault>;

    fn write_u8(&mut self, pa: u64, val: u8) -> Result<(), MemFault>;
    fn write_u16(&mut self, pa: u64, val: u16) -> Result<(), MemFault>;
    fn write_u32(&mut self, pa: u64, val: u32) -> Result<(), MemFault>;
    fn write_u64(&mut self, pa: u64, val: u64) -> Result<(), MemFault>;

    #[inline]
    fn read_u128(&mut self, pa: u64) -> Result<u128, MemFault> {
        let lo = self.read_u64(pa)? as u128;
        let hi = self.read_u64(pa.wrapping_add(8))? as u128;
        Ok(lo | (hi << 64))
    }

    #[inline]
    fn write_u128(&mut self, pa: u64, val: u128) -> Result<(), MemFault> {
        self.write_u64(pa, val as u64)?;
        self.write_u64(pa.wrapping_add(8), (val >> 64) as u64)
    }

    #[inline]
    fn fetch_u32(&mut self, pa: u64) -> Result<u32, MemFault> {
        self.read_u32(pa)
    }
}
