//! Minimal ARM PL011 UART model at `0x0900_0000` (`#![no_std]`).
//!
//! Copyright (c) 2026 haruka_apps. MIT License.

pub const PL011_BASE: u64 = 0x0900_0000;
pub const PL011_SIZE: u64 = 0x1000;

const BANNER_PREFIX: &[u8] = b"Darwin Kernel Version ";
const VM_PAGE_PREFIX: &[u8] = b"vm_page_bootstrap:";
const BSD_COPY_PREFIX: &[u8] = b"Copyright (c) 1982";
const HELLO_PREFIX: &[u8] = b"hello from haruka_apps";

/// Optional sink receiving bytes emitted on PL011 `UARTDR`.
pub trait Pl011Sink {
    fn write_byte(&mut self, b: u8);
}

impl Pl011Sink for () {
    #[inline]
    fn write_byte(&mut self, _b: u8) {}
}

/// Minimal PL011 state capturing output lines and detecting the XNU banner line.
#[derive(Debug, Clone)]
pub struct Pl011 {
    pub cr: u32,
    pub lcr_h: u32,
    pub ibrd: u32,
    pub fbrd: u32,
    pub imsc: u32,
    pub line_buf: [u8; 256],
    pub line_len: usize,
    pub banner_buf: [u8; 256],
    pub banner_len: usize,
    pub banner_seen: bool,
    pub vm_page_buf: [u8; 256],
    pub vm_page_len: usize,
    pub vm_page_seen: bool,
    pub bsd_copy_buf: [u8; 256],
    pub bsd_copy_len: usize,
    pub bsd_copy_seen: bool,
    pub hello_buf: [u8; 256],
    pub hello_len: usize,
    pub hello_seen: bool,
    pub tx_bytes: u64,
}

impl Default for Pl011 {
    fn default() -> Self {
        Self::new()
    }
}

impl Pl011 {
    pub const fn new() -> Self {
        Self {
            cr: 0x0300,
            lcr_h: 0,
            ibrd: 0,
            fbrd: 0,
            imsc: 0,
            line_buf: [0; 256],
            line_len: 0,
            banner_buf: [0; 256],
            banner_len: 0,
            banner_seen: false,
            vm_page_buf: [0; 256],
            vm_page_len: 0,
            vm_page_seen: false,
            bsd_copy_buf: [0; 256],
            bsd_copy_len: 0,
            bsd_copy_seen: false,
            hello_buf: [0; 256],
            hello_len: 0,
            hello_seen: false,
            tx_bytes: 0,
        }
    }

    pub fn banner_str(&self) -> Option<&str> {
        if self.banner_seen {
            core::str::from_utf8(&self.banner_buf[..self.banner_len]).ok()
        } else {
            None
        }
    }

    pub fn vm_page_str(&self) -> Option<&str> {
        if self.vm_page_seen {
            core::str::from_utf8(&self.vm_page_buf[..self.vm_page_len]).ok()
        } else {
            None
        }
    }

    pub fn bsd_copy_str(&self) -> Option<&str> {
        if self.bsd_copy_seen {
            core::str::from_utf8(&self.bsd_copy_buf[..self.bsd_copy_len]).ok()
        } else {
            None
        }
    }

    pub fn hello_str(&self) -> Option<&str> {
        if self.hello_seen {
            core::str::from_utf8(&self.hello_buf[..self.hello_len]).ok()
        } else {
            None
        }
    }

    pub fn read(&self, off: u64) -> u32 {
        match off {
            0x00 => 0,     // UARTDR (RX empty)
            0x04 => 0,     // UARTRSR
            0x18 => 0x90,  // UARTFR: TXFE (bit 7) | RXFE (bit 4)
            0x24 => self.ibrd,
            0x28 => self.fbrd,
            0x2C => self.lcr_h,
            0x30 => self.cr,
            0x38 => self.imsc,
            0x3C => 0,     // UARTRIS
            0x40 => 0,     // UARTMIS
            // PrimeCell IDs for PL011
            0xFE0 => 0x11,
            0xFE4 => 0x10,
            0xFE8 => 0x14,
            0xFEC => 0x00,
            0xFF0 => 0x0D,
            0xFF4 => 0xF0,
            0xFF8 => 0x05,
            0xFFC => 0xB1,
            _ => 0,
        }
    }

    pub fn write<S: Pl011Sink>(&mut self, off: u64, val: u32, sink: &mut S) {
        match off {
            0x00 => {
                let b = (val & 0xFF) as u8;
                self.tx_bytes = self.tx_bytes.wrapping_add(1);
                sink.write_byte(b);
                if b == b'\r' {
                    return;
                }
                if b == b'\n' {
                    if !self.banner_seen && contains_bytes(&self.line_buf[..self.line_len], BANNER_PREFIX) {
                        self.banner_seen = true;
                        self.banner_len = self.line_len;
                        self.banner_buf[..self.line_len].copy_from_slice(&self.line_buf[..self.line_len]);
                    }
                    if !self.vm_page_seen && contains_bytes(&self.line_buf[..self.line_len], VM_PAGE_PREFIX) {
                        self.vm_page_seen = true;
                        self.vm_page_len = self.line_len;
                        self.vm_page_buf[..self.line_len].copy_from_slice(&self.line_buf[..self.line_len]);
                    }
                    if !self.bsd_copy_seen && contains_bytes(&self.line_buf[..self.line_len], BSD_COPY_PREFIX) {
                        self.bsd_copy_seen = true;
                        self.bsd_copy_len = self.line_len;
                        self.bsd_copy_buf[..self.line_len].copy_from_slice(&self.line_buf[..self.line_len]);
                    }
                    if !self.hello_seen && contains_bytes(&self.line_buf[..self.line_len], HELLO_PREFIX) {
                        self.hello_seen = true;
                        self.hello_len = self.line_len;
                        self.hello_buf[..self.line_len].copy_from_slice(&self.line_buf[..self.line_len]);
                    }
                    self.line_len = 0;
                } else if self.line_len < self.line_buf.len() {
                    self.line_buf[self.line_len] = b;
                    self.line_len += 1;
                }
            }
            0x24 => self.ibrd = val,
            0x28 => self.fbrd = val,
            0x2C => self.lcr_h = val,
            0x30 => self.cr = val,
            0x38 => self.imsc = val,
            _ => {}
        }
    }
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.len() > haystack.len() {
        return false;
    }
    for i in 0..=(haystack.len() - needle.len()) {
        if &haystack[i..i + needle.len()] == needle {
            return true;
        }
    }
    false
}
