//! PC host lockstep verifier (against QEMU) and standalone XNU VMAPPLE runner.
//!
//! Copyright (c) 2026 haruka_apps. MIT License.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use aarch64_core::{Cpu, MemFault, StepError, TimerSource, VirtualTimer, ZeroHvcHandler};
use aarch64_core::mmu::{walk_s1, AccessType};
use vmapple_machine::lz4;
use vmapple_machine::pl011::{self, Pl011Sink};
use vmapple_machine::{CompressedMeta, CompressedSparseRam, GuestRam, SparseBootRam, VmAppleBus};

const TRACE_REC_SIZE: usize = 272;
const ANALYZE_HOT_CAPS: &[usize] = &[256, 320, 352, 384, 400, 416, 448, 512];
const AN_PAGE_SIZE: usize = 16384;
const AN_MAX_PAGES: usize = 4096;
const AN_NONE: u16 = u16::MAX;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SimPageState {
    Unalloc,
    Hot,
    EvictedZero,
    EvictedFlash,
    EvictedComp(u16),
}

struct LruSim {
    hot_cap: usize,
    state: Vec<SimPageState>,
    prev: Vec<u16>,
    next: Vec<u16>,
    head: u16,
    tail: u16,
    hot_used: usize,
    live_comp_bytes: usize,
    comp_count: usize,
    peak_comp_bytes: usize,
    peak_comp_count: usize,
    peak_total_pages: usize,
    evict_zero: u64,
    evict_flash: u64,
    evict_comp: u64,
    evict_raw: u64,
    evict_comp_bytes: u64,
    reload_zero: u64,
    reload_flash: u64,
    reload_decomp: u64,
    reload_raw: u64,
    reload_decomp_bytes: u64,
    zero_reads_bypassed: u64,
    flash_reads_bypassed: u64,
}

impl LruSim {
    fn new(hot_cap: usize, num_pages: usize) -> Self {
        Self {
            hot_cap,
            state: vec![SimPageState::Unalloc; num_pages],
            prev: vec![AN_NONE; num_pages],
            next: vec![AN_NONE; num_pages],
            head: AN_NONE,
            tail: AN_NONE,
            hot_used: 0,
            live_comp_bytes: 0,
            comp_count: 0,
            peak_comp_bytes: 0,
            peak_comp_count: 0,
            peak_total_pages: 0,
            evict_zero: 0,
            evict_flash: 0,
            evict_comp: 0,
            evict_raw: 0,
            evict_comp_bytes: 0,
            reload_zero: 0,
            reload_flash: 0,
            reload_decomp: 0,
            reload_raw: 0,
            reload_decomp_bytes: 0,
            zero_reads_bypassed: 0,
            flash_reads_bypassed: 0,
        }
    }

    #[inline]
    fn remove_from_lru(&mut self, p: u16) {
        let i = p as usize;
        let pr = self.prev[i];
        let nx = self.next[i];
        if pr != AN_NONE {
            self.next[pr as usize] = nx;
        } else {
            self.head = nx;
        }
        if nx != AN_NONE {
            self.prev[nx as usize] = pr;
        } else {
            self.tail = pr;
        }
        self.prev[i] = AN_NONE;
        self.next[i] = AN_NONE;
    }

    #[inline]
    fn push_front(&mut self, p: u16) {
        let i = p as usize;
        self.prev[i] = AN_NONE;
        self.next[i] = self.head;
        if self.head != AN_NONE {
            self.prev[self.head as usize] = p;
        } else {
            self.tail = p;
        }
        self.head = p;
    }

    #[inline]
    fn update_peaks(&mut self) {
        let comp_pages = self.live_comp_bytes.div_ceil(AN_PAGE_SIZE);
        let tot = self.hot_used + comp_pages;
        if tot > self.peak_total_pages {
            self.peak_total_pages = tot;
        }
        if self.live_comp_bytes > self.peak_comp_bytes {
            self.peak_comp_bytes = self.live_comp_bytes;
        }
        if self.comp_count > self.peak_comp_count {
            self.peak_comp_count = self.comp_count;
        }
    }

    #[inline]
    fn ensure_room(
        &mut self,
        data: &[u8],
        ram_base: u64,
        phys_base: u64,
        flash_img: &[u8],
        lz4_hash: &mut [u16; lz4::HASH_LEN],
        lz4_scratch: &mut [u8; AN_PAGE_SIZE],
    ) {
        if self.hot_used < self.hot_cap {
            return;
        }
        let victim = self.tail;
        debug_assert_ne!(victim, AN_NONE);
        self.remove_from_lru(victim);
        self.hot_used -= 1;

        let vi = victim as usize;
        let off = vi * AN_PAGE_SIZE;
        let page = &data[off..off + AN_PAGE_SIZE];
        if lz4::is_all_zero(page) {
            self.state[vi] = SimPageState::EvictedZero;
            self.evict_zero += 1;
        } else if page_matches_flash(page, ram_base, vi, phys_base, flash_img) {
            self.state[vi] = SimPageState::EvictedFlash;
            self.evict_flash += 1;
        } else {
            let stored = match lz4::compress_block(page, lz4_scratch, lz4_hash) {
                Some(n) if n < AN_PAGE_SIZE => {
                    self.evict_comp += 1;
                    n
                }
                _ => {
                    self.evict_raw += 1;
                    AN_PAGE_SIZE
                }
            };
            self.state[vi] = SimPageState::EvictedComp(stored as u16);
            self.live_comp_bytes += stored;
            self.comp_count += 1;
            self.evict_comp_bytes += stored as u64;
        }
    }

    #[inline]
    fn access(
        &mut self,
        page_idx: usize,
        is_write: bool,
        data: &[u8],
        ram_base: u64,
        phys_base: u64,
        flash_img: &[u8],
        lz4_hash: &mut [u16; lz4::HASH_LEN],
        lz4_scratch: &mut [u8; AN_PAGE_SIZE],
    ) {
        match self.state[page_idx] {
            SimPageState::Unalloc => {
                if !is_write {
                    return;
                }
                self.ensure_room(data, ram_base, phys_base, flash_img, lz4_hash, lz4_scratch);
                self.state[page_idx] = SimPageState::Hot;
                self.hot_used += 1;
                self.push_front(page_idx as u16);
                self.update_peaks();
            }
            SimPageState::Hot => {
                let p = page_idx as u16;
                if self.head != p {
                    self.remove_from_lru(p);
                    self.push_front(p);
                }
            }
            SimPageState::EvictedZero => {
                if !is_write {
                    self.zero_reads_bypassed += 1;
                    return;
                }
                self.ensure_room(data, ram_base, phys_base, flash_img, lz4_hash, lz4_scratch);
                self.state[page_idx] = SimPageState::Hot;
                self.hot_used += 1;
                self.push_front(page_idx as u16);
                self.reload_zero += 1;
                self.update_peaks();
            }
            SimPageState::EvictedFlash => {
                if !is_write {
                    self.flash_reads_bypassed += 1;
                    return;
                }
                self.ensure_room(data, ram_base, phys_base, flash_img, lz4_hash, lz4_scratch);
                self.state[page_idx] = SimPageState::Hot;
                self.hot_used += 1;
                self.push_front(page_idx as u16);
                self.reload_flash += 1;
                self.update_peaks();
            }
            SimPageState::EvictedComp(stored_u16) => {
                let stored = stored_u16 as usize;
                self.live_comp_bytes -= stored;
                self.comp_count -= 1;
                self.ensure_room(data, ram_base, phys_base, flash_img, lz4_hash, lz4_scratch);
                self.state[page_idx] = SimPageState::Hot;
                self.hot_used += 1;
                self.push_front(page_idx as u16);
                if stored == AN_PAGE_SIZE {
                    self.reload_raw += 1;
                } else {
                    self.reload_decomp += 1;
                }
                self.reload_decomp_bytes += stored as u64;
                self.update_peaks();
            }
        }
    }
}

#[inline]
fn page_matches_flash(page: &[u8], ram_base: u64, page_idx: usize, phys_base: u64, flash_img: &[u8]) -> bool {
    let page_pa_s = ram_base + (page_idx as u64) * (AN_PAGE_SIZE as u64);
    let page_pa_e = page_pa_s + (AN_PAGE_SIZE as u64);
    let img_s = phys_base;
    let img_e = phys_base + (flash_img.len() as u64);
    if page_pa_s >= img_e || page_pa_e <= img_s {
        return false;
    }
    let copy_s = page_pa_s.max(img_s);
    let copy_e = page_pa_e.min(img_e);
    let p_s = (copy_s - page_pa_s) as usize;
    let p_e = (copy_e - page_pa_s) as usize;
    let f_s = (copy_s - img_s) as usize;
    let f_e = (copy_e - img_s) as usize;
    if page[p_s..p_e] != flash_img[f_s..f_e] {
        return false;
    }
    if p_s > 0 && !lz4::is_all_zero(&page[..p_s]) {
        return false;
    }
    if p_e < AN_PAGE_SIZE && !lz4::is_all_zero(&page[p_e..]) {
        return false;
    }
    true
}

fn page_diff_bytes_vs_flash(page: &[u8], ram_base: u64, page_idx: usize, phys_base: u64, flash_img: &[u8]) -> usize {
    let page_pa_s = ram_base + (page_idx as u64) * (AN_PAGE_SIZE as u64);
    let img_s = phys_base;
    let img_e = phys_base + (flash_img.len() as u64);
    let mut diffs = 0usize;
    for i in 0..AN_PAGE_SIZE {
        let pa = page_pa_s + i as u64;
        let orig = if pa >= img_s && pa < img_e {
            flash_img[(pa - img_s) as usize]
        } else {
            0
        };
        if page[i] != orig {
            diffs += 1;
        }
    }
    diffs
}

struct AnalyzeRam {
    base: u64,
    phys_base: u64,
    data: Vec<u8>,
    flash_img: Vec<u8>,
    allocated: Vec<bool>,
    first_pc: Vec<u64>,
    first_lr: Vec<u64>,
    first_step: Vec<u64>,
    first_el: Vec<u8>,
    cur_pc: u64,
    cur_lr: u64,
    cur_step: u64,
    cur_el: u8,
    sims: Vec<LruSim>,
    lz4_hash: Box<[u16; lz4::HASH_LEN]>,
    lz4_scratch: Box<[u8; AN_PAGE_SIZE]>,
}

impl AnalyzeRam {
    fn new(base: u64, ram_size: usize, phys_base: u64, flash_img: Vec<u8>) -> Self {
        let num_pages = ram_size.div_ceil(AN_PAGE_SIZE);
        assert!(num_pages <= AN_MAX_PAGES);
        let mut data = vec![0u8; ram_size];
        let off = (phys_base - base) as usize;
        data[off..off + flash_img.len()].copy_from_slice(&flash_img);
        let sims = ANALYZE_HOT_CAPS.iter().map(|&c| LruSim::new(c, num_pages)).collect();
        Self {
            base,
            phys_base,
            data,
            flash_img,
            allocated: vec![false; num_pages],
            first_pc: vec![0; num_pages],
            first_lr: vec![0; num_pages],
            first_step: vec![0; num_pages],
            first_el: vec![0; num_pages],
            cur_pc: 0,
            cur_lr: 0,
            cur_step: 0,
            cur_el: 1,
            sims,
            lz4_hash: Box::new([0u16; lz4::HASH_LEN]),
            lz4_scratch: Box::new([0u8; AN_PAGE_SIZE]),
        }
    }

    #[inline]
    fn idx(&self, pa: u64, len: usize) -> Result<usize, MemFault> {
        if pa < self.base {
            return Err(MemFault::BusError { pa });
        }
        let off = (pa - self.base) as usize;
        if off + len > self.data.len() {
            return Err(MemFault::BusError { pa });
        }
        Ok(off)
    }

    #[inline]
    fn touch(&mut self, off: usize, len: usize, is_write: bool) {
        let p0 = off / AN_PAGE_SIZE;
        let p1 = (off + len - 1) / AN_PAGE_SIZE;
        for p in p0..=p1 {
            if is_write && !self.allocated[p] {
                self.allocated[p] = true;
                self.first_pc[p] = self.cur_pc;
                self.first_lr[p] = self.cur_lr;
                self.first_step[p] = self.cur_step;
                self.first_el[p] = self.cur_el;
            }
            if !self.allocated[p] {
                continue;
            }
            let pp = p as u16;
            // Fast path: already LRU head in every sim.
            if self.sims.iter().all(|s| s.head == pp) {
                continue;
            }
            for sim in &mut self.sims {
                sim.access(
                    p,
                    is_write,
                    &self.data,
                    self.base,
                    self.phys_base,
                    &self.flash_img,
                    &mut self.lz4_hash,
                    &mut self.lz4_scratch,
                );
            }
        }
    }
}

impl GuestRam for AnalyzeRam {
    #[inline]
    fn read_u8(&mut self, pa: u64) -> Result<u8, MemFault> {
        let o = self.idx(pa, 1)?;
        self.touch(o, 1, false);
        Ok(self.data[o])
    }
    #[inline]
    fn read_u16(&mut self, pa: u64) -> Result<u16, MemFault> {
        let o = self.idx(pa, 2)?;
        self.touch(o, 2, false);
        Ok(u16::from_le_bytes([self.data[o], self.data[o + 1]]))
    }
    #[inline]
    fn read_u32(&mut self, pa: u64) -> Result<u32, MemFault> {
        let o = self.idx(pa, 4)?;
        self.touch(o, 4, false);
        Ok(u32::from_le_bytes([self.data[o], self.data[o + 1], self.data[o + 2], self.data[o + 3]]))
    }
    #[inline]
    fn read_u64(&mut self, pa: u64) -> Result<u64, MemFault> {
        let o = self.idx(pa, 8)?;
        self.touch(o, 8, false);
        Ok(u64::from_le_bytes(self.data[o..o + 8].try_into().unwrap()))
    }
    #[inline]
    fn write_u8(&mut self, pa: u64, val: u8) -> Result<(), MemFault> {
        let o = self.idx(pa, 1)?;
        self.data[o] = val;
        self.touch(o, 1, true);
        Ok(())
    }
    #[inline]
    fn write_u16(&mut self, pa: u64, val: u16) -> Result<(), MemFault> {
        let o = self.idx(pa, 2)?;
        self.data[o..o + 2].copy_from_slice(&val.to_le_bytes());
        self.touch(o, 2, true);
        Ok(())
    }
    #[inline]
    fn write_u32(&mut self, pa: u64, val: u32) -> Result<(), MemFault> {
        let o = self.idx(pa, 4)?;
        self.data[o..o + 4].copy_from_slice(&val.to_le_bytes());
        self.touch(o, 4, true);
        Ok(())
    }
    #[inline]
    fn write_u64(&mut self, pa: u64, val: u64) -> Result<(), MemFault> {
        let o = self.idx(pa, 8)?;
        self.data[o..o + 8].copy_from_slice(&val.to_le_bytes());
        self.touch(o, 8, true);
        Ok(())
    }
}

fn parse_all_segments(layout_txt: &str) -> Vec<(String, u64, u64)> {
    let segs_pos = layout_txt.find("\"segments\"").expect("missing segments");
    let mut out = Vec::new();
    let mut name: Option<String> = None;
    let mut pa: Option<u64> = None;
    let mut sz: Option<u64> = None;
    for raw in layout_txt[segs_pos..].lines() {
        let line = raw.trim();
        if line.starts_with("\"name\":") {
            name = Some(line.split_once(':').unwrap().1.trim().trim_end_matches(',').trim_matches('"').to_string());
        } else if line.starts_with("\"pa_start\":") {
            pa = Some(parse_num(line.split_once(':').unwrap().1.trim().trim_end_matches(',').trim_matches('"')));
        } else if line.starts_with("\"vmsize\":") {
            sz = Some(parse_num(line.split_once(':').unwrap().1.trim().trim_end_matches(',').trim_matches('"')));
        } else if line.starts_with('}') {
            if let (Some(n), Some(p), Some(s)) = (name.take(), pa.take(), sz.take()) {
                out.push((n, p, p + s));
            }
        }
    }
    out
}

fn run_analyze_mem(meas_dir: &PathBuf, max_insns: u64, stop_at: StopAt, dump_sites: Option<&PathBuf>) -> ExitCode {
    let layout_txt = fs::read_to_string(meas_dir.join("layout.json")).expect("read layout.json");
    let ram_base = json_u64(&layout_txt, "ram_base");
    let ram_mb = json_u64(&layout_txt, "ram_mb");
    let ram_size = (ram_mb * 1024 * 1024) as usize;
    let phys_base = json_u64(&layout_txt, "phys_base");
    let entry_pa = json_u64(&layout_txt, "kernel_entry_pa");
    let boot_args_pa = json_u64(&layout_txt, "boot_args_pa");
    let top_of_kd = json_u64(&layout_txt, "top_of_kernel_data");
    let adt_pa = json_u64(&layout_txt, "adt_pa");
    let img = fs::read(meas_dir.join("kernel_mem.bin")).expect("read kernel_mem.bin");
    let segments = parse_all_segments(&layout_txt);

    let ram = AnalyzeRam::new(ram_base, ram_size, phys_base, img);
    let mut bus = VmAppleBus::new(ram, StdoutSink { bytes: Vec::new(), echo: false });

    let mut cpu = Cpu::new();
    cpu.pc = entry_pa;
    cpu.x[0] = boot_args_pa;
    cpu.set_pstate(0x0000_03C5);
    let mut timer = VirtualTimer {
        scale_num: TIMER_SCALE_NUM,
        scale_den: TIMER_SCALE_DEN,
        offset: TIMER_OFFSET,
    };
    let mut hvc = ZeroHvcHandler;
    let t0 = Instant::now();
    let mut fiq_count = 0u64;
    let mut final_insns = 0u64;

    for step in 0..max_insns {
        let fiq = bus.fiq_pending(&cpu.sys, timer.peek_cntvct(cpu.insns));
        if cpu.maybe_take_fiq(fiq) {
            fiq_count += 1;
        }
        bus.ram.cur_pc = cpu.pc;
        bus.ram.cur_lr = cpu.x[30];
        bus.ram.cur_step = step + 1;
        bus.ram.cur_el = cpu.el;

        if let Err(err) = cpu.step(&mut bus, &mut timer, &mut hvc) {
            eprintln!("ANALYZE ERROR at step {}: PC=0x{:016x} err={err:?}", step + 1, cpu.pc);
            return ExitCode::FAILURE;
        }
        let done = match stop_at {
            StopAt::Banner => bus.uart.banner_seen,
            StopAt::VmPage => bus.uart.vm_page_seen,
            StopAt::Bsd => bus.uart.bsd_copy_seen,
            StopAt::Hello => bus.uart.hello_seen,
            StopAt::Prompts(n) => bus.uart.prompt_count >= n,
        };
        if done {
            final_insns = step + 1;
            break;
        }
    }
    if final_insns == 0 {
        eprintln!("ANALYZE TIMEOUT at max_insns={max_insns}");
        return ExitCode::FAILURE;
    }

    let elapsed = t0.elapsed().as_secs_f64();
    let final_chk = cpu.reg_checksum();
    let ram = &bus.ram;
    let num_pages = ram.allocated.len();
    println!("=== ANALYZE_MEM: {} ===", meas_dir.display());
    println!("RUN: insns={final_insns} fiqs={fiq_count} elapsed={elapsed:.2}s pc=0x{pc:016x} chk=0x{final_chk:016x}", pc = cpu.pc);

    // (a) All-zero 16K pages and non-zero 4K sub-pages.
    let mut alloc_total = 0usize;
    let mut all_zero_16k = 0usize;
    let mut flash_same_total = 0usize;
    let mut nonzero_4k = 0usize;
    let mut lz4_total_all = 0usize;
    let mut lz4_total_excl_zero_flash = 0usize;
    let mut lz4_roundtrip_ok = 0usize;
    let mut lz4_raw_incomp = 0usize;
    let mut hist = [0usize; 10]; // 0=allzero, 1=flash_same, 2=1..512, 3=513..1024, 4=1K..2K, 5=2K..4K, 6=4K..8K, 7=8K..12K, 8=12K..16K, 9=raw16K
    let mut hash_tbl = [0u16; lz4::HASH_LEN];
    let mut comp_buf = vec![0u8; AN_PAGE_SIZE];
    let mut decomp_buf = vec![0u8; AN_PAGE_SIZE];

    // Segment stats including __DATA_CONST flash-identical count.
    use std::collections::BTreeMap;
    let mut seg_alloc: BTreeMap<String, usize> = BTreeMap::new();
    let mut seg_zero: BTreeMap<String, usize> = BTreeMap::new();
    let mut seg_flash_same: BTreeMap<String, usize> = BTreeMap::new();
    let mut seg_comp_bytes: BTreeMap<String, usize> = BTreeMap::new();
    let mut data_const_diff_hist = [0usize; 6]; // 0, 1..16, 17..64, 65..256, 257..1024, >1024
    let mut site_counts: BTreeMap<(u64, u64, u8), usize> = BTreeMap::new();
    let mut dyn_comp_by_site: BTreeMap<(u64, u64, u8), usize> = BTreeMap::new();
    let mut dyn_zero_by_site: BTreeMap<(u64, u64, u8), usize> = BTreeMap::new();

    for p in 0..num_pages {
        if !ram.allocated[p] {
            continue;
        }
        alloc_total += 1;
        let off = p * AN_PAGE_SIZE;
        let page = &ram.data[off..off + AN_PAGE_SIZE];
        let pa = ram.base + (p as u64) * (AN_PAGE_SIZE as u64);

        let is_zero = lz4::is_all_zero(page);
        let is_flash = !is_zero && page_matches_flash(page, ram.base, p, ram.phys_base, &ram.flash_img);
        if is_zero {
            all_zero_16k += 1;
        }
        if is_flash {
            flash_same_total += 1;
        }
        for sub in 0..4 {
            if !lz4::is_all_zero(&page[sub * 4096..(sub + 1) * 4096]) {
                nonzero_4k += 1;
            }
        }

        let stored_len = match lz4::compress_block(page, &mut comp_buf, &mut hash_tbl) {
            Some(n) if n < AN_PAGE_SIZE => {
                let d = lz4::decompress_block(&comp_buf[..n], &mut decomp_buf).expect("LZ4 decompress failed on real XNU page");
                assert_eq!(d, AN_PAGE_SIZE);
                assert_eq!(&decomp_buf[..], page, "LZ4 roundtrip mismatch on page {p}");
                lz4_roundtrip_ok += 1;
                n
            }
            _ => {
                lz4_raw_incomp += 1;
                AN_PAGE_SIZE
            }
        };
        lz4_total_all += stored_len;

        if is_zero {
            hist[0] += 1;
        } else if is_flash {
            hist[1] += 1;
        } else {
            lz4_total_excl_zero_flash += stored_len;
            let b = if stored_len == AN_PAGE_SIZE {
                9
            } else if stored_len <= 512 {
                2
            } else if stored_len <= 1024 {
                3
            } else if stored_len <= 2048 {
                4
            } else if stored_len <= 4096 {
                5
            } else if stored_len <= 8192 {
                6
            } else if stored_len <= 12288 {
                7
            } else {
                8
            };
            hist[b] += 1;
        }

        let seg_name = if pa >= top_of_kd {
            "dynamic".to_string()
        } else if pa >= adt_pa && pa < adt_pa + AN_PAGE_SIZE as u64 {
            "ADT".to_string()
        } else {
            segments
                .iter()
                .find(|(_, s, e)| pa >= *s && pa < *e)
                .map(|(n, _, _)| n.clone())
                .unwrap_or_else(|| "other".to_string())
        };
        *seg_alloc.entry(seg_name.clone()).or_default() += 1;
        if is_zero {
            *seg_zero.entry(seg_name.clone()).or_default() += 1;
        }
        if is_flash {
            *seg_flash_same.entry(seg_name.clone()).or_default() += 1;
        }
        if !is_zero && !is_flash {
            *seg_comp_bytes.entry(seg_name.clone()).or_default() += stored_len;
        }

        if seg_name == "__DATA_CONST" {
            let diffs = page_diff_bytes_vs_flash(page, ram.base, p, ram.phys_base, &ram.flash_img);
            let bi = match diffs {
                0 => 0,
                1..=16 => 1,
                17..=64 => 2,
                65..=256 => 3,
                257..=1024 => 4,
                _ => 5,
            };
            data_const_diff_hist[bi] += 1;
        }

        if seg_name == "dynamic" {
            let key = (ram.first_pc[p], ram.first_lr[p], ram.first_el[p]);
            *site_counts.entry(key).or_default() += 1;
            if is_zero {
                *dyn_zero_by_site.entry(key).or_default() += 1;
            } else if !is_flash {
                *dyn_comp_by_site.entry(key).or_default() += stored_len;
            }
        }
    }

    println!("\n[1] SNAPSHOT @ hello:");
    println!("  allocated_16k_pages = {alloc_total} ({} KiB)", alloc_total * 16);
    println!("  all_zero_16k_pages  = {all_zero_16k}");
    println!("  flash_same_16k_pages= {flash_same_total}");
    println!("  nonzero_4k_subpages = {nonzero_4k} / {} ({} KiB = {:.1} x 16K pages)", alloc_total * 4, nonzero_4k * 4, nonzero_4k as f64 / 4.0);
    println!("  lz4_total_all       = {lz4_total_all} B ({:.1} KiB = {:.1} x 16K pages, ratio={:.2}%)", lz4_total_all as f64 / 1024.0, lz4_total_all as f64 / 16384.0, 100.0 * lz4_total_all as f64 / (alloc_total * AN_PAGE_SIZE) as f64);
    println!("  lz4_excl_zero_flash = {lz4_total_excl_zero_flash} B ({:.1} KiB = {:.1} x 16K pages, ratio={:.2}%)", lz4_total_excl_zero_flash as f64 / 1024.0, lz4_total_excl_zero_flash as f64 / 16384.0, 100.0 * lz4_total_excl_zero_flash as f64 / (alloc_total * AN_PAGE_SIZE) as f64);
    println!("  lz4_roundtrip_ok    = {lz4_roundtrip_ok}, raw_incompressible = {lz4_raw_incomp}");
    println!("  histogram:");
    let labels = ["0B(all-zero)", "Flash-same", "1..512B", "513..1024B", "1..2KiB", "2..4KiB", "4..8KiB", "8..12KiB", "12..16KiB", "16KiB(raw)"];
    for (lbl, cnt) in labels.iter().zip(hist.iter()) {
        println!("    {lbl:<14}: {cnt}");
    }

    println!("\n[2] SEGMENTS & __DATA_CONST FLASH-IDENTICAL:");
    for (seg, cnt) in &seg_alloc {
        let z = seg_zero.get(seg).copied().unwrap_or(0);
        let f = seg_flash_same.get(seg).copied().unwrap_or(0);
        let cb = seg_comp_bytes.get(seg).copied().unwrap_or(0);
        println!("  {seg:<18}: alloc={cnt:4} zero={z:3} flash_same={f:3} lz4_excl={:7} B ({:.1}p)", cb, cb as f64 / 16384.0);
    }
    println!(
        "  __DATA_CONST diff bytes vs Flash: 0={} | 1..16={} | 17..64={} | 65..256={} | 257..1024={} | >1024={}",
        data_const_diff_hist[0], data_const_diff_hist[1], data_const_diff_hist[2],
        data_const_diff_hist[3], data_const_diff_hist[4], data_const_diff_hist[5]
    );

    println!("\n[3] ONLINE LRU SIM (base_s = insns/256704 = {:.1}s):", final_insns as f64 / 256_704.0);
    println!("  hot | ev_tot(z/fl/cmp/raw) | rl_tot(z/fl/dec/raw) | pk_cmp(B/p) | pk_tot_p | A_std_s | B_sd_s");
    let base_s = final_insns as f64 / 256_704.0;
    for sim in &ram.sims {
        let ev_tot = sim.evict_zero + sim.evict_flash + sim.evict_comp + sim.evict_raw;
        let rl_tot = sim.reload_zero + sim.reload_flash + sim.reload_decomp + sim.reload_raw;
        // Plan A standard: compress 3.0ms, decompress 1.2ms, zero/flash check 0.2ms, raw copy 0.1ms
        let a_extra = (sim.evict_comp as f64) * 0.003
            + (sim.evict_zero + sim.evict_flash + sim.evict_raw) as f64 * 0.0002
            + (sim.reload_decomp as f64) * 0.0012
            + (sim.reload_zero + sim.reload_flash + sim.reload_raw) as f64 * 0.0002;
        // Plan B SD (16K rnd W = 5.152ms, R = 3.964ms; zero/flash not written/read)
        let b_extra = (sim.evict_comp + sim.evict_raw) as f64 * 0.005152
            + (sim.reload_decomp + sim.reload_raw) as f64 * 0.003964;
        println!(
            "  {:3} | {:6} ({:3}/{:2}/{:4}/{:2}) | {:6} ({:3}/{:2}/{:4}/{:2}) | {:7}/{:3} | {:8} | {:7.1} | {:6.1}",
            sim.hot_cap,
            ev_tot, sim.evict_zero, sim.evict_flash, sim.evict_comp, sim.evict_raw,
            rl_tot, sim.reload_zero, sim.reload_flash, sim.reload_decomp, sim.reload_raw,
            sim.peak_comp_bytes, sim.peak_comp_bytes.div_ceil(AN_PAGE_SIZE),
            sim.peak_total_pages,
            base_s + a_extra,
            base_s + b_extra
        );
    }

    // Dynamic allocation sites sorted by page count descending.
    let mut sites_vec: Vec<((u64, u64, u8), usize)> = site_counts.into_iter().collect();
    sites_vec.sort_by(|a, b| b.1.cmp(&a.1));
    println!("\n[4] DYNAMIC FIRST-WRITE SITES (unique={}):", sites_vec.len());
    let mut sites_txt = String::new();
    for ((pc, lr, el), cnt) in &sites_vec {
        let z = dyn_zero_by_site.get(&(*pc, *lr, *el)).copied().unwrap_or(0);
        let cb = dyn_comp_by_site.get(&(*pc, *lr, *el)).copied().unwrap_or(0);
        sites_txt.push_str(&format!("{cnt}\t{z}\t{cb}\t{el}\t0x{pc:016x}\t0x{lr:016x}\n"));
    }
    if let Some(p) = dump_sites {
        fs::write(p, &sites_txt).expect("write dump-sites");
        println!("  WROTE_SITES: {}", p.display());
    }
    for ((pc, lr, el), cnt) in sites_vec.iter().take(25) {
        let z = dyn_zero_by_site.get(&(*pc, *lr, *el)).copied().unwrap_or(0);
        let cb = dyn_comp_by_site.get(&(*pc, *lr, *el)).copied().unwrap_or(0);
        println!("  pages={cnt:3} zero={z:3} lz4={cb:7}B el={el} pc=0x{pc:016x} lr=0x{lr:016x}");
    }

    ExitCode::SUCCESS
}
/// Compare NZCV | DIT | UAO | PAN | ALLINT | SSBS | DAIF | EL | SPSel.
/// Not compared: TCO (bit 25) and the transient BTI BTYPE bits [11:10].
const PSTATE_MASK: u32 = 0xF1C0_33CF;
const CNTVCT_MRS_MASK: u32 = 0xFFFF_FFE0;
const CNTVCT_MRS_VAL: u32 = 0xD53B_E040;   // mrs xRt, cntvct_el0
const CNTPCT_MRS_VAL: u32 = 0xD53B_E020;   // mrs xRt, cntpct_el0
const CNTVCTSS_MRS_VAL: u32 = 0xD53B_E0C0; // mrs xRt, cntvctss_el0
const PACGA_MASK: u32 = 0xFFE0_FC00;
const PACGA_VAL: u32 = 0x9AC0_3000;       // pacga xd, xn, xm/sp

const TIMER_SCALE_NUM: u64 = 1;
const TIMER_SCALE_DEN: u64 = 1;
const TIMER_OFFSET: u64 = 0x0009_0000;

/// Strictly immutable segments placed in Flash XIP on ESP32-S3.
/// `__DATA_CONST` and `__LASTDATA_CONST` are intentionally excluded because XNU
/// writes to them during early boot before locking down read-only regions.
const IMMUTABLE_SEG_NAMES: &[&str] = &[
    "__TEXT",
    "__TEXT_EXEC",
    "__KLD",
    "__LAST",
    "__LINKINFO",
    "__LINKEDIT",
];

#[derive(Clone, Copy)]
struct TraceRec {
    pc: u64,
    opcode: u32,
    pstate: u32,
    sp: u64,
    x: [u64; 31],
}

impl TraceRec {
    fn from_bytes(b: &[u8; TRACE_REC_SIZE]) -> Self {
        let pc = u64::from_le_bytes(b[0..8].try_into().unwrap());
        let opcode = u32::from_le_bytes(b[8..12].try_into().unwrap());
        let pstate = u32::from_le_bytes(b[12..16].try_into().unwrap());
        let sp = u64::from_le_bytes(b[16..24].try_into().unwrap());
        let mut x = [0u64; 31];
        for (i, slot) in x.iter_mut().enumerate() {
            let off = 24 + i * 8;
            *slot = u64::from_le_bytes(b[off..off + 8].try_into().unwrap());
        }
        Self { pc, opcode, pstate, sp, x }
    }
}

struct FlatRam {
    base: u64,
    data: Vec<u8>,
}

impl FlatRam {
    fn new(base: u64, size: usize) -> Self {
        Self { base, data: vec![0u8; size] }
    }

    fn load_at(&mut self, pa: u64, bytes: &[u8]) {
        let off = (pa - self.base) as usize;
        self.data[off..off + bytes.len()].copy_from_slice(bytes);
    }

    #[inline]
    fn idx(&self, pa: u64, len: usize) -> Result<usize, MemFault> {
        if pa < self.base {
            return Err(MemFault::BusError { pa });
        }
        let off = (pa - self.base) as usize;
        if off + len > self.data.len() {
            return Err(MemFault::BusError { pa });
        }
        Ok(off)
    }
}

impl GuestRam for FlatRam {
    #[inline]
    fn read_u8(&mut self, pa: u64) -> Result<u8, MemFault> {
        Ok(self.data[self.idx(pa, 1)?])
    }
    #[inline]
    fn read_u16(&mut self, pa: u64) -> Result<u16, MemFault> {
        let o = self.idx(pa, 2)?;
        Ok(u16::from_le_bytes([self.data[o], self.data[o + 1]]))
    }
    #[inline]
    fn read_u32(&mut self, pa: u64) -> Result<u32, MemFault> {
        let o = self.idx(pa, 4)?;
        Ok(u32::from_le_bytes([self.data[o], self.data[o + 1], self.data[o + 2], self.data[o + 3]]))
    }
    #[inline]
    fn read_u64(&mut self, pa: u64) -> Result<u64, MemFault> {
        let o = self.idx(pa, 8)?;
        Ok(u64::from_le_bytes(self.data[o..o + 8].try_into().unwrap()))
    }
    #[inline]
    fn write_u8(&mut self, pa: u64, val: u8) -> Result<(), MemFault> {
        let o = self.idx(pa, 1)?;
        self.data[o] = val;
        Ok(())
    }
    #[inline]
    fn write_u16(&mut self, pa: u64, val: u16) -> Result<(), MemFault> {
        let o = self.idx(pa, 2)?;
        self.data[o..o + 2].copy_from_slice(&val.to_le_bytes());
        Ok(())
    }
    #[inline]
    fn write_u32(&mut self, pa: u64, val: u32) -> Result<(), MemFault> {
        let o = self.idx(pa, 4)?;
        self.data[o..o + 4].copy_from_slice(&val.to_le_bytes());
        Ok(())
    }
    #[inline]
    fn write_u64(&mut self, pa: u64, val: u64) -> Result<(), MemFault> {
        let o = self.idx(pa, 8)?;
        self.data[o..o + 8].copy_from_slice(&val.to_le_bytes());
        Ok(())
    }
}

struct ReplayTimer {
    next_val: VecDeque<u64>,
    last: u64,
    last_insns: u64,
}

impl ReplayTimer {
    fn new() -> Self {
        Self { next_val: VecDeque::new(), last: 0, last_insns: 0 }
    }
    fn push(&mut self, v: u64, insns: u64) {
        self.next_val.push_back(v);
        self.last_insns = insns;
    }
}

impl TimerSource for ReplayTimer {
    fn read_cntvct(&mut self, insns: u64) -> u64 {
        if let Some(v) = self.next_val.pop_front() {
            self.last = v;
            self.last_insns = insns;
            v
        } else {
            self.last
        }
    }

    fn peek_cntvct(&self, insns: u64) -> u64 {
        self.last.wrapping_add(insns.saturating_sub(self.last_insns) / 16)
    }
}

struct StdoutSink {
    bytes: Vec<u8>,
    echo: bool,
}

impl Pl011Sink for StdoutSink {
    fn write_byte(&mut self, b: u8) {
        self.bytes.push(b);
        if self.echo {
            let _ = io::stdout().write_all(&[b]);
        }
    }
}

fn parse_num(s: &str) -> u64 {
    if let Some(h) = s.strip_prefix("0x") {
        u64::from_str_radix(h, 16).unwrap()
    } else {
        s.parse::<u64>().unwrap()
    }
}

fn json_u64(text: &str, key: &str) -> u64 {
    let needle = format!("\"{}\":", key);
    let pos = text.find(&needle).unwrap_or_else(|| panic!("missing JSON key {key}"));
    let rest = text[pos + needle.len()..].trim_start();
    let s = if let Some(stripped) = rest.strip_prefix('"') {
        &stripped[..stripped.find('"').unwrap()]
    } else {
        let end = rest.find([',', '}', '\n', '\r', ' ']).unwrap_or(rest.len());
        &rest[..end]
    };
    parse_num(s)
}

fn parse_immutable_ro_ranges(layout_txt: &str) -> Vec<(u64, u64)> {
    let segs_pos = layout_txt.find("\"segments\"").expect("missing segments in layout.json");
    let mut ranges = Vec::new();
    let mut cur_name: Option<String> = None;
    let mut cur_pa: Option<u64> = None;
    let mut cur_sz: Option<u64> = None;

    for raw in layout_txt[segs_pos..].lines() {
        let line = raw.trim();
        if line.starts_with("\"name\":") {
            let v = line.split_once(':').unwrap().1.trim().trim_end_matches(',').trim_matches('"');
            cur_name = Some(v.to_string());
        } else if line.starts_with("\"pa_start\":") {
            let v = line.split_once(':').unwrap().1.trim().trim_end_matches(',').trim_matches('"');
            cur_pa = Some(parse_num(v));
        } else if line.starts_with("\"vmsize\":") {
            let v = line.split_once(':').unwrap().1.trim().trim_end_matches(',').trim_matches('"');
            cur_sz = Some(parse_num(v));
        } else if line.starts_with('}') {
            if let (Some(name), Some(pa), Some(sz)) = (cur_name.take(), cur_pa.take(), cur_sz.take()) {
                if sz > 0 && IMMUTABLE_SEG_NAMES.contains(&name.as_str()) {
                    ranges.push((pa, pa + sz));
                }
            }
        }
    }
    ranges.sort_by_key(|r| r.0);
    // Merge adjacent ranges to minimize comparisons on ESP32-S3.
    let mut merged: Vec<(u64, u64)> = Vec::new();
    for (s, e) in ranges {
        if let Some(last) = merged.last_mut() {
            if s <= last.1 {
                last.1 = last.1.max(e);
                continue;
            }
        }
        merged.push((s, e));
    }
    merged
}

/// Mask upper PAC signature bits when `--mask-pac` is enabled (preserves 55-bit VA / canonical sign).
#[inline]
fn mask_pac_val(v: u64, enabled: bool) -> u64 {
    if !enabled {
        return v;
    }
    let top_byte = (v >> 56) & 0xFF;
    if top_byte == 0x00 || top_byte == 0xFF {
        return v;
    }
    if ((v >> 55) & 1) != 0 {
        v | 0xFF00_0000_0000_0000
    } else {
        v & 0x00FF_FFFF_FFFF_FFFF
    }
}

fn dump_mismatch(
    step: u64,
    before: &TraceRec,
    expected: &TraceRec,
    ours_pc: u64,
    ours_sp: u64,
    ours_pstate: u32,
    ours_x: &[u64; 31],
    mask_pac: bool,
) {
    eprintln!("=== LOCKSTEP DIVERGENCE at step {step} ===");
    eprintln!("  PC     = 0x{:016x}  opcode = 0x{:08x}", before.pc, before.opcode);
    eprintln!("  BEFORE:  SP=0x{:016x}  NZCV=0x{:x} (pstate=0x{:08x})", before.sp, before.pstate >> 28, before.pstate);
    for row in 0..8 {
        let mut line = String::from("   ");
        for col in 0..4 {
            let r = row * 4 + col;
            if r < 31 {
                line.push_str(&format!(" x{r:02}=0x{:016x}", before.x[r]));
            }
        }
        eprintln!("{line}");
    }
    eprintln!("  AFTER (QEMU vs OURS, mask_pac={mask_pac}):");
    if mask_pac_val(expected.pc, mask_pac) != mask_pac_val(ours_pc, mask_pac) {
        eprintln!("   *PC   : QEMU=0x{:016x}  OURS=0x{:016x}", expected.pc, ours_pc);
    } else {
        eprintln!("    PC   : 0x{:016x}", ours_pc);
    }
    if expected.sp != ours_sp {
        eprintln!("   *SP   : QEMU=0x{:016x}  OURS=0x{:016x}", expected.sp, ours_sp);
    }
    if (expected.pstate & PSTATE_MASK) != (ours_pstate & PSTATE_MASK) {
        eprintln!(
            "   *PSTATE: QEMU=0x{:08x} (NZCV=0x{:x}, masked=0x{:08x})  OURS=0x{:08x} (NZCV=0x{:x}, masked=0x{:08x})",
            expected.pstate,
            expected.pstate >> 28,
            expected.pstate & PSTATE_MASK,
            ours_pstate,
            ours_pstate >> 28,
            ours_pstate & PSTATE_MASK
        );
    }
    for r in 0..31 {
        if mask_pac_val(expected.x[r], mask_pac) != mask_pac_val(ours_x[r], mask_pac) {
            eprintln!("   *x{r:02}  : QEMU=0x{:016x}  OURS=0x{:016x}", expected.x[r], ours_x[r]);
        }
    }
}

fn load_machine_flat(meas_dir: &PathBuf, echo: bool) -> (u64, u64, VmAppleBus<FlatRam, StdoutSink>) {
    let layout_txt = fs::read_to_string(meas_dir.join("layout.json")).expect("read layout.json");
    let ram_base = json_u64(&layout_txt, "ram_base");
    let ram_mb = json_u64(&layout_txt, "ram_mb") as usize;
    let phys_base = json_u64(&layout_txt, "phys_base");
    let entry_pa = json_u64(&layout_txt, "kernel_entry_pa");

    let mut ram = FlatRam::new(ram_base, ram_mb * 1024 * 1024);
    let img = fs::read(meas_dir.join("kernel_mem.bin")).expect("read kernel_mem.bin");
    ram.load_at(phys_base, &img);

    let bus = VmAppleBus::new(ram, StdoutSink { bytes: Vec::new(), echo });
    (entry_pa, phys_base, bus)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StopAt {
    Banner,
    VmPage,
    Bsd,
    Hello,
    Prompts(u32),
}

fn run_lockstep(meas_dir: &PathBuf, trace_path: &PathBuf, mask_pac: bool, stop_at: StopAt) -> ExitCode {
    let (_entry_pa, _phys_base, mut bus) = load_machine_flat(meas_dir, false);
    let f = File::open(trace_path).expect("open trace");
    let file_len = f.metadata().unwrap().len() as usize;
    let is_stream = file_len == 0;
    let total_recs = file_len / TRACE_REC_SIZE;
    let mut reader = BufReader::with_capacity(4 * 1024 * 1024, f);

    let mut raw = [0u8; TRACE_REC_SIZE];
    if reader.read_exact(&mut raw).is_err() {
        eprintln!("trace is empty");
        return ExitCode::FAILURE;
    }
    let mut cur = TraceRec::from_bytes(&raw);

    let mut cpu = Cpu::new();
    cpu.pc = cur.pc;
    cpu.sp = cur.sp;
    cpu.set_pstate(cur.pstate);
    cpu.x = cur.x;

    let mut timer = ReplayTimer::new();
    let mut hvc = ZeroHvcHandler;
    let t0 = Instant::now();
    let mut steps = 0u64;
    let mut next_raw = [0u8; TRACE_REC_SIZE];
    let mut pac_masked_diffs = 0u64;
    let mut lockstep_fiqs = 0u64;
    let mut pacga_synced = 0u64;
    let mut uart_fr_synced = 0u64;
    let mut uart_rx_bytes: Vec<u8> = Vec::new();

    loop {
        if reader.read_exact(&mut next_raw).is_err() {
            break;
        }
        let next = TraceRec::from_bytes(&next_raw);

        let op_masked = cur.opcode & CNTVCT_MRS_MASK;
        if op_masked == CNTVCT_MRS_VAL || op_masked == CNTPCT_MRS_VAL || op_masked == CNTVCTSS_MRS_VAL {
            let rd = (cur.opcode & 0x1F) as usize;
            let qv = if rd < 31 { next.x[rd] } else { 0 };
            timer.push(qv, cpu.insns);
        }

        match cpu.translate(&mut bus, cpu.pc) {
            Ok(pa) => match bus.ram.read_u32(pa) {
                Ok(mem_op) if mem_op != cur.opcode => {
                    eprintln!(
                        "=== FETCH OPCODE MISMATCH at step {steps}: PC=0x{:016x} PA=0x{pa:016x} QEMU=0x{:08x} OURS=0x{mem_op:08x} ===",
                        cur.pc, cur.opcode
                    );
                    return ExitCode::FAILURE;
                }
                Err(e) => {
                    eprintln!("=== FETCH BUS ERROR at step {steps}: PC=0x{:016x} {e:?} ===", cur.pc);
                    return ExitCode::FAILURE;
                }
                _ => {}
            },
            Err(e) => {
                eprintln!("=== FETCH TRANSLATE ERROR at step {steps}: PC=0x{:016x} {e:?} ===", cur.pc);
                return ExitCode::FAILURE;
            }
        }

        let prev_io_r = bus.io_reads;
        if let Err(err) = cpu.step_with_opcode(cur.opcode, &mut bus, &mut timer, &mut hvc) {
            eprintln!("=== EXEC ERROR at step {steps}: PC=0x{:016x} opcode=0x{:08x} err={err:?} ===", cur.pc, cur.opcode);
            dump_mismatch(steps, &cur, &next, cpu.pc, cpu.sp, cpu.pstate(), &cpu.x, mask_pac);
            return ExitCode::FAILURE;
        }

        // Sync live PL011 RX reads (UARTFR/UARTDR) from QEMU trace when running interactive commands.
        if matches!(stop_at, StopAt::Prompts(_)) && bus.io_reads > prev_io_r && !cpu.last_mem_is_write {
            if let Ok(pa) = cpu.translate(&mut bus, cpu.last_mem_va) {
                let rd = (cur.opcode & 0x1F) as usize;
                if rd < 31 && cpu.x[rd] != next.x[rd] {
                    if pa == 0x0900_0018 && (cpu.x[rd] ^ next.x[rd]) == 0x10 {
                        // UARTFR RXFE bit differs because external serial input arrived in QEMU.
                        cpu.x[rd] = next.x[rd];
                        uart_fr_synced += 1;
                    } else if pa == 0x0900_0000 && (next.x[rd] & !0xFF) == 0 && cpu.x[rd] == 0 {
                        // UARTDR received byte from external serial input in QEMU.
                        uart_rx_bytes.push(next.x[rd] as u8);
                        cpu.x[rd] = next.x[rd];
                    }
                }
            }
        }

        // `pacga` uses an IMPDEF hash in QEMU (`pauth-impdef=on`) vs Plan A's non-zero hash
        // in aarch64-core; verify low32==0 & high32!=0 on both, then sync the IMPDEF tag.
        if (cur.opcode & PACGA_MASK) == PACGA_VAL {
            let rd = (cur.opcode & 0x1F) as usize;
            if rd < 31
                && (cpu.x[rd] as u32) == 0
                && (next.x[rd] as u32) == 0
                && cpu.x[rd] != 0
                && next.x[rd] != 0
            {
                cpu.x[rd] = next.x[rd];
                pacga_synced += 1;
            }
        }

        // Detect async EL1 FIQ delivery between `cur` and `next` in QEMU trace.
        // In QEMU TCG, `next` may jump to VBAR_EL1+0x100/0x300/0x500 right AFTER `cur`.
        if cpu.sys.vbar_el1 != 0
            && cpu.pc != next.pc
            && (next.pc == cpu.sys.vbar_el1.wrapping_add(0x100)
                || next.pc == cpu.sys.vbar_el1.wrapping_add(0x300)
                || next.pc == cpu.sys.vbar_el1.wrapping_add(0x500))
        {
            if cpu.el == 1 && (cpu.sys.daif & 0x40) != 0 {
                eprintln!("=== UNEXPECTED MASKED FIQ at step {steps}: DAIF=0x{:x} ===", cpu.sys.daif);
                dump_mismatch(steps, &cur, &next, cpu.pc, cpu.sp, cpu.pstate(), &cpu.x, mask_pac);
                return ExitCode::FAILURE;
            }
            cpu.take_fiq();
            if lockstep_fiqs < 3 {
                eprintln!(
                    "[lockstep FIQ #{}] step={steps} elr=0x{:016x} spsr=0x{:08x} qemu_pstate=0x{:08x} ours_pstate=0x{:08x}",
                    lockstep_fiqs + 1,
                    cpu.sys.elr_el1,
                    cpu.sys.spsr_el1,
                    next.pstate,
                    cpu.pstate()
                );
            }
            if !cpu.sys.vtimer_istatus(timer.peek_cntvct(cpu.insns)) {
                timer.last = cpu.sys.cntv_cval_el0;
                timer.last_insns = cpu.insns;
            }
            lockstep_fiqs += 1;
        }

        let ours_pstate = cpu.pstate();
        let mut raw_mismatch = cpu.pc != next.pc || cpu.sp != next.sp || (ours_pstate & PSTATE_MASK) != (next.pstate & PSTATE_MASK);
        let mut masked_mismatch =
            mask_pac_val(cpu.pc, mask_pac) != mask_pac_val(next.pc, mask_pac)
                || cpu.sp != next.sp
                || (ours_pstate & PSTATE_MASK) != (next.pstate & PSTATE_MASK);
        for r in 0..31 {
            if cpu.x[r] != next.x[r] {
                raw_mismatch = true;
            }
            if mask_pac_val(cpu.x[r], mask_pac) != mask_pac_val(next.x[r], mask_pac) {
                masked_mismatch = true;
            }
        }

        if masked_mismatch {
            dump_mismatch(steps, &cur, &next, cpu.pc, cpu.sp, ours_pstate, &cpu.x, mask_pac);
            return ExitCode::FAILURE;
        }
        if raw_mismatch {
            pac_masked_diffs += 1;
        }

        cur = next;
        steps += 1;
        if steps % 10_000_000 == 0 {
            let el = t0.elapsed().as_secs_f64();
            eprintln!("[lockstep] {steps} insns matched (fiqs={lockstep_fiqs}, {:.2} MIPS, {el:.1}s)", (steps as f64) / el / 1e6);
        }
    }

    let elapsed = t0.elapsed().as_secs_f64();
    let denom = if is_stream { steps.to_string() } else { total_recs.saturating_sub(1).to_string() };
    println!(
        "LOCKSTEP PASS: {steps} / {denom} instructions matched 100% (mask_pac={mask_pac}, pac_masked_diffs={pac_masked_diffs}, pacga_synced={pacga_synced}, fiqs={lockstep_fiqs}, uart_fr_synced={uart_fr_synced}, uart_rx={:?}) in {elapsed:.3}s ({:.2} MIPS)",
        String::from_utf8_lossy(&uart_rx_bytes),
        (steps as f64) / elapsed / 1e6
    );
    if let Some(banner) = bus.uart.banner_str() {
        println!("BANNER: {banner}");
    } else {
        eprintln!("WARNING: banner line not observed on PL011!");
        return ExitCode::FAILURE;
    }
    if matches!(stop_at, StopAt::VmPage | StopAt::Bsd | StopAt::Hello | StopAt::Prompts(_)) {
        if let Some(vm_page) = bus.uart.vm_page_str() {
            println!("VM_PAGE: {vm_page}");
        } else {
            eprintln!("WARNING: vm_page_bootstrap line not observed on PL011!");
            return ExitCode::FAILURE;
        }
    }
    if matches!(stop_at, StopAt::Bsd | StopAt::Hello | StopAt::Prompts(_)) {
        if let Some(bsd_copy) = bus.uart.bsd_copy_str() {
            println!("BSD_COPY: {bsd_copy}");
        } else {
            eprintln!("WARNING: Copyright (c) 1982 line not observed on PL011!");
            return ExitCode::FAILURE;
        }
    }
    if matches!(stop_at, StopAt::Hello | StopAt::Prompts(_)) {
        if let Some(hello) = bus.uart.hello_str() {
            println!("HELLO: {hello}");
        } else {
            eprintln!("WARNING: hello from haruka_apps line not observed on PL011!");
            return ExitCode::FAILURE;
        }
    }
    if let StopAt::Prompts(need) = stop_at {
        let tx = String::from_utf8_lossy(&bus.sink.bytes);
        println!("PROMPTS: {} (need {need})", bus.uart.prompt_count);
        if bus.uart.prompt_count < need {
            eprintln!("WARNING: prompt_count {} < {need}", bus.uart.prompt_count);
            return ExitCode::FAILURE;
        }
        for needle in [
            "hello, haruka_apps. I am Darwin 25.5.0 on ESP32-S3.",
            "commands: hello, help, uname, mem, say <romaji>",
            "Darwin 25.5.0",
            "free: not available",
            "total: 49152 KiB",
            "usermem: ",
        ] {
            if !tx.contains(needle) {
                eprintln!("WARNING: expected shell output missing: {needle}");
                return ExitCode::FAILURE;
            }
        }
        println!("SHELL OUTPUTS VERIFIED");
        if bus.uart.audio_events > 0 {
            if !tx.contains(",21120,5a83f922\x07") {
                eprintln!("WARNING: expected hello audio doorbell missing in lockstep TX");
                return ExitCode::FAILURE;
            }
            println!("AUDIO DOORBELLS VERIFIED (events={})", bus.uart.audio_events);
        }
    }
    ExitCode::SUCCESS
}

fn emit_s3_config(
    out_path: &PathBuf,
    ram_base: u64,
    ram_size: u64,
    phys_base: u64,
    img: &[u8],
    entry_pa: u64,
    boot_args_pa: u64,
    ro_ranges: &[(u64, u64)],
    checkpoint_interval: u64,
    checkpoints: &[(u64, u64, u64)],
    final_insns: u64,
    final_pc: u64,
    final_chk: u64,
    hot_frames: usize,
    inject_events: &[(u64, Vec<u8>)],
    final_prompt_count: u32,
    audio_info: (u32, u32, u32),
) {
    let magic_off = 0x4000usize;
    let magic_val = u32::from_le_bytes(img[magic_off..magic_off + 4].try_into().unwrap());
    let entry_off = (entry_pa - phys_base) as usize;
    let entry_op = u32::from_le_bytes(img[entry_off..entry_off + 4].try_into().unwrap());
    let ba_off = (boot_args_pa - phys_base) as usize;
    let ba_hdr = u32::from_le_bytes(img[ba_off..ba_off + 4].try_into().unwrap());

    let mut s = String::new();
    s.push_str("//! Auto-generated numeric layout and PC golden checksums for Target B boot.\n");
    s.push_str("//!\n");
    s.push_str("//! Copyright (c) 2026 haruka_apps. MIT License.\n");
    s.push_str("//! Contains strictly numeric constants (no Apple binaries or strings).\n\n");
    s.push_str(&format!("pub const RAM_BASE: u64 = 0x{ram_base:08X};\n"));
    s.push_str(&format!("pub const RAM_SIZE: u64 = 0x{ram_size:08X};\n"));
    s.push_str(&format!("pub const PHYS_BASE: u64 = 0x{phys_base:08X};\n"));
    s.push_str(&format!("pub const IMG_BYTES: usize = {};\n", img.len()));
    s.push_str(&format!("pub const KERNEL_ENTRY_PA: u64 = 0x{entry_pa:08X};\n"));
    s.push_str(&format!("pub const BOOT_ARGS_PA: u64 = 0x{boot_args_pa:08X};\n\n"));
    s.push_str(&format!("pub const EXPECTED_MAGIC_OFF: usize = 0x{magic_off:X};\n"));
    s.push_str(&format!("pub const EXPECTED_MAGIC_VAL: u32 = 0x{magic_val:08X};\n"));
    s.push_str(&format!("pub const EXPECTED_ENTRY_OPCODE: u32 = 0x{entry_op:08X};\n"));
    s.push_str(&format!("pub const EXPECTED_BOOT_ARGS_HEADER: u32 = 0x{ba_hdr:08X};\n\n"));
    s.push_str("pub const TIMER_SCALE_NUM: u64 = ");
    s.push_str(&format!("{TIMER_SCALE_NUM};\n"));
    s.push_str("pub const TIMER_SCALE_DEN: u64 = ");
    s.push_str(&format!("{TIMER_SCALE_DEN};\n"));
    s.push_str("pub const TIMER_OFFSET: u64 = ");
    s.push_str(&format!("0x{TIMER_OFFSET:08X};\n\n"));
    s.push_str("/// Strictly immutable Flash RO PA ranges (excludes __DATA_CONST / __LASTDATA_CONST).\n");
    s.push_str("pub const IMMUTABLE_RO_RANGES: &[(u64, u64)] = &[\n");
    for &(st, en) in ro_ranges {
        s.push_str(&format!("    (0x{st:08X}, 0x{en:08X}),\n"));
    }
    s.push_str("];\n\n");
    s.push_str(&format!("pub const CHECKPOINT_INTERVAL: u64 = {checkpoint_interval};\n"));
    s.push_str("/// `(executed_insns, pc, reg_checksum_fnv1a64)` verified against PC build.\n");
    s.push_str("pub const CHECKPOINTS: &[(u64, u64, u64)] = &[\n");
    for &(st, pc, chk) in checkpoints {
        s.push_str(&format!("    ({st}, 0x{pc:016X}, 0x{chk:016X}),\n"));
    }
    s.push_str("];\n\n");
    s.push_str(&format!("pub const FINAL_BANNER_INSNS: u64 = {final_insns};\n"));
    s.push_str(&format!("pub const FINAL_BANNER_PC: u64 = 0x{final_pc:016X};\n"));
    s.push_str(&format!("pub const FINAL_BANNER_CHK: u64 = 0x{final_chk:016X};\n"));
    if hot_frames > 0 {
        s.push_str(&format!("pub const HOT_FRAMES: usize = {hot_frames};\n"));
    }
    if final_prompt_count > 0 {
        s.push_str(&format!("pub const FINAL_PROMPT_COUNT: u32 = {final_prompt_count};\n"));
    }
    if audio_info.0 > 0 {
        s.push_str(&format!("pub const EXPECTED_AUDIO_EVENTS: u32 = {};\n", audio_info.0));
        s.push_str(&format!("pub const EXPECTED_AUDIO_SAMPLES: u32 = {};\n", audio_info.1));
        s.push_str(&format!("pub const EXPECTED_AUDIO_FNV32: u32 = 0x{:08X};\n", audio_info.2));
    }
    if !inject_events.is_empty() {
        s.push_str("pub const INJECT_EVENTS: &[(u64, &[u8])] = &[\n");
        for (st, bytes) in inject_events {
            let lit: Vec<String> = bytes.iter().map(|b| format!("0x{b:02X}")).collect();
            s.push_str(&format!("    ({st}, &[{}]),\n", lit.join(", ")));
        }
        s.push_str("];\n");
    }

    fs::write(out_path, s).expect("write s3 config");
    println!("EMITTED S3 CONFIG: {} ({} RO ranges, {} checkpoints)", out_path.display(), ro_ranges.len(), checkpoints.len());
}

fn write_wav_file(path: &PathBuf, pcm_bytes: &[u8], sample_rate: u32) {
    let data_bytes = pcm_bytes.len() as u32;
    let riff_size = 36u32.wrapping_add(data_bytes);
    let byte_rate = sample_rate * 2;
    let mut hdr = [0u8; 44];
    hdr[0..4].copy_from_slice(b"RIFF");
    hdr[4..8].copy_from_slice(&riff_size.to_le_bytes());
    hdr[8..12].copy_from_slice(b"WAVE");
    hdr[12..16].copy_from_slice(b"fmt ");
    hdr[16..20].copy_from_slice(&16u32.to_le_bytes());
    hdr[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
    hdr[22..24].copy_from_slice(&1u16.to_le_bytes()); // mono
    hdr[24..28].copy_from_slice(&sample_rate.to_le_bytes());
    hdr[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    hdr[32..34].copy_from_slice(&2u16.to_le_bytes()); // block align
    hdr[34..36].copy_from_slice(&16u16.to_le_bytes()); // bits per sample
    hdr[36..40].copy_from_slice(b"data");
    hdr[40..44].copy_from_slice(&data_bytes.to_le_bytes());
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut f = File::create(path).expect("create wav file");
    f.write_all(&hdr).expect("write wav header");
    f.write_all(pcm_bytes).expect("write wav pcm");
}

fn boot_loop<M: GuestRam>(
    bus: &mut VmAppleBus<M, StdoutSink>,
    entry_pa: u64,
    boot_args_pa: u64,
    max_insns: u64,
    checkpoint_interval: u64,
    stop_at: StopAt,
    inject_events: &[(u64, Vec<u8>)],
    auto_cmds: &[Vec<u8>],
    auto_delay: u64,
    idle_probe: u64,
    idle_opt_after_prompt: u32,
    wav_dir: Option<&PathBuf>,
) -> Result<(u64, u64, u64, Vec<(u64, u64, u64)>, f64, Vec<(u64, Vec<u8>)>, (u32, u32, u32)), ExitCode> {
    let mut cpu = Cpu::new();
    cpu.pc = entry_pa;
    cpu.x[0] = boot_args_pa;
    cpu.set_pstate(0x0000_03C5);
    let mut timer = VirtualTimer {
        scale_num: TIMER_SCALE_NUM,
        scale_den: TIMER_SCALE_DEN,
        offset: TIMER_OFFSET,
    };
    let mut hvc = ZeroHvcHandler;
    let mut checkpoints = Vec::new();
    let mut fired_inject = 0usize;
    let mut recorded_inject: Vec<(u64, Vec<u8>)> = Vec::new();
    let mut next_auto_idx = 0usize;
    let mut pending_auto_step: Option<u64> = None;
    let mut last_prompt_seen = 0u32;
    let mut idle_target: Option<u64> = None;
    let mut idle_start_vct = 0u64;
    let mut idle_start_tx = 0u64;
    let mut idle_wfi_count = 0u64;
    let mut idle_fast_forwards = 0u64;

    let t0 = Instant::now();
    let mut fiq_count = 0u64;
    let mut first_char_inj: Option<(u64, u8)> = None;
    let mut first_char_tx_baseline = 0u64;
    let mut enter_inj: Option<u64> = None;
    let mut enter_prompt_base = 0u32;
    let mut cmd_latencies: Vec<(String, u64)> = Vec::new();
    let mut last_cmd_label = String::new();
    let mut last_cmd_tx_len = 0usize;
    let mut last_el0_ttbr0: u64 = 0;
    let mut audio_idx: u32 = 0;
    let mut last_audio_samples: u32 = 0;
    let mut last_audio_fnv32: u32 = 0;

    for step in 0..max_insns {
        let cur_step = step + 1;
        // Fixed-step scripted input injection (used for deterministic PC/S3 lockstep).
        while fired_inject < inject_events.len() && inject_events[fired_inject].0 == step {
            let bytes = &inject_events[fired_inject].1;
            bus.uart.push_rx_bytes(bytes);
            if bytes.len() == 1 && bytes[0] != b'\n' && bytes[0] != b'\r' {
                first_char_inj = Some((step, bytes[0]));
                first_char_tx_baseline = bus.uart.tx_bytes;
            }
            if bytes.contains(&b'\n') || bytes.contains(&b'\r') {
                enter_inj = Some(step);
                enter_prompt_base = bus.uart.prompt_count;
                let lbl = String::from_utf8_lossy(bytes).trim().to_string();
                last_cmd_label = if lbl.is_empty() { "<enter>".to_string() } else { lbl };
                last_cmd_tx_len = bus.sink.bytes.len();
            }
            eprintln!("\n[inject @ {step}] {:?}", String::from_utf8_lossy(bytes));
            fired_inject += 1;
        }
        // Auto-script mode: wait for each "> " prompt, then inject next command after `auto_delay`.
        if bus.uart.prompt_count > last_prompt_seen {
            if let Some(es) = enter_inj.take() {
                if bus.uart.prompt_count > enter_prompt_base {
                    let lat = step - es;
                    cmd_latencies.push((last_cmd_label.clone(), lat));
                    eprintln!("[latency] cmd='{}' enter->prompt = {} insns (est {:.2}s @193572 ips)", last_cmd_label, lat, lat as f64 / 193_572.0);
                }
            }
            eprintln!("[prompt #{} @ {step}] vct={} fiqs={fiq_count} rx_pop={}", bus.uart.prompt_count, timer.peek_cntvct(cpu.insns), bus.uart.rx_popped);
            last_prompt_seen = bus.uart.prompt_count;
            if next_auto_idx < auto_cmds.len() {
                pending_auto_step = Some(step + auto_delay);
            }
        }
        if let Some(target) = pending_auto_step {
            if step == target {
                let bytes = auto_cmds[next_auto_idx].clone();
                bus.uart.push_rx_bytes(&bytes);
                recorded_inject.push((step, bytes.clone()));
                eprintln!("\n[auto-inject @ {step}] {:?}", String::from_utf8_lossy(&bytes));
                if bytes.contains(&b'\n') || bytes.contains(&b'\r') {
                    enter_inj = Some(step);
                    enter_prompt_base = bus.uart.prompt_count;
                    last_cmd_label = String::from_utf8_lossy(&bytes).trim().to_string();
                }
                next_auto_idx += 1;
                pending_auto_step = None;
            }
        }

        // Optional Phase-2 interactive idle fast-forward: jump virtual timer to next vtimer
        // deadline when XNU spins in _cpu_idle (MRS *, ISR_EL1 / WFE / WFI).
        if idle_opt_after_prompt > 0
            && bus.uart.prompt_count >= idle_opt_after_prompt
            && cpu.el == 1
            && (cpu.sys.cntv_ctl_el0 & 3) == 1
        {
            let now = timer.peek_cntvct(cpu.insns);
            let rem = cpu.sys.cntv_cval_el0.saturating_sub(now);
            if !cpu.sys.vtimer_istatus(now)
                && cpu.sys.cntv_cval_el0 > now
                && rem <= 2_000_000
                && cpu.pc == 0xFFFF_FE00_0746_A4CC
            {
                if idle_fast_forwards < 5 {
                    eprintln!("[idle_ff #{} @ {step}] pc=0x{:016x} daif=0x{:x} rem={rem}", idle_fast_forwards + 1, cpu.pc, cpu.sys.daif);
                }
                timer.advance_to(cpu.sys.cntv_cval_el0, cpu.insns);
                idle_fast_forwards += 1;
            }
        }

        let fiq = bus.fiq_pending(&cpu.sys, timer.peek_cntvct(cpu.insns));
        if cpu.maybe_take_fiq(fiq) {
            fiq_count += 1;
        }
        if idle_target.is_some() {
            if let Ok(pa) = cpu.translate(bus, cpu.pc) {
                if bus.ram.read_u32(pa).ok() == Some(0xD503_207F) {
                    idle_wfi_count += 1;
                }
            }
        }
        if let Err(err) = cpu.step(bus, &mut timer, &mut hvc) {
            match err {
                StepError::Memory(MemFault::ReadOnlyWrite { pa, size, val }) => {
                    eprintln!(
                        "\nBOOT RO WRITE FAULT at step {cur_step}: PC=0x{:016x} VA=0x{:016x} PA=0x{pa:016x} size={size} val=0x{val:016x}",
                        cpu.pc,
                        cpu.last_mem_va
                    );
                }
                other => {
                    eprintln!(
                        "\nBOOT ERROR at step {cur_step}: PC=0x{:016x} VA=0x{:016x} err={other:?}",
                        cpu.pc,
                        cpu.last_mem_va
                    );
                }
            }
            return Err(ExitCode::FAILURE);
        }
        if let Some((cs, ch)) = first_char_inj {
            if bus.uart.tx_bytes > first_char_tx_baseline {
                eprintln!("[latency] char '{}' echo = {} insns (est {:.2}s @193572 ips)", ch as char, cur_step - cs, (cur_step - cs) as f64 / 193_572.0);
                first_char_inj = None;
            }
        }
        if cpu.el == 0 && cpu.sys.ttbr0_el1 != 0 {
            last_el0_ttbr0 = cpu.sys.ttbr0_el1;
        }
        if let Some(st) = bus.uart.take_pending_audio_start() {
            eprintln!(
                "\n[audio-start @ {cur_step}] buf=0x{:016x} len_va=0x{:016x} total_samples={}",
                st.buf_va, st.len_va, st.total_samples
            );
        }
        if let Some(req) = bus.uart.take_pending_audio() {
            let nbytes = (req.samples as usize) * 2;
            let mut pcm = vec![0u8; nbytes];
            let saved_ttbr0 = cpu.sys.ttbr0_el1;
            if cpu.sys.ttbr0_el1 == 0 && last_el0_ttbr0 != 0 {
                cpu.sys.ttbr0_el1 = last_el0_ttbr0;
            }
            let mut cached_vpn = u64::MAX;
            let mut cached_pfn = 0u64;
            let mut dma_ok = true;
            for (bi, slot) in pcm.iter_mut().enumerate() {
                let va = req.va.wrapping_add(bi as u64);
                let vpn = va & !0x3FFF;
                if vpn != cached_vpn {
                    let wr = match walk_s1(bus, &cpu.sys, vpn, AccessType::Read, true, false) {
                        Ok(r) => r,
                        Err(e) => {
                            eprintln!("\n[audio] DMA translate failed va=0x{va:016x} ttbr0=0x{:016x}: {e:?}", cpu.sys.ttbr0_el1);
                            dma_ok = false;
                            break;
                        }
                    };
                    cached_vpn = vpn;
                    cached_pfn = wr.pa & !0x3FFF;
                }
                let pa = cached_pfn | (va & 0x3FFF);
                *slot = match bus.ram.peek_u8(pa) {
                    Ok(v) => v,
                    Err(e) => {
                        eprintln!("\n[audio] DMA peek failed pa=0x{pa:016x}: {e:?}");
                        dma_ok = false;
                        break;
                    }
                };
            }
            cpu.sys.ttbr0_el1 = saved_ttbr0;
            if !dma_ok {
                return Err(ExitCode::FAILURE);
            }
            let got_fnv = pl011::fnv1a_32(&pcm);
            if got_fnv != req.fnv32 {
                eprintln!(
                    "\n[audio] FNV32 MISMATCH @ {cur_step}: va=0x{:016x} samples={} exp=0x{:08x} got=0x{:08x}",
                    req.va, req.samples, req.fnv32, got_fnv
                );
                return Err(ExitCode::FAILURE);
            }
            audio_idx += 1;
            last_audio_samples = req.samples;
            last_audio_fnv32 = got_fnv;
            let dur_s = (req.samples as f64) / 8000.0;
            let cmd_insns = enter_inj.map(|es| cur_step.saturating_sub(es));
            if let Some(ci) = cmd_insns {
                let ips_per_s = (ci as f64) / dur_s.max(0.001);
                let s3_s_per_s = ips_per_s / 193_572.0;
                eprintln!(
                    "\n[audio #{audio_idx} @ {cur_step}] va=0x{:016x} samples={} ({dur_s:.3}s) fnv32=0x{got_fnv:08x} VERIFY=OK cmd_insns={ci} insns_per_audio_s={ips_per_s:.0} est_s3_s_per_s={s3_s_per_s:.2}s",
                    req.va, req.samples
                );
            } else {
                eprintln!(
                    "\n[audio #{audio_idx} @ {cur_step}] va=0x{:016x} samples={} ({dur_s:.3}s) fnv32=0x{got_fnv:08x} VERIFY=OK",
                    req.va, req.samples
                );
            }
            if let Some(dir) = wav_dir {
                let out_wav = dir.join(format!("audio_{audio_idx:02}.wav"));
                write_wav_file(&out_wav, &pcm, 8000);
                eprintln!("[audio #{audio_idx}] wrote {}", out_wav.display());
            }
        }
        let insns = cur_step;
        if checkpoint_interval > 0 && insns % checkpoint_interval == 0 {
            let chk = cpu.reg_checksum();
            checkpoints.push((insns, cpu.pc, chk));
            println!("CHK step={insns} pc=0x{:016x} chk=0x{chk:016x}", cpu.pc);
        }
        let _ = last_cmd_tx_len;
        let done = match stop_at {
            StopAt::Banner => bus.uart.banner_seen,
            StopAt::VmPage => bus.uart.vm_page_seen,
            StopAt::Bsd => bus.uart.bsd_copy_seen,
            StopAt::Hello => bus.uart.hello_seen,
            StopAt::Prompts(n) => bus.uart.prompt_count >= n,
        };
        if done {
            if idle_probe > 0 && idle_target.is_none() {
                idle_target = Some(insns + idle_probe);
                idle_start_vct = timer.peek_cntvct(cpu.insns);
                idle_start_tx = bus.uart.tx_bytes;
                eprintln!("[idle_probe] start @ {insns} vct={idle_start_vct} rx_pop={}", bus.uart.rx_popped);
            }
            if let Some(it) = idle_target {
                if insns < it {
                    continue;
                }
                let dvct = timer.peek_cntvct(cpu.insns).saturating_sub(idle_start_vct);
                let dtx = bus.uart.tx_bytes.saturating_sub(idle_start_tx);
                eprintln!(
                    "[idle_probe] end @ {insns} delta_insns={idle_probe} wf_count={idle_wfi_count} delta_vct={dvct} ({:.2}s virtual @62.5MHz) delta_tx={dtx}B",
                    dvct as f64 / 62_500_000.0
                );
            }
            let elapsed = t0.elapsed().as_secs_f64();
            let final_chk = cpu.reg_checksum();
            eprintln!("[boot] fiqs={fiq_count} prompts={} rx_popped={} idle_ff={idle_fast_forwards}", bus.uart.prompt_count, bus.uart.rx_popped);
            return Ok((insns, cpu.pc, final_chk, checkpoints, elapsed, recorded_inject, (audio_idx, last_audio_samples, last_audio_fnv32)));
        }
    }
    eprintln!("\nBOOT TIMEOUT: reached max_insns={max_insns} without target line (prompts={} rx_pop={})", bus.uart.prompt_count, bus.uart.rx_popped);
    Err(ExitCode::FAILURE)
}

fn run_check_opcodes(path: &PathBuf) -> ExitCode {
    let data = fs::read(path).expect("read opcodes file");
    let ram = FlatRam::new(0, 64 * 1024);
    let mut bus = VmAppleBus::new(ram, StdoutSink { bytes: Vec::new(), echo: false });
    let mut timer = VirtualTimer::default();
    let mut hvc = ZeroHvcHandler;
    let mut undef = Vec::new();
    let mut unsup_sys = Vec::new();
    let total = data.len() / 4;
    for i in 0..total {
        let op = u32::from_le_bytes(data[i * 4..i * 4 + 4].try_into().unwrap());
        let mut cpu = Cpu::new();
        cpu.pc = 0x1000;
        cpu.sp = 0x8000;
        cpu.x.fill(0x2000);
        match cpu.step_with_opcode(op, &mut bus, &mut timer, &mut hvc) {
            Err(StepError::Undefined { insn, .. }) => undef.push(insn),
            Err(StepError::UnsupportedSys { insn, .. }) => unsup_sys.push(insn),
            _ => {}
        }
    }
    println!("CHECK_OPCODES: total={total} undef={} unsup_sys={}", undef.len(), unsup_sys.len());
    for op in undef.iter().take(64) {
        println!("  UNDEF 0x{op:08x}");
    }
    for op in unsup_sys.iter().take(64) {
        println!("  UNSUP_SYS 0x{op:08x}");
    }
    if undef.is_empty() && unsup_sys.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn dump_sparse_ranges(ram: &SparseBootRam, out_path: &PathBuf) {
    let mut s = String::new();
    let base = ram.ram_base();
    let n = ram.page_count();
    let mut i = 0;
    while i < n {
        if !ram.is_page_allocated(i) {
            i += 1;
            continue;
        }
        let start = i;
        while i < n && ram.is_page_allocated(i) {
            i += 1;
        }
        let pa_s = base + (start as u64) * 0x4000;
        let pa_e = base + (i as u64) * 0x4000;
        s.push_str(&format!("0x{pa_s:08x} 0x{pa_e:08x} {} pages\n", i - start));
    }
    fs::write(out_path, s).expect("write dump-pages");
    println!("DUMPED_PAGES: {}", out_path.display());
}

fn run_boot(
    meas_dir: &PathBuf,
    max_insns: u64,
    sparse: bool,
    compressed: bool,
    hot_frames: usize,
    checkpoint_interval: u64,
    emit_config: Option<&PathBuf>,
    dump_pages: Option<&PathBuf>,
    sparse_pool_mb: usize,
    stop_at: StopAt,
    inject_events: &[(u64, Vec<u8>)],
    auto_cmds: &[Vec<u8>],
    auto_delay: u64,
    idle_probe: u64,
    idle_opt_after_prompt: u32,
    wav_dir: Option<&PathBuf>,
) -> ExitCode {
    let layout_txt = fs::read_to_string(meas_dir.join("layout.json")).expect("read layout.json");
    let ram_base = json_u64(&layout_txt, "ram_base");
    let ram_mb = json_u64(&layout_txt, "ram_mb");
    let ram_size = ram_mb * 1024 * 1024;
    let phys_base = json_u64(&layout_txt, "phys_base");
    let entry_pa = json_u64(&layout_txt, "kernel_entry_pa");
    let boot_args_pa = json_u64(&layout_txt, "boot_args_pa");
    let ro_ranges = parse_immutable_ro_ranges(&layout_txt);
    let img = fs::read(meas_dir.join("kernel_mem.bin")).expect("read kernel_mem.bin");

    let (insns, final_pc, final_chk, checkpoints, elapsed, recorded_inj, audio_info, io_r, io_w, tx_bytes, banner, vm_page, bsd_copy, hello) = if compressed {
        let mut psram_pool = vec![0u8; sparse_pool_mb * 1024 * 1024];
        let mut meta = Box::new(CompressedMeta::zeroed());
        let ram = CompressedSparseRam::new(ram_base, ram_size, phys_base, &img, &ro_ranges, &mut psram_pool, &mut meta, hot_frames);
        let mut bus = VmAppleBus::new(ram, StdoutSink { bytes: Vec::new(), echo: true });
        let Ok((insns, fpc, fchk, chks, el, rec, ainfo)) = boot_loop(&mut bus, entry_pa, boot_args_pa, max_insns, checkpoint_interval, stop_at, inject_events, auto_cmds, auto_delay, idle_probe, idle_opt_after_prompt, wav_dir) else {
            return ExitCode::FAILURE;
        };
        println!(
            "COMPRESSED RAM: hot={}/{}p comp={}p ({} B live, peak={} B = {}p, peak_total={}/{}p) cow={} z={}",
            bus.ram.hot_used,
            bus.ram.hot_cap,
            bus.ram.comp_count,
            bus.ram.live_comp_bytes,
            bus.ram.peak_comp_bytes,
            bus.ram.peak_comp_bytes.div_ceil(16384),
            bus.ram.peak_total_pages,
            bus.ram.pool_total_pages,
            bus.ram.cow_copies,
            bus.ram.zero_allocs
        );
        println!(
            "COMPRESSED SWAPS: evict={} (z={} fl={} cmp={} raw={}) reload={} (z={} fl={} dec={} raw={}) compactions={} verify_ok={}",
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
            bus.ram.verify_ok
        );
        let banner = bus.uart.banner_str().unwrap_or("").to_string();
        let vm_page = bus.uart.vm_page_str().unwrap_or("").to_string();
        let bsd_copy = bus.uart.bsd_copy_str().unwrap_or("").to_string();
        let hello = bus.uart.hello_str().unwrap_or("").to_string();
        (insns, fpc, fchk, chks, el, rec, ainfo, bus.io_reads, bus.io_writes, bus.uart.tx_bytes, banner, vm_page, bsd_copy, hello)
    } else if sparse {
        let mut psram_pool = vec![0u8; sparse_pool_mb * 1024 * 1024];
        let ram = SparseBootRam::new(ram_base, ram_size, phys_base, &img, &ro_ranges, &mut psram_pool);
        let mut bus = VmAppleBus::new(ram, StdoutSink { bytes: Vec::new(), echo: true });
        let Ok((insns, fpc, fchk, chks, el, rec, ainfo)) = boot_loop(&mut bus, entry_pa, boot_args_pa, max_insns, checkpoint_interval, stop_at, inject_events, auto_cmds, auto_delay, idle_probe, idle_opt_after_prompt, wav_dir) else {
            return ExitCode::FAILURE;
        };
        println!(
            "SPARSE RAM: allocated={}/512 S3 PSRAM pages (pool_max={}, {} KiB) cow_copies={} zero_allocs={} ro_ranges={}",
            bus.ram.allocated_slots,
            bus.ram.max_slots,
            (bus.ram.allocated_slots as usize) * 16,
            bus.ram.cow_copies,
            bus.ram.zero_allocs,
            ro_ranges.len()
        );
        if let Some(dp) = dump_pages {
            dump_sparse_ranges(&bus.ram, dp);
        }
        let banner = bus.uart.banner_str().unwrap_or("").to_string();
        let vm_page = bus.uart.vm_page_str().unwrap_or("").to_string();
        let bsd_copy = bus.uart.bsd_copy_str().unwrap_or("").to_string();
        let hello = bus.uart.hello_str().unwrap_or("").to_string();
        (insns, fpc, fchk, chks, el, rec, ainfo, bus.io_reads, bus.io_writes, bus.uart.tx_bytes, banner, vm_page, bsd_copy, hello)
    } else {
        let mut ram = FlatRam::new(ram_base, ram_size as usize);
        ram.load_at(phys_base, &img);
        let mut bus = VmAppleBus::new(ram, StdoutSink { bytes: Vec::new(), echo: true });
        let Ok((insns, fpc, fchk, chks, el, rec, ainfo)) = boot_loop(&mut bus, entry_pa, boot_args_pa, max_insns, checkpoint_interval, stop_at, inject_events, auto_cmds, auto_delay, idle_probe, idle_opt_after_prompt, wav_dir) else {
            return ExitCode::FAILURE;
        };
        let banner = bus.uart.banner_str().unwrap_or("").to_string();
        let vm_page = bus.uart.vm_page_str().unwrap_or("").to_string();
        let bsd_copy = bus.uart.bsd_copy_str().unwrap_or("").to_string();
        let hello = bus.uart.hello_str().unwrap_or("").to_string();
        (insns, fpc, fchk, chks, el, rec, ainfo, bus.io_reads, bus.io_writes, bus.uart.tx_bytes, banner, vm_page, bsd_copy, hello)
    };

    println!(
        "\nBOOT PASS (sparse={sparse}): insns={insns} elapsed={elapsed:.3}s speed={:.2} MIPS io_r={io_r} io_w={io_w} tx_bytes={tx_bytes}",
        (insns as f64) / elapsed / 1e6
    );
    println!("FINAL step={insns} pc=0x{final_pc:016x} chk=0x{final_chk:016x}");
    println!("BANNER: {banner}");
    if !vm_page.is_empty() {
        println!("VM_PAGE: {vm_page}");
    }
    if !bsd_copy.is_empty() {
        println!("BSD_COPY: {bsd_copy}");
    }
    if !hello.is_empty() {
        println!("HELLO: {hello}");
    }

    if let Some(out) = emit_config {
        let all_inj = if !inject_events.is_empty() { inject_events } else { &recorded_inj };
        let final_prompts = match stop_at {
            StopAt::Prompts(n) => n,
            _ => 0,
        };
        emit_s3_config(
            out,
            ram_base,
            ram_size,
            phys_base,
            &img,
            entry_pa,
            boot_args_pa,
            &ro_ranges,
            checkpoint_interval,
            &checkpoints,
            insns,
            final_pc,
            final_chk,
            if compressed { hot_frames } else { 0 },
            all_inj,
            final_prompts,
            audio_info,
        );
    }
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let mut mode = "";
    let mut meas_dir = PathBuf::from("third_party/meas/b_64m");
    let mut trace_path = PathBuf::from("third_party/meas/b_64m/qemu_trace.bin");
    let mut mask_pac = false;
    let mut sparse = false;
    let mut compressed = false;
    let mut hot_frames = 384usize;
    let mut max_insns = 20_000_000u64;
    let mut checkpoint_interval = 100_000u64;
    let mut emit_config: Option<PathBuf> = None;
    let mut dump_pages: Option<PathBuf> = None;
    let mut dump_sites: Option<PathBuf> = None;
    let mut check_opcodes_path: Option<PathBuf> = None;
    let mut sparse_pool_mb = 8usize;
    let mut stop_at = StopAt::Banner;
    let mut inject_events: Vec<(u64, Vec<u8>)> = Vec::new();
    let mut auto_cmds: Vec<Vec<u8>> = Vec::new();
    let mut auto_delay = 50_000u64;
    let mut idle_probe = 0u64;
    let mut idle_opt_after_prompt = 0u32;
    let mut wav_dir: Option<PathBuf> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--lockstep" => mode = "lockstep",
            "--boot" => mode = "boot",
            "--analyze-mem" => mode = "analyze_mem",
            "--check-opcodes" => { mode = "check_opcodes"; i += 1; check_opcodes_path = Some(PathBuf::from(&args[i])); }
            "--mask-pac" => mask_pac = true,
            "--sparse" => sparse = true,
            "--compressed" => compressed = true,
            "--hot-frames" => { i += 1; hot_frames = args[i].parse().unwrap(); }
            "--sparse-pool-mb" => { i += 1; sparse_pool_mb = args[i].parse().unwrap(); }
            "--meas-dir" => { i += 1; meas_dir = PathBuf::from(&args[i]); }
            "--trace" => { i += 1; trace_path = PathBuf::from(&args[i]); }
            "--max-insns" => { i += 1; max_insns = args[i].parse().unwrap(); }
            "--checkpoint-interval" => { i += 1; checkpoint_interval = args[i].parse().unwrap(); }
            "--emit-s3-config" => { i += 1; emit_config = Some(PathBuf::from(&args[i])); }
            "--dump-pages" => { i += 1; dump_pages = Some(PathBuf::from(&args[i])); }
            "--dump-sites" => { i += 1; dump_sites = Some(PathBuf::from(&args[i])); }
            "--stop-at" => {
                i += 1;
                stop_at = match args[i].as_str() {
                    "banner" => StopAt::Banner,
                    "vm_page" => StopAt::VmPage,
                    "bsd" => StopAt::Bsd,
                    "hello" => StopAt::Hello,
                    s if s.starts_with("prompts:") => StopAt::Prompts(s[8..].parse().unwrap()),
                    other => {
                        eprintln!("Unknown --stop-at value: {other} (expected banner|vm_page|bsd|hello|prompts:N)");
                        return ExitCode::FAILURE;
                    }
                };
            }
            "--inject" => {
                i += 1;
                let (st_s, text) = args[i].split_once(':').expect("--inject STEP:TEXT");
                let st: u64 = st_s.parse().unwrap();
                let unesc = text.replace("\\n", "\n").replace("\\r", "\r").into_bytes();
                inject_events.push((st, unesc));
            }
            "--auto-cmd" => {
                i += 1;
                let unesc = args[i].replace("\\n", "\n").replace("\\r", "\r").into_bytes();
                auto_cmds.push(unesc);
            }
            "--auto-delay" => { i += 1; auto_delay = args[i].parse().unwrap(); }
            "--idle-probe" => { i += 1; idle_probe = args[i].parse().unwrap(); }
            "--idle-opt-after-prompt" => { i += 1; idle_opt_after_prompt = args[i].parse().unwrap(); }
            "--wav-dir" => { i += 1; wav_dir = Some(PathBuf::from(&args[i])); }
            other => {
                eprintln!("Unknown arg: {other}");
                return ExitCode::FAILURE;
            }
        }
        i += 1;
    }

    match mode {
        "lockstep" => run_lockstep(&meas_dir, &trace_path, mask_pac, stop_at),
        "boot" => run_boot(&meas_dir, max_insns, sparse, compressed, hot_frames, checkpoint_interval, emit_config.as_ref(), dump_pages.as_ref(), sparse_pool_mb, stop_at, &inject_events, &auto_cmds, auto_delay, idle_probe, idle_opt_after_prompt, wav_dir.as_ref()),
        "analyze_mem" => run_analyze_mem(&meas_dir, max_insns, stop_at, dump_sites.as_ref()),
        "check_opcodes" => run_check_opcodes(check_opcodes_path.as_ref().unwrap()),
        _ => {
            eprintln!("Usage: esp32xnu-pc (--lockstep [--trace PATH] [--mask-pac] | --boot [--sparse] [--compressed] [--hot-frames N] [--sparse-pool-mb N] [--dump-pages PATH] [--checkpoint-interval N] [--emit-s3-config PATH] [--inject STEP:TEXT] [--auto-cmd TEXT] [--auto-delay N] [--idle-opt-after-prompt N] [--wav-dir DIR] [--max-insns N] | --analyze-mem [--dump-sites PATH] [--max-insns N] | --check-opcodes PATH) [--stop-at banner|vm_page|bsd|hello|prompts:N] [--meas-dir DIR]");
            ExitCode::FAILURE
        }
    }
}
