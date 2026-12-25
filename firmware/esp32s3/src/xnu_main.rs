//! ESP32-S3 (N16R8) XNU Target B (xnu-12377.121.6, VMAPPLE) boot firmware.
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
//! - Every 5,000,000 instructions, a full-register FNV-1a checksum (`PC`, `SP`,
//!   `PSTATE`, `X0..X30`, `V0..V31`) is compared against PC golden values.
//! - After reaching `hello from haruka_apps`, repeats the delimited serial log and
//!   a lossless Base64 PAL8_RLE1 dump of the exact 320x240 LCD pixels every 10 s.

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
use esp_println::Printer;

use aarch64_core::{Cpu, MemFault, StepError, TimerSource, VirtualTimer, ZeroHvcHandler};
use vmapple_machine::pl011::Pl011Sink;
use vmapple_machine::{CompressedMeta, CompressedSparseRam, VmAppleBus};

static mut RAM_META: CompressedMeta = CompressedMeta::zeroed();

esp_bootloader_esp_idf::esp_app_desc!();

const LCD_MHZ: u32 = 20;
const XNU_FLASH_OFFSET: u32 = 0x0011_0000;
const EXTMEM_ORIGIN: u32 = 0x3C00_0000;
const MMU_PAGE_SIZE: u32 = 0x0001_0000; // 64 KiB
const MMU_ACCESS_FLASH: u32 = 0;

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

struct SerialMirrorSink;

impl Pl011Sink for SerialMirrorSink {
    #[inline]
    fn write_byte(&mut self, b: u8) {
        // Mirror live kernel UART bytes to USB serial (avoid duplicating CR in line buffer).
        serial_write(&[b]);
        log_append_raw(&[b]);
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

    log_and_show(&mut lcd, CYAN, "=== esp32-xnu 0.5.0 (XNU 25.5.0) ===");
    let mut line = Line::new();
    let _ = write!(line, "fw={} lz4-PSRAM no-SD rst={:?}", env!("CARGO_PKG_VERSION"), reason);
    log_and_show(&mut lcd, WHITE, line.as_str());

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
    let mut bus = Box::new(VmAppleBus::new(ram, SerialMirrorSink));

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

    log_and_show(&mut lcd, CYAN, "Booting XNU 25.5.0 -> hello...");
    let progress_row = lcd.reserve_line(YELLOW, "0.0M/128.1M (0%) initializing...");
    let mem_row = lcd.reserve_line(YELLOW, "FRM 0+0/512p SW out=0 in=0");

    let t_wall = Instant::now();
    let mut t_seg = Instant::now();
    let mut emu_us: u64 = 0;
    let mut insns: u64 = 0;
    let mut chk_idx: usize = 0;
    let mut fiq_count: u64 = 0;
    let mut banner_shown = false;
    let mut vm_page_shown = false;
    let mut bsd_copy_shown = false;
    let target_insns: u64 = xnu_layout::FINAL_BANNER_INSNS;
    let max_insns: u64 = target_insns.saturating_add(5_000_000);

    loop {
        if (cpu.el == 0 || (cpu.sys.daif & 0x40) == 0) && (cpu.sys.cntv_ctl_el0 & 3) == 1 {
            let fiq = bus.fiq_pending(&cpu.sys, timer.peek_cntvct(cpu.insns));
            if cpu.maybe_take_fiq(fiq) {
                fiq_count += 1;
            }
        }
        if let Err(err) = cpu.step(&mut *bus, &mut timer, &mut hvc) {
            let step_num = insns + 1;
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
                    halt_with_lcd(&mut lcd, &[l1.as_str(), l2.as_str(), l3.as_str(), l4.as_str(), l5.as_str()]);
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
                    halt_with_lcd(&mut lcd, &[l1.as_str(), l2.as_str(), l3.as_str(), l4.as_str(), l5.as_str()]);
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
                    halt_with_lcd(&mut lcd, &[l1.as_str(), l2.as_str(), l3.as_str(), l4.as_str()]);
                }
            }
        }

        insns += 1;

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

        if bus.uart.hello_seen {
            emu_us += t_seg.elapsed().as_micros();
            let wall_us = t_wall.elapsed().as_micros();
            let final_chk = cpu.reg_checksum();
            serial_write(b"\r\n");
            log_append_raw(b"\r\n");

            if insns != xnu_layout::FINAL_BANNER_INSNS
                || cpu.pc != xnu_layout::FINAL_BANNER_PC
                || final_chk != xnu_layout::FINAL_BANNER_CHK
                || chk_idx != xnu_layout::CHECKPOINTS.len()
            {
                let mut l1 = Line::new();
                let _ = write!(l1, "ERR: FINAL MISMATCH n={}", insns);
                let mut l2 = Line::new();
                let _ = write!(l2, "PC=0x{:016X}", cpu.pc);
                let mut l3 = Line::new();
                let _ = write!(l3, "CHK=0x{:016X}", final_chk);
                let mut l4 = Line::new();
                let _ = write!(l4, "EXP=0x{:016X}", xnu_layout::FINAL_BANNER_CHK);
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
            log_and_show_wrapped(&mut lcd, GREEN, hello);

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
            let _ = write!(line, "FINAL pc=0x{:016X} chk=0x{:016X}", cpu.pc, final_chk);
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

            // Detailed swap/verify stats on serial, compact summary on LCD.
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

            log_and_show(&mut lcd, GREEN, "PASS (power-cycle 3x to confirm)");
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

    let delay = Delay::new();
    loop {
        dump_boot_log();
        lcd.dump_rle_serial(serial_write);
        delay.delay_millis(10_000);
    }
}
