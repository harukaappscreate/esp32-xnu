//! ESP32-S3 (N16R8) XNU Target B (xnu-12377.121.6, VMAPPLE) interactive shell firmware.
//!
//! Copyright (c) 2026 haruka_apps. MIT License.
//!
//! Runs completely without an SD card (Plan A: in-PSRAM LZ4 compression):
//! - XNU image lives in the `xnu_img` flash partition at offset `0x110000` and is
//!   mapped read-only via `cache_dbus_mmu_set` (Flash XIP).
//! - 8 MiB Octal PSRAM (512 × 16 KiB pages) holds `HOT_FRAMES` uncompressed hot
//!   frames plus a compacting LZ4 compressed arena and a 16 KiB scratch page.
//! - Evicted all-zero or Flash-identical pages are dropped (0 bytes stored).
//! - Every compressed reload verifies a 64-bit FNV-1a checksum and halts immediately
//!   on any mismatch (`MemFault::DecompressCorrupt`).
//! - Any write to strictly immutable Flash RO ranges halts immediately with
//!   step, PC, VA, PA, size, and value shown on both ILI9341 LCD and USB serial.
//! - Phase 1 (deterministic self-test): injects `hello`, `help`, `uname`, `mem` at
//!   fixed instruction counts, verifies all 26 checkpoints + FINAL + `hello` waveform
//!   FNV-1a checksum against PC golden values, then emits one `ESP32XNU_LOG` +
//!   `ESP32XNU_LCD` capture bundle.
//! - Phase 2 (live interactive shell): bridges USB-Serial-JTAG RX into PL011 RX,
//!   mirrors live PL011 TX to both USB serial and scrolling ILI9341 LCD (text above
//!   the waveform strip), renders a progressive CYAN->GREEN waveform while XNU
//!   synthesizes speech, streams verified Base64 8 kHz PCM for `tools/talk.py`, and
//!   fast-forwards XNU's `machine_idle` wait (with 1 ms-polled sleep).

#![no_std]
#![no_main]

extern crate alloc;

mod display;
mod font;
mod xnu_layout;

use alloc::boxed::Box;
use core::cell::RefCell;
use core::fmt::Write as _;
use critical_section::Mutex;
use display::{Console, CYAN, GREEN, RED, WHITE, YELLOW};
use esp_hal::clock::CpuClock;
use esp_hal::delay::Delay;
use esp_hal::dma_tx_buffer;
use esp_hal::gpio::{Level, Output, OutputConfig};
use esp_hal::main;
use esp_hal::psram::{FlashFreq, Psram, PsramConfig, PsramMode, SpiRamFreq};
use esp_hal::spi::master::{Config as SpiConfig, Spi};
use esp_hal::spi::Mode;
use esp_hal::system::reset_reason;
use esp_hal::time::{Instant, Rate};
use esp_hal::usb::usb_serial_jtag::UsbSerialJtag;
use esp_println::Printer;

use aarch64_core::mmu::{walk_s1, AccessType};
use aarch64_core::{Cpu, MemFault, StepError, TimerSource, VirtualTimer, ZeroHvcHandler};
use vmapple_machine::pl011::{AudioDoorbell, Pl011Sink};
use vmapple_machine::{CompressedMeta, CompressedSparseRam, GuestRam, VmAppleBus};

static mut RAM_META: CompressedMeta = CompressedMeta::zeroed();

esp_bootloader_esp_idf::esp_app_desc!();

const LCD_MHZ: u32 = 20;
const XNU_FLASH_OFFSET: u32 = 0x0011_0000;
const EXTMEM_ORIGIN: u32 = 0x3C00_0000;
const MMU_PAGE_SIZE: u32 = 0x0001_0000; // 64 KiB
const MMU_ACCESS_FLASH: u32 = 0;
/// `machine_idle()` entry VA for the current `b_64m_v060` XNU build (Phase-2 only).
const MACHINE_IDLE_PC: u64 = 0xFFFF_FE00_0746_A4CC;
const LCD_RING_CAP: usize = 256;

const BOOT_LOG_CAP: usize = 12288;

struct BootLog {
    buf: [u8; BOOT_LOG_CAP],
    len: usize,
}

static BOOT_LOG: Mutex<RefCell<BootLog>> = Mutex::new(RefCell::new(BootLog {
    buf: [0; BOOT_LOG_CAP],
    len: 0,
}));

const LINE_CAP: usize = 200;

struct Line {
    buf: [u8; LINE_CAP],
    len: usize,
}

impl Line {
    const fn new() -> Self {
        Self {
            buf: [0; LINE_CAP],
            len: 0,
        }
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

impl core::fmt::Write for Line {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let n = s.len().min(self.buf.len() - self.len);
        self.buf[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}

fn serial_write(bytes: &[u8]) {
    Printer::write_bytes(bytes);
}

fn log_append_raw(bytes: &[u8]) {
    critical_section::with(|cs| {
        if let Ok(mut l) = BOOT_LOG.borrow(cs).try_borrow_mut() {
            let avail = BOOT_LOG_CAP.saturating_sub(l.len);
            let n = bytes.len().min(avail);
            let at = l.len;
            l.buf[at..at + n].copy_from_slice(&bytes[..n]);
            l.len += n;
        }
    });
}

fn log_serial_only(msg: &str) {
    serial_write(msg.as_bytes());
    serial_write(b"\r\n");
    log_append_raw(msg.as_bytes());
    log_append_raw(b"\r\n");
}

fn log_and_show(lcd: &mut Console<'_>, color: u16, msg: &str) {
    lcd.print_line(color, msg);
    log_serial_only(msg);
}

fn log_and_show_wrapped(lcd: &mut Console<'_>, color: u16, msg: &str) {
    lcd.print_wrapped(color, msg);
    log_serial_only(msg);
}

fn dump_boot_log() {
    serial_write(b"\r\n--- ESP32XNU_LOG_BEGIN ---\r\n");
    critical_section::with(|cs| {
        if let Ok(l) = BOOT_LOG.borrow(cs).try_borrow() {
            serial_write(&l.buf[..l.len]);
        }
    });
    serial_write(b"--- ESP32XNU_LOG_END ---\r\n");
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let delay = Delay::new();
    let mut line = Line::new();
    let _ = write!(line, "\r\n*** PANIC: {}\r\n", info);
    loop {
        serial_write(&line.buf[..line.len]);
        dump_boot_log();
        delay.delay_millis(5000);
    }
}

fn halt_with_lcd(lcd: &mut Console<'_>, lines: &[&str]) -> ! {
    for &l in lines {
        log_and_show_wrapped(lcd, RED, l);
    }
    log_and_show(lcd, YELLOW, "HALTED");
    let delay = Delay::new();
    loop {
        dump_boot_log();
        lcd.dump_rle_serial(serial_write);
        delay.delay_millis(10_000);
    }
}

fn test_psram(start: *mut u8, size: usize) -> usize {
    let words = size / 4;
    let p = start as *mut u32;
    let pattern = |i: usize| (i as u32).wrapping_mul(0x9E37_79B9) ^ 0xA5A5_5A5A;
    for i in 0..words {
        unsafe { p.add(i).write_volatile(pattern(i)) };
    }
    let mut bad = 0usize;
    for i in 0..words {
        if unsafe { p.add(i).read_volatile() } != pattern(i) {
            bad += 1;
        }
    }
    bad
}

/// Map the `xnu_img` flash partition read-only into DBus virtual address space.
/// MUST live in IRAM and MUST NOT read Flash/rodata or panic while DCache is suspended.
/// ROM `extern "C"` declarations and DCache suspend/resume pattern follow
/// `esp-hal/src/psram/esp32s3.rs` (`map_psram`, MIT OR Apache-2.0, Copyright 2021 esp-rs).
#[esp_hal::ram]
fn map_flash_xip(vaddr: u32, flash_paddr: u32, num_pages_64k: u32) -> i32 {
    unsafe extern "C" {
        fn Cache_Suspend_DCache();
        fn Cache_Resume_DCache(param: u32);
        fn cache_dbus_mmu_set(
            ext_ram: u32,
            vaddr: u32,
            paddr: u32,
            psize: u32,
            num: u32,
            fixed: u32,
        ) -> i32;
    }
    unsafe { Cache_Suspend_DCache() };
    let res = unsafe {
        cache_dbus_mmu_set(MMU_ACCESS_FLASH, vaddr, flash_paddr, 64, num_pages_64k, 0)
    };
    unsafe { Cache_Resume_DCache(0) };
    res
}

struct SerialMirrorSink {
    log_to_boot: bool,
    capture_lcd: bool,
    osc_state: u8,
    lcd_buf: [u8; LCD_RING_CAP],
    lcd_head: usize,
    lcd_tail: usize,
    lcd_count: usize,
}

impl SerialMirrorSink {
    const fn new() -> Self {
        Self {
            log_to_boot: true,
            capture_lcd: false,
            osc_state: 0,
            lcd_buf: [0; LCD_RING_CAP],
            lcd_head: 0,
            lcd_tail: 0,
            lcd_count: 0,
        }
    }

    fn drain_lcd(&mut self, out: &mut [u8]) -> usize {
        let mut n = 0usize;
        while n < out.len() && self.lcd_count > 0 {
            out[n] = self.lcd_buf[self.lcd_head];
            self.lcd_head = (self.lcd_head + 1) % LCD_RING_CAP;
            self.lcd_count -= 1;
            n += 1;
        }
        n
    }
}

impl Pl011Sink for SerialMirrorSink {
    #[inline]
    fn write_byte(&mut self, b: u8) {
        // Hide internal OSC audio doorbells (`ESC ] ... BEL`) from serial/LCD/BOOT_LOG.
        match self.osc_state {
            0 => {
                if b == 0x1B {
                    self.osc_state = 1;
                    return;
                }
            }
            1 => {
                if b == b']' {
                    self.osc_state = 2;
                    return;
                }
                if b == 0x1B {
                    return;
                }
                self.osc_state = 0;
            }
            _ => {
                if b == 0x07 {
                    self.osc_state = 0;
                } else if b == 0x1B {
                    self.osc_state = 1;
                }
                return;
            }
        }
        serial_write(&[b]);
        if self.log_to_boot {
            log_append_raw(&[b]);
        }
        if self.capture_lcd && self.lcd_count < LCD_RING_CAP {
            self.lcd_buf[self.lcd_tail] = b;
            self.lcd_tail = (self.lcd_tail + 1) % LCD_RING_CAP;
            self.lcd_count += 1;
        }
    }
}

struct ActiveWave {
    buf_va: u64,
    len_va: u64,
    total_samples: u32,
    drawn_cols: usize,
}

struct El0PeekCache {
    vpn: u64,
    pfn: u64,
}

impl El0PeekCache {
    const fn new() -> Self {
        Self { vpn: u64::MAX, pfn: 0 }
    }

    #[inline]
    fn read_u8<M: GuestRam, S: Pl011Sink>(
        &mut self,
        bus: &mut VmAppleBus<M, S>,
        cpu: &mut Cpu,
        last_el0_ttbr0: u64,
        va: u64,
    ) -> Result<u8, MemFault> {
        let vpn = va & !0x3FFF;
        if vpn != self.vpn {
            let saved = cpu.sys.ttbr0_el1;
            if cpu.sys.ttbr0_el1 == 0 && last_el0_ttbr0 != 0 {
                cpu.sys.ttbr0_el1 = last_el0_ttbr0;
            }
            let wr = walk_s1(bus, &cpu.sys, vpn, AccessType::Read, true, false);
            cpu.sys.ttbr0_el1 = saved;
            let wr = wr?;
            self.vpn = vpn;
            self.pfn = wr.pa & !0x3FFF;
        }
        bus.ram.peek_u8(self.pfn | (va & 0x3FFF))
    }

    fn read_i16<M: GuestRam, S: Pl011Sink>(
        &mut self,
        bus: &mut VmAppleBus<M, S>,
        cpu: &mut Cpu,
        last_el0_ttbr0: u64,
        va: u64,
    ) -> Result<i16, MemFault> {
        let b0 = self.read_u8(bus, cpu, last_el0_ttbr0, va)?;
        let b1 = self.read_u8(bus, cpu, last_el0_ttbr0, va.wrapping_add(1))?;
        Ok(i16::from_le_bytes([b0, b1]))
    }

    fn read_u32<M: GuestRam, S: Pl011Sink>(
        &mut self,
        bus: &mut VmAppleBus<M, S>,
        cpu: &mut Cpu,
        last_el0_ttbr0: u64,
        va: u64,
    ) -> Result<u32, MemFault> {
        let b0 = self.read_u8(bus, cpu, last_el0_ttbr0, va)?;
        let b1 = self.read_u8(bus, cpu, last_el0_ttbr0, va.wrapping_add(1))?;
        let b2 = self.read_u8(bus, cpu, last_el0_ttbr0, va.wrapping_add(2))?;
        let b3 = self.read_u8(bus, cpu, last_el0_ttbr0, va.wrapping_add(3))?;
        Ok(u32::from_le_bytes([b0, b1, b2, b3]))
    }
}

fn update_wave_cols<M: GuestRam, S: Pl011Sink>(
    lcd: &mut Console<'_>,
    bus: &mut VmAppleBus<M, S>,
    cpu: &mut Cpu,
    last_el0_ttbr0: u64,
    wave: &mut ActiveWave,
    upto_col: usize,
) {
    let inner = display::W - 2;
    let target = upto_col.min(inner);
    if target <= wave.drawn_cols {
        return;
    }
    let total = wave.total_samples.max(1) as u64;
    let mut cache = El0PeekCache::new();
    for col in (wave.drawn_cols + 1)..=target {
        let s0 = (((col - 1) as u64) * total) / (inner as u64);
        let s1 = ((((col as u64) * total) / (inner as u64)).max(s0 + 1)).min(total);
        let span = (s1 - s0) as usize;
        let stride = (span / 16).max(1);
        let mut mn: i32 = 0;
        let mut mx: i32 = 0;
        let mut si = s0;
        while si < s1 {
            if let Ok(v) = cache.read_i16(bus, cpu, last_el0_ttbr0, wave.buf_va + si * 2) {
                let vi = v as i32;
                if vi < mn { mn = vi; }
                if vi > mx { mx = vi; }
            }
            si += stride as u64;
        }
        let lo = ((mn * display::WAVE_AMP) / 26000) as i8;
        let hi = ((mx * display::WAVE_AMP) / 26000) as i8;
        lcd.wave_set_col(col, lo, hi);
    }
    wave.drawn_cols = target;
    lcd.draw_wave_band();
}

fn verify_and_stream_audio<M: GuestRam, S: Pl011Sink>(
    bus: &mut VmAppleBus<M, S>,
    cpu: &mut Cpu,
    last_el0_ttbr0: u64,
    req: AudioDoorbell,
) -> Result<u32, (u32, u32)> {
    let nbytes = (req.samples as usize) * 2;
    let mut cache = El0PeekCache::new();
    let mut fnv: u32 = 0x811C_9DC5;
    for i in 0..nbytes {
        let b = cache.read_u8(bus, cpu, last_el0_ttbr0, req.va.wrapping_add(i as u64)).unwrap_or(0);
        fnv ^= b as u32;
        fnv = fnv.wrapping_mul(0x0100_0193);
    }
    if fnv != req.fnv32 {
        return Err((req.fnv32, fnv));
    }

    let mut hdr = Line::new();
    let _ = write!(
        hdr,
        "\r\n--- ESP32XNU_AUDIO_BEGIN rate=8000 samples={} fnv32=0x{:08x} ---\r\n",
        req.samples, fnv
    );
    serial_write(&hdr.buf[..hdr.len]);

    const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut raw = [0u8; 57];
    let mut out = [0u8; 78];
    let mut pos = 0usize;
    cache = El0PeekCache::new();
    while pos < nbytes {
        let chunk = (nbytes - pos).min(raw.len());
        for j in 0..chunk {
            raw[j] = cache
                .read_u8(bus, cpu, last_el0_ttbr0, req.va.wrapping_add((pos + j) as u64))
                .unwrap_or(0);
        }
        let mut o = 0usize;
        let mut i = 0usize;
        while i < chunk {
            let b0 = raw[i] as u32;
            let has1 = i + 1 < chunk;
            let has2 = i + 2 < chunk;
            let b1 = if has1 { raw[i + 1] as u32 } else { 0 };
            let b2 = if has2 { raw[i + 2] as u32 } else { 0 };
            let v = (b0 << 16) | (b1 << 8) | b2;
            out[o] = B64[((v >> 18) & 0x3F) as usize];
            out[o + 1] = B64[((v >> 12) & 0x3F) as usize];
            out[o + 2] = if has1 { B64[((v >> 6) & 0x3F) as usize] } else { b'=' };
            out[o + 3] = if has2 { B64[(v & 0x3F) as usize] } else { b'=' };
            o += 4;
            i += 3;
        }
        out[o] = b'\r';
        out[o + 1] = b'\n';
        serial_write(&out[..o + 2]);
        pos += chunk;
    }

    let mut ftr = Line::new();
    let _ = write!(ftr, "--- ESP32XNU_AUDIO_END fnv32=0x{:08x} ---\r\n", fnv);
    serial_write(&ftr.buf[..ftr.len]);
    Ok(fnv)
}

fn halt_step_error(lcd: &mut Console<'_>, step_num: u64, cpu: &Cpu, err: StepError) -> ! {
    match err {
        StepError::Memory(MemFault::ReadOnlyWrite { pa, size, val }) => {
            let mut l1 = Line::new();
            let _ = write!(l1, "ERR: FLASH RO WRITE @ {}", step_num);
            let mut l2 = Line::new();
            let _ = write!(l2, "PC=0x{:016X}", cpu.pc);
            let mut l3 = Line::new();
            let _ = write!(l3, "VA=0x{:016X}", cpu.last_mem_va);
            let mut l4 = Line::new();
            let _ = write!(l4, "PA=0x{:016X} sz={}", pa, size);
            let mut l5 = Line::new();
            let _ = write!(l5, "VAL=0x{:016X}", val);
            halt_with_lcd(lcd, &[l1.as_str(), l2.as_str(), l3.as_str(), l4.as_str(), l5.as_str()]);
        }
        StepError::Memory(MemFault::DecompressCorrupt { pa, expected, got }) => {
            let mut l1 = Line::new();
            let _ = write!(l1, "ERR: LZ4 CORRUPT @ {}", step_num);
            let mut l2 = Line::new();
            let _ = write!(l2, "PC=0x{:016X}", cpu.pc);
            let mut l3 = Line::new();
            let _ = write!(l3, "PA=0x{:016X}", pa);
            let mut l4 = Line::new();
            let _ = write!(l4, "EXP=0x{:016X}", expected);
            let mut l5 = Line::new();
            let _ = write!(l5, "GOT=0x{:016X}", got);
            halt_with_lcd(lcd, &[l1.as_str(), l2.as_str(), l3.as_str(), l4.as_str(), l5.as_str()]);
        }
        other => {
            let mut l1 = Line::new();
            let _ = write!(l1, "ERR: EXEC @ {}", step_num);
            let mut l2 = Line::new();
            let _ = write!(l2, "PC=0x{:016X}", cpu.pc);
            let mut l3 = Line::new();
            let _ = write!(l3, "VA=0x{:016X}", cpu.last_mem_va);
            let mut l4 = Line::new();
            let _ = write!(l4, "{:?}", other);
            halt_with_lcd(lcd, &[l1.as_str(), l2.as_str(), l3.as_str(), l4.as_str()]);
        }
    }
}

#[inline]
fn read_le_u32(slice: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([slice[off], slice[off + 1], slice[off + 2], slice[off + 3]])
}

#[allow(clippy::large_stack_frames)]
#[main]
fn main() -> ! {
    let peripherals = esp_hal::init(esp_hal::Config::default().with_cpu_clock(CpuClock::max()));
    let reason = reset_reason();

    // Reclaimed internal DRAM heap (64 KiB, matches verified esp32-x68k guardrail).
    esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: 65536);

    // Initialize ILI9341 LCD first so any error is visible without serial.
    let dc = Output::new(peripherals.GPIO2, Level::High, OutputConfig::default());
    let rst = Output::new(peripherals.GPIO1, Level::High, OutputConfig::default());
    let spi = Spi::new(
        peripherals.SPI2,
        SpiConfig::default()
            .with_frequency(Rate::from_mhz(LCD_MHZ))
            .with_mode(Mode::_0),
    )
    .unwrap()
    .with_sck(peripherals.GPIO41)
    .with_mosi(peripherals.GPIO42)
    .with_cs(peripherals.GPIO3)
    .with_dma(peripherals.DMA_CH0)
    .with_buffers(
        esp_hal::dma_rx_buffer!(64).unwrap(),
        dma_tx_buffer!(64).unwrap(),
    );
    let tx_buf = dma_tx_buffer!(display::BAND_BYTES).unwrap();
    let mut lcd = Console::new(spi, dc, rst, tx_buf);
    lcd.init();

    log_and_show(&mut lcd, CYAN, "=== esp32-xnu 0.7.0 (XNU 25.5.0) ===");
    let mut line = Line::new();
    let _ = write!(line, "fw={} lz4-PSRAM voice no-SD rst={:?}", env!("CARGO_PKG_VERSION"), reason);
    log_and_show(&mut lcd, WHITE, line.as_str());

    // Non-blocking USB-Serial-JTAG RX for Phase-2 interactive shell input.
    // TX remains on `esp_println::Printer::write_bytes` so unconnected hosts never stall.
    let (mut usb_rx, _usb_tx) = UsbSerialJtag::new(peripherals.USB_DEVICE).split();

    // Initialize 8 MiB Octal PSRAM (explicit 40 MHz flash & RAM clock guardrail).
    let psram = Psram::new(
        peripherals.PSRAM,
        PsramConfig {
            mode: PsramMode::OctalSpi,
            flash_frequency: FlashFreq::FlashFreq40m,
            ram_frequency: SpiRamFreq::Freq40m,
            ..Default::default()
        },
    );
    let (psram_ptr, psram_size) = psram.raw_parts();
    if psram_size == 0 {
        halt_with_lcd(&mut lcd, &["ERR: PSRAM not detected"]);
    }

    // Map `xnu_img` flash partition BEFORE writing PSRAM so DCache has no dirty lines.
    let psram_end = (psram_ptr as u32).wrapping_add(psram_size as u32);
    let flash_vaddr = (psram_end + (MMU_PAGE_SIZE - 1)) & !(MMU_PAGE_SIZE - 1);
    let num_pages_64k = ((xnu_layout::IMG_BYTES as u32) + (MMU_PAGE_SIZE - 1)) / MMU_PAGE_SIZE;
    let first_entry = (flash_vaddr - EXTMEM_ORIGIN) / MMU_PAGE_SIZE;
    if first_entry + num_pages_64k >= 511 {
        let mut e = Line::new();
        let _ = write!(e, "ERR: MMU overflow e={} n={}", first_entry, num_pages_64k);
        halt_with_lcd(&mut lcd, &[e.as_str()]);
    }

    let rc = map_flash_xip(flash_vaddr, XNU_FLASH_OFFSET, num_pages_64k);
    if rc != 0 {
        let mut e = Line::new();
        let _ = write!(e, "ERR: map_flash_xip rc={}", rc);
        halt_with_lcd(&mut lcd, &[e.as_str()]);
    }

    let flash_img: &'static [u8] = unsafe {
        core::slice::from_raw_parts(flash_vaddr as *const u8, xnu_layout::IMG_BYTES)
    };

    // Sanity-verify Flash XIP mapping at header, entry, and end-of-image boot_args (~15.1 MiB).
    let magic = read_le_u32(flash_img, xnu_layout::EXPECTED_MAGIC_OFF);
    let entry_off = (xnu_layout::KERNEL_ENTRY_PA - xnu_layout::PHYS_BASE) as usize;
    let entry_op = read_le_u32(flash_img, entry_off);
    let ba_off = (xnu_layout::BOOT_ARGS_PA - xnu_layout::PHYS_BASE) as usize;
    let ba_hdr = read_le_u32(flash_img, ba_off);

    if magic != xnu_layout::EXPECTED_MAGIC_VAL
        || entry_op != xnu_layout::EXPECTED_ENTRY_OPCODE
        || ba_hdr != xnu_layout::EXPECTED_BOOT_ARGS_HEADER
    {
        let mut l1 = Line::new();
        let _ = write!(l1, "ERR: XIP verify magic={:08X}", magic);
        let mut l2 = Line::new();
        let _ = write!(l2, "op={:08X} ba={:08X}", entry_op, ba_hdr);
        halt_with_lcd(&mut lcd, &[l1.as_str(), l2.as_str()]);
    }

    line = Line::new();
    let _ = write!(
        line,
        "XIP OK va=0x{:08X} {}pg ({}KB)",
        flash_vaddr,
        num_pages_64k,
        xnu_layout::IMG_BYTES / 1024
    );
    log_and_show(&mut lcd, GREEN, line.as_str());

    // Verify 8 MiB Octal PSRAM integrity.
    let t_ps = Instant::now();
    let bad = test_psram(psram_ptr, psram_size);
    let ps_ms = t_ps.elapsed().as_millis();
    line = Line::new();
    let _ = write!(line, "PSRAM {}KB bad={} ({}ms)", psram_size / 1024, bad, ps_ms);
    log_and_show(&mut lcd, if bad == 0 { GREEN } else { RED }, line.as_str());
    if bad != 0 {
        halt_with_lcd(&mut lcd, &["ERR: PSRAM test failed"]);
    }

    // Place Cpu and CompressedSparseRam on the reclaimed internal DRAM heap,
    // with the ~31 KiB metadata table placed directly in static `.bss`.
    let psram_pool: &'static mut [u8] = unsafe {
        core::slice::from_raw_parts_mut(psram_ptr, psram_size)
    };
    let meta_ref: &'static mut CompressedMeta = unsafe {
        &mut *core::ptr::addr_of_mut!(RAM_META)
    };
    let mut cpu = Box::new(Cpu::new());
    cpu.pc = xnu_layout::KERNEL_ENTRY_PA;
    cpu.x[0] = xnu_layout::BOOT_ARGS_PA;
    cpu.set_pstate(0x0000_03C5);

    let ram = CompressedSparseRam::new(
        xnu_layout::RAM_BASE,
        xnu_layout::RAM_SIZE,
        xnu_layout::PHYS_BASE,
        flash_img,
        xnu_layout::IMMUTABLE_RO_RANGES,
        psram_pool,
        meta_ref,
        xnu_layout::HOT_FRAMES,
    );
    let hot_cap = ram.hot_cap;
    let pool_pages = ram.pool_total_pages;
    let mut bus = Box::new(VmAppleBus::new(ram, SerialMirrorSink::new()));

    line = Line::new();
    let _ = write!(
        line,
        "MEM cpu={}B bus={}B meta={}B hot={}p pool={}p",
        core::mem::size_of::<Cpu>(),
        core::mem::size_of::<CompressedSparseRam<'static>>(),
        core::mem::size_of::<CompressedMeta>(),
        hot_cap,
        pool_pages
    );
    log_serial_only(line.as_str());

    let mut timer = VirtualTimer {
        scale_num: xnu_layout::TIMER_SCALE_NUM,
        scale_den: xnu_layout::TIMER_SCALE_DEN,
        offset: xnu_layout::TIMER_OFFSET,
    };
    let mut hvc = ZeroHvcHandler;

    log_and_show(&mut lcd, CYAN, "Booting XNU 25.5.0 -> voice test...");
    let progress_row = lcd.reserve_line(YELLOW, "0.0M/131.5M (0%) initializing...");
    let mem_row = lcd.reserve_line(YELLOW, "FRM 0+0/512p SW out=0 in=0");

    let t_wall = Instant::now();
    let mut t_seg = Instant::now();
    let mut emu_us: u64 = 0;
    let mut insns: u64 = 0;
    let mut chk_idx: usize = 0;
    let mut inj_idx: usize = 0;
    let mut fiq_count: u64 = 0;
    let mut banner_shown = false;
    let mut vm_page_shown = false;
    let mut bsd_copy_shown = false;
    let mut hello_shown = false;
    let mut last_el0_ttbr0: u64 = 0;
    let mut active_wave: Option<ActiveWave> = None;
    let mut audio_verified: u32 = 0;
    let mut last_audio_samples: u32 = 0;
    let mut last_audio_fnv32: u32 = 0;
    let target_insns: u64 = xnu_layout::FINAL_BANNER_INSNS;
    let max_insns: u64 = target_insns.saturating_add(5_000_000);

    // Phase 1: deterministic self-test (injects hello/help/uname/mem at fixed steps).
    loop {
        while inj_idx < xnu_layout::INJECT_EVENTS.len()
            && xnu_layout::INJECT_EVENTS[inj_idx].0 == insns
        {
            bus.uart.push_rx_bytes(xnu_layout::INJECT_EVENTS[inj_idx].1);
            inj_idx += 1;
        }
        if (cpu.el == 0 || (cpu.sys.daif & 0x40) == 0) && (cpu.sys.cntv_ctl_el0 & 3) == 1 {
            let fiq = bus.fiq_pending(&cpu.sys, timer.peek_cntvct(cpu.insns));
            if cpu.maybe_take_fiq(fiq) {
                fiq_count += 1;
            }
        }
        if let Err(err) = cpu.step(&mut *bus, &mut timer, &mut hvc) {
            halt_step_error(&mut lcd, insns + 1, &cpu, err);
        }

        insns += 1;

        if cpu.el == 0 && cpu.sys.ttbr0_el1 != 0 {
            last_el0_ttbr0 = cpu.sys.ttbr0_el1;
        }
        if let Some(st) = bus.uart.take_pending_audio_start() {
            emu_us += t_seg.elapsed().as_micros();
            lcd.wave_reset(CYAN);
            active_wave = Some(ActiveWave {
                buf_va: st.buf_va,
                len_va: st.len_va,
                total_samples: st.total_samples,
                drawn_cols: 0,
            });
            t_seg = Instant::now();
        }
        if insns % 20_000 == 0 {
            if let Some(w) = active_wave.as_mut() {
                emu_us += t_seg.elapsed().as_micros();
                let mut cache = El0PeekCache::new();
                let cur_len = cache
                    .read_u32(&mut *bus, &mut cpu, last_el0_ttbr0, w.len_va)
                    .unwrap_or(0)
                    .min(w.total_samples);
                let target_col = (((cur_len as u64) * ((display::W - 2) as u64))
                    / (w.total_samples.max(1) as u64)) as usize;
                if target_col >= w.drawn_cols + 4 {
                    update_wave_cols(&mut lcd, &mut *bus, &mut cpu, last_el0_ttbr0, w, target_col);
                }
                t_seg = Instant::now();
            }
        }
        if let Some(req) = bus.uart.take_pending_audio() {
            emu_us += t_seg.elapsed().as_micros();
            if let Some(mut w) = active_wave.take() {
                update_wave_cols(&mut lcd, &mut *bus, &mut cpu, last_el0_ttbr0, &mut w, display::W - 2);
                lcd.wave_finish(GREEN);
            }
            match verify_and_stream_audio(&mut *bus, &mut cpu, last_el0_ttbr0, req) {
                Ok(fnv) => {
                    audio_verified += 1;
                    last_audio_samples = req.samples;
                    last_audio_fnv32 = fnv;
                    let mut al = Line::new();
                    let _ = write!(al, "AUDIO #{} OK n={} fnv=0x{:08X}", audio_verified, req.samples, fnv);
                    log_serial_only(al.as_str());
                }
                Err((exp, got)) => {
                    let mut l1 = Line::new();
                    let _ = write!(l1, "ERR: AUDIO FNV32 @ {}", insns);
                    let mut l2 = Line::new();
                    let _ = write!(l2, "EXP=0x{:08X}", exp);
                    let mut l3 = Line::new();
                    let _ = write!(l3, "GOT=0x{:08X}", got);
                    halt_with_lcd(&mut lcd, &[l1.as_str(), l2.as_str(), l3.as_str()]);
                }
            }
            t_seg = Instant::now();
        }

        if !banner_shown && bus.uart.banner_seen {
            emu_us += t_seg.elapsed().as_micros();
            banner_shown = true;
            if let Some(banner) = bus.uart.banner_str() {
                lcd.print_wrapped(GREEN, banner);
            }
            t_seg = Instant::now();
        }
        if !vm_page_shown && bus.uart.vm_page_seen {
            emu_us += t_seg.elapsed().as_micros();
            vm_page_shown = true;
            if let Some(vm_page) = bus.uart.vm_page_str() {
                lcd.print_wrapped(GREEN, vm_page);
            }
            t_seg = Instant::now();
        }
        if !bsd_copy_shown && bus.uart.bsd_copy_seen {
            emu_us += t_seg.elapsed().as_micros();
            bsd_copy_shown = true;
            if let Some(bsd_copy) = bus.uart.bsd_copy_str() {
                lcd.print_wrapped(GREEN, bsd_copy);
            }
            t_seg = Instant::now();
        }
        if !hello_shown && bus.uart.hello_seen {
            emu_us += t_seg.elapsed().as_micros();
            hello_shown = true;
            if let Some(hello) = bus.uart.hello_str() {
                lcd.print_wrapped(GREEN, hello);
            }
            t_seg = Instant::now();
        }

        if insns % 500_000 == 0 {
            emu_us += t_seg.elapsed().as_micros();
            let ips = (insns * 1_000_000) / emu_us.max(1);
            let pct = ((insns * 100) / target_insns.max(1)).min(99);
            let el_s = t_wall.elapsed().as_millis() / 1000;
            let comp_pages = (bus.ram.live_comp_bytes + 16383) / 16384;
            line = Line::new();
            let _ = write!(
                line,
                "{}.{}M/{}.{}M ({}%) {}k/s {}s",
                insns / 1_000_000,
                (insns % 1_000_000) / 100_000,
                target_insns / 1_000_000,
                (target_insns % 1_000_000) / 100_000,
                pct,
                ips / 1000,
                el_s
            );
            lcd.set_line(progress_row, YELLOW, line.as_str());
            line = Line::new();
            let _ = write!(
                line,
                "FRM {}+{}/{}p SW out={} in={}",
                bus.ram.hot_used,
                comp_pages,
                bus.ram.pool_total_pages,
                bus.ram.evictions_total,
                bus.ram.reloads_total
            );
            lcd.set_line(mem_row, YELLOW, line.as_str());
            t_seg = Instant::now();
        }

        if insns % xnu_layout::CHECKPOINT_INTERVAL == 0 {
            emu_us += t_seg.elapsed().as_micros();
            let chk = cpu.reg_checksum();
            if chk_idx < xnu_layout::CHECKPOINTS.len() {
                let (exp_step, exp_pc, exp_chk) = xnu_layout::CHECKPOINTS[chk_idx];
                if insns != exp_step || cpu.pc != exp_pc || chk != exp_chk {
                    let mut l1 = Line::new();
                    let _ = write!(l1, "ERR: CHK MISMATCH @ {}", insns);
                    let mut l2 = Line::new();
                    let _ = write!(l2, "PC =0x{:016X}", cpu.pc);
                    let mut l3 = Line::new();
                    let _ = write!(l3, "EPC=0x{:016X}", exp_pc);
                    let mut l4 = Line::new();
                    let _ = write!(l4, "CHK=0x{:016X}", chk);
                    let mut l5 = Line::new();
                    let _ = write!(l5, "EXP=0x{:016X}", exp_chk);
                    halt_with_lcd(&mut lcd, &[l1.as_str(), l2.as_str(), l3.as_str(), l4.as_str(), l5.as_str()]);
                }
                chk_idx += 1;
            }
            let ips = (insns * 1_000_000) / emu_us.max(1);
            let comp_pages = (bus.ram.live_comp_bytes + 16383) / 16384;
            line = Line::new();
            let _ = write!(
                line,
                "CHK {}M OK pc=0x{:016X} chk=0x{:016X} {} ips fiq={} p={}+{} out={} in={}",
                insns / 1_000_000,
                cpu.pc,
                chk,
                ips,
                fiq_count,
                bus.ram.hot_used,
                comp_pages,
                bus.ram.evictions_total,
                bus.ram.reloads_total
            );
            log_serial_only(line.as_str());
            t_seg = Instant::now();
        }

        if bus.uart.prompt_count >= xnu_layout::FINAL_PROMPT_COUNT {
            emu_us += t_seg.elapsed().as_micros();
            let wall_us = t_wall.elapsed().as_micros();
            let final_chk = cpu.reg_checksum();
            serial_write(b"\r\n");
            log_append_raw(b"\r\n");

            if !bus.uart.hello_seen
                || insns != xnu_layout::FINAL_BANNER_INSNS
                || cpu.pc != xnu_layout::FINAL_BANNER_PC
                || final_chk != xnu_layout::FINAL_BANNER_CHK
                || chk_idx != xnu_layout::CHECKPOINTS.len()
                || audio_verified != xnu_layout::EXPECTED_AUDIO_EVENTS
                || last_audio_samples != xnu_layout::EXPECTED_AUDIO_SAMPLES
                || last_audio_fnv32 != xnu_layout::EXPECTED_AUDIO_FNV32
            {
                let mut l1 = Line::new();
                let _ = write!(l1, "ERR: FINAL MISMATCH n={}", insns);
                let mut l2 = Line::new();
                let _ = write!(l2, "PC=0x{:016X}", cpu.pc);
                let mut l3 = Line::new();
                let _ = write!(l3, "CHK=0x{:016X}", final_chk);
                let mut l4 = Line::new();
                let _ = write!(l4, "AUD={}/0x{:08X}", audio_verified, last_audio_fnv32);
                halt_with_lcd(&mut lcd, &[l1.as_str(), l2.as_str(), l3.as_str(), l4.as_str()]);
            }

            let ips_emu = (insns * 1_000_000) / emu_us.max(1);
            let ips_wall = (insns * 1_000_000) / wall_us.max(1);
            let comp_pages = (bus.ram.live_comp_bytes + 16383) / 16384;
            let pk_comp_pages = (bus.ram.peak_comp_bytes + 16383) / 16384;
            let banner = bus.uart.banner_str().unwrap_or("(none)");
            let vm_page = bus.uart.vm_page_str().unwrap_or("(none)");
            let bsd_copy = bus.uart.bsd_copy_str().unwrap_or("(none)");
            let hello = bus.uart.hello_str().unwrap_or("(none)");

            line = Line::new();
            let _ = write!(
                line,
                "DONE 100% {}.{}M insns fiq={}",
                insns / 1_000_000,
                (insns % 1_000_000) / 100_000,
                fiq_count
            );
            lcd.set_line(progress_row, GREEN, line.as_str());

            line = Line::new();
            let _ = write!(
                line,
                "FRM {}+{}/{}p SW out={} in={}",
                bus.ram.hot_used,
                comp_pages,
                bus.ram.pool_total_pages,
                bus.ram.evictions_total,
                bus.ram.reloads_total
            );
            lcd.set_line(mem_row, GREEN, line.as_str());

            log_serial_only(banner);
            log_serial_only(vm_page);
            log_serial_only(bsd_copy);
            log_serial_only(hello);

            line = Line::new();
            let _ = write!(
                line,
                "INSNS={} (PC match) CHK={}/{} OK",
                insns,
                chk_idx,
                xnu_layout::CHECKPOINTS.len()
            );
            log_and_show(&mut lcd, GREEN, line.as_str());

            line = Line::new();
            let _ = write!(
                line,
                "FINAL pc=0x{:016X} chk=0x{:016X} prompts={} rx={}",
                cpu.pc, final_chk, bus.uart.prompt_count, bus.uart.rx_popped
            );
            log_serial_only(line.as_str());

            line = Line::new();
            let _ = write!(line, "EMU={}ms ({} insns/s)", emu_us / 1000, ips_emu);
            log_and_show(&mut lcd, CYAN, line.as_str());

            line = Line::new();
            let _ = write!(line, "WALL={}ms ({} insns/s)", wall_us / 1000, ips_wall);
            log_and_show(&mut lcd, CYAN, line.as_str());

            line = Line::new();
            let _ = write!(
                line,
                "MEM pk={}/{}p h={} c={}p ({}KB)",
                bus.ram.peak_total_pages,
                bus.ram.pool_total_pages,
                bus.ram.hot_used,
                pk_comp_pages,
                bus.ram.peak_comp_bytes / 1024
            );
            log_and_show(&mut lcd, WHITE, line.as_str());

            line = Line::new();
            let _ = write!(
                line,
                "SW out={}(z{} f{}) in={} ok={} RO=0",
                bus.ram.evictions_total,
                bus.ram.evict_zero,
                bus.ram.evict_flash,
                bus.ram.reloads_total,
                bus.ram.verify_ok
            );
            lcd.print_line(WHITE, line.as_str());
            line = Line::new();
            let _ = write!(
                line,
                "SW evict={} (z={} fl={} cmp={} raw={}) reload={} (z={} fl={} dec={} raw={}) compact={} verify_ok={} cow={} z={}",
                bus.ram.evictions_total,
                bus.ram.evict_zero,
                bus.ram.evict_flash,
                bus.ram.evict_comp,
                bus.ram.evict_raw,
                bus.ram.reloads_total,
                bus.ram.reload_zero,
                bus.ram.reload_flash,
                bus.ram.reload_decomp,
                bus.ram.reload_raw,
                bus.ram.compactions,
                bus.ram.verify_ok,
                bus.ram.cow_copies,
                bus.ram.zero_allocs
            );
            log_serial_only(line.as_str());

            line = Line::new();
            let _ = write!(
                line,
                "IO r={} w={} tx={}B cmp={}",
                bus.io_reads, bus.io_writes, bus.uart.tx_bytes, bus.ram.compactions
            );
            log_and_show(&mut lcd, WHITE, line.as_str());

            log_and_show(&mut lcd, GREEN, "PASS -> INTERACTIVE");
            break;
        }

        if insns >= max_insns {
            let mut l1 = Line::new();
            let _ = write!(l1, "ERR: TIMEOUT @ {} insns", insns);
            let mut l2 = Line::new();
            let _ = write!(l2, "PC=0x{:016X}", cpu.pc);
            halt_with_lcd(&mut lcd, &[l1.as_str(), l2.as_str()]);
        }
    }

    // Emit one complete Phase-1 capture bundle (serial log + lossless LCD dump).
    dump_boot_log();
    lcd.dump_rle_serial(serial_write);

    // Phase 2: live interactive shell (USB-Serial-JTAG RX -> PL011 RX; PL011 TX -> serial + LCD).
    serial_write(b"\r\n--- INTERACTIVE READY (type: hello, help, uname, mem, say <romaji>) ---\r\n> ");
    lcd.print_line(CYAN, "INTERACTIVE READY");
    lcd.put_bytes(GREEN, b"> ");

    bus.sink.log_to_boot = false;
    bus.sink.capture_lcd = true;

    let mut rx_tmp = [0u8; 64];
    let mut lcd_tmp = [0u8; LCD_RING_CAP];
    // Flush any stray bytes received during the Phase-1 self-test.
    while usb_rx.drain_rx_fifo(&mut rx_tmp) > 0 {}

    let delay = Delay::new();
    let mut live_steps: u64 = 0;

    loop {
        if (live_steps & 0x3FF) == 0 {
            let rx_n = usb_rx.drain_rx_fifo(&mut rx_tmp);
            if rx_n > 0 {
                bus.uart.push_rx_bytes(&rx_tmp[..rx_n]);
            }
            let lcd_n = bus.sink.drain_lcd(&mut lcd_tmp);
            if lcd_n > 0 {
                lcd.put_bytes(GREEN, &lcd_tmp[..lcd_n]);
            }
        }

        // Phase-2 idle fast-forward: pause briefly (1 ms polling) and advance virtual timer
        // directly to the next `serial_keyboard_poll` deadline when XNU enters `machine_idle`.
        if cpu.el == 1
            && cpu.pc == MACHINE_IDLE_PC
            && (cpu.sys.cntv_ctl_el0 & 3) == 1
        {
            let now = timer.peek_cntvct(cpu.insns);
            if !cpu.sys.vtimer_istatus(now)
                && cpu.sys.cntv_cval_el0 > now
                && cpu.sys.cntv_cval_el0 - now <= 2_000_000
            {
                let rx_n = usb_rx.drain_rx_fifo(&mut rx_tmp);
                if rx_n > 0 {
                    bus.uart.push_rx_bytes(&rx_tmp[..rx_n]);
                }
                let lcd_n = bus.sink.drain_lcd(&mut lcd_tmp);
                if lcd_n > 0 {
                    lcd.put_bytes(GREEN, &lcd_tmp[..lcd_n]);
                }
                if bus.uart.rx_empty() {
                    let wait_start = Instant::now();
                    while wait_start.elapsed().as_millis() < 16 {
                        delay.delay_millis(1);
                        let n = usb_rx.drain_rx_fifo(&mut rx_tmp);
                        if n > 0 {
                            bus.uart.push_rx_bytes(&rx_tmp[..n]);
                            break;
                        }
                    }
                }
                timer.advance_to(cpu.sys.cntv_cval_el0, cpu.insns);
            }
        }

        if (cpu.el == 0 || (cpu.sys.daif & 0x40) == 0) && (cpu.sys.cntv_ctl_el0 & 3) == 1 {
            let fiq = bus.fiq_pending(&cpu.sys, timer.peek_cntvct(cpu.insns));
            if cpu.maybe_take_fiq(fiq) {
                fiq_count += 1;
            }
        }
        if let Err(err) = cpu.step(&mut *bus, &mut timer, &mut hvc) {
            halt_step_error(&mut lcd, insns + 1, &cpu, err);
        }
        insns += 1;
        live_steps += 1;

        if cpu.el == 0 && cpu.sys.ttbr0_el1 != 0 {
            last_el0_ttbr0 = cpu.sys.ttbr0_el1;
        }
        if let Some(st) = bus.uart.take_pending_audio_start() {
            // Flush all pending reply text onto the LCD BEFORE speech synthesis begins.
            let lcd_n = bus.sink.drain_lcd(&mut lcd_tmp);
            if lcd_n > 0 {
                lcd.put_bytes(GREEN, &lcd_tmp[..lcd_n]);
            }
            lcd.wave_reset(CYAN);
            active_wave = Some(ActiveWave {
                buf_va: st.buf_va,
                len_va: st.len_va,
                total_samples: st.total_samples,
                drawn_cols: 0,
            });
        }
        if (live_steps & 0x4FFF) == 0 {
            if let Some(w) = active_wave.as_mut() {
                let mut cache = El0PeekCache::new();
                let cur_len = cache
                    .read_u32(&mut *bus, &mut cpu, last_el0_ttbr0, w.len_va)
                    .unwrap_or(0)
                    .min(w.total_samples);
                let target_col = (((cur_len as u64) * ((display::W - 2) as u64))
                    / (w.total_samples.max(1) as u64)) as usize;
                if target_col >= w.drawn_cols + 4 {
                    update_wave_cols(&mut lcd, &mut *bus, &mut cpu, last_el0_ttbr0, w, target_col);
                }
            }
        }
        if let Some(req) = bus.uart.take_pending_audio() {
            let lcd_n = bus.sink.drain_lcd(&mut lcd_tmp);
            if lcd_n > 0 {
                lcd.put_bytes(GREEN, &lcd_tmp[..lcd_n]);
            }
            if let Some(mut w) = active_wave.take() {
                update_wave_cols(&mut lcd, &mut *bus, &mut cpu, last_el0_ttbr0, &mut w, display::W - 2);
                lcd.wave_finish(GREEN);
            }
            if let Err((exp, got)) = verify_and_stream_audio(&mut *bus, &mut cpu, last_el0_ttbr0, req) {
                let mut e = Line::new();
                let _ = write!(e, "ERR: AUDIO FNV32 exp=0x{:08X} got=0x{:08X}", exp, got);
                log_and_show(&mut lcd, RED, e.as_str());
            }
        }
    }
}
