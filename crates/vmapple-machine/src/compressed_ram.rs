//! In-PSRAM LZ4-compressed sparse 16 KiB guest RAM (Plan A, no SD card).
//!
//! Copyright (c) 2026 haruka_apps. MIT License.
//!
//! Partitions the 8 MiB Octal PSRAM pool (512 × 16 KiB pages) into:
//! - Hot uncompressed frames: `0 .. hot_cap * 16384`
//! - Compacting LZ4 compressed arena: `hot_cap * 16384 .. (total_pages - 1) * 16384`
//! - Scratch buffer for LZ4 compression: final 16 KiB page
//!
//! Evicted LRU pages that are all-zero or identical to the Flash XIP image are
//! dropped (0 bytes stored). Other evicted pages are LZ4-compressed (or stored raw
//! if incompressible) along with a 64-bit FNV-1a checksum that is verified on every
//! reload (`MemFault::DecompressCorrupt` on mismatch).

use aarch64_core::MemFault;

use crate::lz4;
use crate::sparse_ram::{MAX_GUEST_PAGES, PAGE_SHIFT, PAGE_SIZE};
use crate::GuestRam;

const PAGE_MASK: usize = PAGE_SIZE - 1;

pub const MAX_HOT_FRAMES: usize = 512;
pub const MAX_COMP_ENTRIES: usize = 1024;

const STATE_UNALLOC: u16 = 0xFFFF;
const STATE_ZERO: u16 = 0xFFFE;
const STATE_FLASH: u16 = 0xFFFD;
const STATE_COMP_BASE: u16 = 0x8000;
const NONE_SLOT: u16 = u16::MAX;

#[derive(Clone, Copy)]
#[repr(C)]
pub struct CompEntry {
    pub checksum: u64,
    pub offset: u32,
    pub guest_page: u16,
    /// `0` = free, `1..=16383` = LZ4 compressed length, `16384` = raw uncompressed page.
    pub len: u16,
}

impl CompEntry {
    pub const fn empty() -> Self {
        Self {
            checksum: 0,
            offset: 0,
            guest_page: 0,
            len: 0,
        }
    }
}

/// Zero-initializable metadata (~31 KiB) separated so ESP32-S3 can place it
/// directly in `.bss` (`static mut`) with zero internal heap or stack pressure.
pub struct CompressedMeta {
    pub page_slot: [u16; MAX_GUEST_PAGES],
    pub hot_page: [u16; MAX_HOT_FRAMES],
    pub lru_prev: [u16; MAX_HOT_FRAMES],
    pub lru_next: [u16; MAX_HOT_FRAMES],
    pub comp_entries: [CompEntry; MAX_COMP_ENTRIES],
    pub lz4_hash: [u16; lz4::HASH_LEN],
}

impl CompressedMeta {
    /// Returns a zero-initialized instance suitable for `.bss` placement.
    /// `CompressedSparseRam::new` calls `reset()` before use.
    pub const fn zeroed() -> Self {
        Self {
            page_slot: [0; MAX_GUEST_PAGES],
            hot_page: [0; MAX_HOT_FRAMES],
            lru_prev: [0; MAX_HOT_FRAMES],
            lru_next: [0; MAX_HOT_FRAMES],
            comp_entries: [CompEntry::empty(); MAX_COMP_ENTRIES],
            lz4_hash: [0; lz4::HASH_LEN],
        }
    }

    pub fn reset(&mut self) {
        self.page_slot.fill(STATE_UNALLOC);
        self.hot_page.fill(NONE_SLOT);
        self.lru_prev.fill(NONE_SLOT);
        self.lru_next.fill(NONE_SLOT);
        self.comp_entries.fill(CompEntry::empty());
        self.lz4_hash.fill(0xFFFF);
    }
}

pub struct CompressedSparseRam<'a> {
    ram_base: u64,
    ram_size: u64,
    phys_base: u64,
    flash_img: &'a [u8],
    ro_ranges: &'a [(u64, u64)],
    psram_pool: &'a mut [u8],
    meta: &'a mut CompressedMeta,
    arena_base: usize,
    arena_cap: usize,
    arena_bump: usize,
    scratch_off: usize,
    lru_head: u16,
    lru_tail: u16,
    pub hot_cap: u16,
    pub hot_used: u16,
    pub pool_total_pages: u16,
    pub comp_count: u16,
    pub live_comp_bytes: usize,
    pub peak_comp_bytes: usize,
    pub peak_total_pages: u16,
    pub cow_copies: u32,
    pub zero_allocs: u32,
    pub evictions_total: u32,
    pub evict_zero: u32,
    pub evict_flash: u32,
    pub evict_comp: u32,
    pub evict_raw: u32,
    pub reloads_total: u32,
    pub reload_zero: u32,
    pub reload_flash: u32,
    pub reload_decomp: u32,
    pub reload_raw: u32,
    pub compactions: u32,
    pub verify_ok: u32,
}

impl<'a> CompressedSparseRam<'a> {
    pub fn new(
        ram_base: u64,
        ram_size: u64,
        phys_base: u64,
        flash_img: &'a [u8],
        ro_ranges: &'a [(u64, u64)],
        psram_pool: &'a mut [u8],
        meta: &'a mut CompressedMeta,
        hot_frames: usize,
    ) -> Self {
        let pool_total_pages = psram_pool.len() / PAGE_SIZE;
        assert!(pool_total_pages >= 4, "PSRAM pool too small");
        assert!(
            hot_frames >= 2 && hot_frames <= MAX_HOT_FRAMES && hot_frames + 2 <= pool_total_pages,
            "invalid hot_frames budget"
        );
        let need_pages = (ram_size as usize).div_ceil(PAGE_SIZE);
        assert!(
            need_pages <= MAX_GUEST_PAGES,
            "guest RAM exceeds MAX_GUEST_PAGES"
        );
        meta.reset();

        let arena_base = hot_frames * PAGE_SIZE;
        let scratch_off = (pool_total_pages - 1) * PAGE_SIZE;
        let arena_cap = scratch_off - arena_base;

        Self {
            ram_base,
            ram_size,
            phys_base,
            flash_img,
            ro_ranges,
            psram_pool,
            meta,
            arena_base,
            arena_cap,
            arena_bump: 0,
            scratch_off,
            lru_head: NONE_SLOT,
            lru_tail: NONE_SLOT,
            hot_cap: hot_frames as u16,
            hot_used: 0,
            pool_total_pages: pool_total_pages as u16,
            comp_count: 0,
            live_comp_bytes: 0,
            peak_comp_bytes: 0,
            peak_total_pages: 0,
            cow_copies: 0,
            zero_allocs: 0,
            evictions_total: 0,
            evict_zero: 0,
            evict_flash: 0,
            evict_comp: 0,
            evict_raw: 0,
            reloads_total: 0,
            reload_zero: 0,
            reload_flash: 0,
            reload_decomp: 0,
            reload_raw: 0,
            compactions: 0,
            verify_ok: 0,
        }
    }

    #[inline]
    pub fn is_ro(&self, pa: u64) -> bool {
        for &(start, end) in self.ro_ranges {
            if pa >= start && pa < end {
                return true;
            }
        }
        false
    }

    #[inline]
    fn check_bounds(&self, pa: u64, len: usize) -> Result<usize, MemFault> {
        if pa < self.ram_base {
            return Err(MemFault::BusError { pa });
        }
        let rel = pa - self.ram_base;
        let end = rel
            .checked_add(len as u64)
            .ok_or(MemFault::BusError { pa })?;
        if end > self.ram_size {
            return Err(MemFault::BusError { pa });
        }
        Ok(rel as usize)
    }

    #[inline]
    fn remove_lru(&mut self, slot: u16) {
        let i = slot as usize;
        let p = self.meta.lru_prev[i];
        let n = self.meta.lru_next[i];
        if p != NONE_SLOT {
            self.meta.lru_next[p as usize] = n;
        } else {
            self.lru_head = n;
        }
        if n != NONE_SLOT {
            self.meta.lru_prev[n as usize] = p;
        } else {
            self.lru_tail = p;
        }
        self.meta.lru_prev[i] = NONE_SLOT;
        self.meta.lru_next[i] = NONE_SLOT;
    }

    #[inline]
    fn push_front(&mut self, slot: u16) {
        let i = slot as usize;
        self.meta.lru_prev[i] = NONE_SLOT;
        self.meta.lru_next[i] = self.lru_head;
        if self.lru_head != NONE_SLOT {
            self.meta.lru_prev[self.lru_head as usize] = slot;
        } else {
            self.lru_tail = slot;
        }
        self.lru_head = slot;
    }

    #[inline]
    fn touch_hot(&mut self, slot: u16) {
        if self.lru_head != slot {
            self.remove_lru(slot);
            self.push_front(slot);
        }
    }

    #[inline]
    fn update_peaks(&mut self) {
        if self.live_comp_bytes > self.peak_comp_bytes {
            self.peak_comp_bytes = self.live_comp_bytes;
        }
        let comp_pages = self.live_comp_bytes.div_ceil(PAGE_SIZE);
        let tot = (self.hot_used as usize) + comp_pages;
        if tot > self.peak_total_pages as usize {
            self.peak_total_pages = tot as u16;
        }
    }

    fn page_matches_flash(&self, page_idx: usize, page: &[u8]) -> bool {
        let page_pa_s = self.ram_base + (page_idx as u64) * (PAGE_SIZE as u64);
        let page_pa_e = page_pa_s + (PAGE_SIZE as u64);
        let img_s = self.phys_base;
        let img_e = self.phys_base + (self.flash_img.len() as u64);
        if page_pa_s >= img_e || page_pa_e <= img_s {
            return false;
        }
        let copy_s = page_pa_s.max(img_s);
        let copy_e = page_pa_e.min(img_e);
        let p_s = (copy_s - page_pa_s) as usize;
        let p_e = (copy_e - page_pa_s) as usize;
        let f_s = (copy_s - img_s) as usize;
        let f_e = (copy_e - img_s) as usize;
        if page[p_s..p_e] != self.flash_img[f_s..f_e] {
            return false;
        }
        if p_s > 0 && !lz4::is_all_zero(&page[..p_s]) {
            return false;
        }
        if p_e < PAGE_SIZE && !lz4::is_all_zero(&page[p_e..]) {
            return false;
        }
        true
    }

    fn copy_from_flash_or_zero(&mut self, page_idx: usize, slot: u16) -> bool {
        let dst_off = (slot as usize) * PAGE_SIZE;
        let dst = &mut self.psram_pool[dst_off..dst_off + PAGE_SIZE];
        let page_pa_s = self.ram_base + (page_idx as u64) * (PAGE_SIZE as u64);
        let page_pa_e = page_pa_s + (PAGE_SIZE as u64);
        let img_s = self.phys_base;
        let img_e = self.phys_base + (self.flash_img.len() as u64);
        dst.fill(0);
        if page_pa_s < img_e && page_pa_e > img_s {
            let copy_s = page_pa_s.max(img_s);
            let copy_e = page_pa_e.min(img_e);
            let dst_s = (copy_s - page_pa_s) as usize;
            let src_s = (copy_s - img_s) as usize;
            let n = (copy_e - copy_s) as usize;
            dst[dst_s..dst_s + n].copy_from_slice(&self.flash_img[src_s..src_s + n]);
            true
        } else {
            false
        }
    }

    /// Compact all active entries in the compressed arena in ascending offset order.
    fn compact_arena(&mut self) {
        let mut active = [0u16; MAX_COMP_ENTRIES];
        let mut count = 0usize;
        for (i, e) in self.meta.comp_entries.iter().enumerate() {
            if e.len != 0 {
                active[count] = i as u16;
                count += 1;
            }
        }
        // Shell sort by entry.offset ascending (no recursion, no heap allocation).
        let mut gap = count / 2;
        while gap > 0 {
            for i in gap..count {
                let key = active[i];
                let key_off = self.meta.comp_entries[key as usize].offset;
                let mut j = i;
                while j >= gap && self.meta.comp_entries[active[j - gap] as usize].offset > key_off
                {
                    active[j] = active[j - gap];
                    j -= gap;
                }
                active[j] = key;
            }
            gap /= 2;
        }

        let mut dst = 0usize;
        let base = self.arena_base;
        for &idx in &active[..count] {
            let e = &mut self.meta.comp_entries[idx as usize];
            let old_off = e.offset as usize;
            let len = e.len as usize;
            if old_off != dst {
                self.psram_pool
                    .copy_within(base + old_off..base + old_off + len, base + dst);
                e.offset = dst as u32;
            }
            dst += len;
        }
        self.arena_bump = dst;
        self.compactions += 1;
    }

    fn alloc_comp_slot(&self) -> Option<usize> {
        self.meta.comp_entries.iter().position(|e| e.len == 0)
    }

    /// Acquire a free hot frame slot, evicting `lru_tail` if all hot frames are in use.
    fn acquire_hot_slot(&mut self, fault_pa: u64) -> Result<u16, MemFault> {
        if self.hot_used < self.hot_cap {
            let slot = self.hot_used;
            self.hot_used += 1;
            return Ok(slot);
        }

        let victim_slot = self.lru_tail;
        if victim_slot == NONE_SLOT {
            return Err(MemFault::BusError { pa: fault_pa });
        }
        self.remove_lru(victim_slot);
        let victim_page = self.meta.hot_page[victim_slot as usize] as usize;
        let src_off = (victim_slot as usize) * PAGE_SIZE;
        self.evictions_total += 1;

        let is_zero = lz4::is_all_zero(&self.psram_pool[src_off..src_off + PAGE_SIZE]);
        if is_zero {
            self.meta.page_slot[victim_page] = STATE_ZERO;
            self.evict_zero += 1;
            return Ok(victim_slot);
        }

        let is_flash =
            self.page_matches_flash(victim_page, &self.psram_pool[src_off..src_off + PAGE_SIZE]);
        if is_flash {
            self.meta.page_slot[victim_page] = STATE_FLASH;
            self.evict_flash += 1;
            return Ok(victim_slot);
        }

        let comp_idx = self
            .alloc_comp_slot()
            .ok_or(MemFault::BusError { pa: fault_pa })?;

        let checksum = lz4::page_hash64(&self.psram_pool[src_off..src_off + PAGE_SIZE]);

        // Compress victim hot frame into the reserved scratch page.
        let (stored_len, is_raw) = {
            let (before, after) = self.psram_pool.split_at_mut(self.scratch_off);
            let src = &before[src_off..src_off + PAGE_SIZE];
            let dst = &mut after[..PAGE_SIZE];
            match lz4::compress_block(src, dst, &mut self.meta.lz4_hash) {
                Some(n) if n < PAGE_SIZE => (n, false),
                _ => (PAGE_SIZE, true),
            }
        };

        if self.arena_bump + stored_len > self.arena_cap {
            self.compact_arena();
            if self.arena_bump + stored_len > self.arena_cap {
                return Err(MemFault::BusError { pa: fault_pa });
            }
        }

        let out_off = self.arena_base + self.arena_bump;
        if is_raw {
            self.psram_pool
                .copy_within(src_off..src_off + PAGE_SIZE, out_off);
            self.evict_raw += 1;
        } else {
            self.psram_pool
                .copy_within(self.scratch_off..self.scratch_off + stored_len, out_off);
            self.evict_comp += 1;
        }

        self.meta.comp_entries[comp_idx] = CompEntry {
            checksum,
            offset: self.arena_bump as u32,
            guest_page: victim_page as u16,
            len: stored_len as u16,
        };
        self.arena_bump += stored_len;
        self.live_comp_bytes += stored_len;
        self.comp_count += 1;
        self.meta.page_slot[victim_page] = STATE_COMP_BASE | (comp_idx as u16);

        Ok(victim_slot)
    }

    fn reload_compressed(&mut self, page_idx: usize, comp_idx: usize, fault_pa: u64) -> Result<u16, MemFault> {
        // Acquire a hot frame first; compaction may update `comp_entries[comp_idx].offset`.
        let slot = self.acquire_hot_slot(fault_pa)?;
        let entry = self.meta.comp_entries[comp_idx];
        debug_assert_eq!(entry.guest_page as usize, page_idx);
        debug_assert!(entry.len > 0 && (entry.len as usize) <= PAGE_SIZE);

        let src_start = self.arena_base + (entry.offset as usize);
        let len = entry.len as usize;
        let dst_start = (slot as usize) * PAGE_SIZE;

        if len == PAGE_SIZE {
            self.psram_pool
                .copy_within(src_start..src_start + PAGE_SIZE, dst_start);
            self.reload_raw += 1;
        } else {
            let (low, high) = self.psram_pool.split_at_mut(self.arena_base);
            let dst = &mut low[dst_start..dst_start + PAGE_SIZE];
            let src = &high[(entry.offset as usize)..(entry.offset as usize) + len];
            let out_n = lz4::decompress_block(src, dst).map_err(|_| MemFault::DecompressCorrupt {
                pa: fault_pa,
                expected: entry.checksum,
                got: 0,
            })?;
            if out_n != PAGE_SIZE {
                return Err(MemFault::DecompressCorrupt {
                    pa: fault_pa,
                    expected: entry.checksum,
                    got: out_n as u64,
                });
            }
            self.reload_decomp += 1;
        }

        let got = lz4::page_hash64(&self.psram_pool[dst_start..dst_start + PAGE_SIZE]);
        if got != entry.checksum {
            return Err(MemFault::DecompressCorrupt {
                pa: fault_pa,
                expected: entry.checksum,
                got,
            });
        }
        self.verify_ok += 1;
        self.reloads_total += 1;

        self.meta.comp_entries[comp_idx] = CompEntry::empty();
        self.live_comp_bytes -= len;
        self.comp_count -= 1;

        self.meta.page_slot[page_idx] = slot;
        self.meta.hot_page[slot as usize] = page_idx as u16;
        self.push_front(slot);
        self.update_peaks();
        Ok(slot)
    }

    #[inline]
    fn ensure_writable_slot(&mut self, page_idx: usize, fault_pa: u64) -> Result<u16, MemFault> {
        let cur = self.meta.page_slot[page_idx];
        if cur < self.hot_cap {
            self.touch_hot(cur);
            return Ok(cur);
        }
        if cur == STATE_UNALLOC {
            let slot = self.acquire_hot_slot(fault_pa)?;
            if self.copy_from_flash_or_zero(page_idx, slot) {
                self.cow_copies += 1;
            } else {
                self.zero_allocs += 1;
            }
            self.meta.page_slot[page_idx] = slot;
            self.meta.hot_page[slot as usize] = page_idx as u16;
            self.push_front(slot);
            self.update_peaks();
            return Ok(slot);
        }
        if cur == STATE_ZERO {
            let slot = self.acquire_hot_slot(fault_pa)?;
            let dst_off = (slot as usize) * PAGE_SIZE;
            self.psram_pool[dst_off..dst_off + PAGE_SIZE].fill(0);
            self.meta.page_slot[page_idx] = slot;
            self.meta.hot_page[slot as usize] = page_idx as u16;
            self.push_front(slot);
            self.reloads_total += 1;
            self.reload_zero += 1;
            self.update_peaks();
            return Ok(slot);
        }
        if cur == STATE_FLASH {
            let slot = self.acquire_hot_slot(fault_pa)?;
            self.copy_from_flash_or_zero(page_idx, slot);
            self.meta.page_slot[page_idx] = slot;
            self.meta.hot_page[slot as usize] = page_idx as u16;
            self.push_front(slot);
            self.reloads_total += 1;
            self.reload_flash += 1;
            self.update_peaks();
            return Ok(slot);
        }
        let comp_idx = (cur & 0x7FFF) as usize;
        self.reload_compressed(page_idx, comp_idx, fault_pa)
    }

    #[inline]
    fn read_in_page(
        &mut self,
        page_idx: usize,
        page_off: usize,
        pa: u64,
        out: &mut [u8],
    ) -> Result<(), MemFault> {
        let len = out.len();
        let cur = self.meta.page_slot[page_idx];
        if cur < self.hot_cap {
            self.touch_hot(cur);
            let src_off = (cur as usize) * PAGE_SIZE + page_off;
            out.copy_from_slice(&self.psram_pool[src_off..src_off + len]);
            return Ok(());
        }
        if cur == STATE_ZERO {
            out.fill(0);
            return Ok(());
        }
        if cur == STATE_UNALLOC || cur == STATE_FLASH {
            let img_end = self.phys_base + (self.flash_img.len() as u64);
            if pa >= self.phys_base && pa + (len as u64) <= img_end {
                let src_off = (pa - self.phys_base) as usize;
                out.copy_from_slice(&self.flash_img[src_off..src_off + len]);
                return Ok(());
            }
            out.fill(0);
            if pa < img_end && pa + (len as u64) > self.phys_base {
                let copy_s = pa.max(self.phys_base);
                let copy_e = (pa + len as u64).min(img_end);
                let dst_s = (copy_s - pa) as usize;
                let src_s = (copy_s - self.phys_base) as usize;
                let n = (copy_e - copy_s) as usize;
                out[dst_s..dst_s + n].copy_from_slice(&self.flash_img[src_s..src_s + n]);
            }
            return Ok(());
        }
        let comp_idx = (cur & 0x7FFF) as usize;
        let slot = self.reload_compressed(page_idx, comp_idx, pa)?;
        let src_off = (slot as usize) * PAGE_SIZE + page_off;
        out.copy_from_slice(&self.psram_pool[src_off..src_off + len]);
        Ok(())
    }

    #[inline]
    fn read_bytes(&mut self, pa: u64, out: &mut [u8]) -> Result<(), MemFault> {
        let rel = self.check_bounds(pa, out.len())?;
        let page_off = rel & PAGE_MASK;
        if page_off + out.len() <= PAGE_SIZE {
            return self.read_in_page(rel >> PAGE_SHIFT, page_off, pa, out);
        }
        for (i, byte) in out.iter_mut().enumerate() {
            let bpa = pa + i as u64;
            let brel = rel + i;
            let mut tmp = [0u8; 1];
            self.read_in_page(brel >> PAGE_SHIFT, brel & PAGE_MASK, bpa, &mut tmp)?;
            *byte = tmp[0];
        }
        Ok(())
    }

    #[inline]
    fn write_bytes(&mut self, pa: u64, data: &[u8], full_val: u64) -> Result<(), MemFault> {
        let len = data.len();
        let rel = self.check_bounds(pa, len)?;
        for i in 0..len {
            let bpa = pa + i as u64;
            if self.is_ro(bpa) {
                return Err(MemFault::ReadOnlyWrite {
                    pa: bpa,
                    size: len as u8,
                    val: full_val,
                });
            }
        }
        let page_off = rel & PAGE_MASK;
        if page_off + len <= PAGE_SIZE {
            let slot = self.ensure_writable_slot(rel >> PAGE_SHIFT, pa)?;
            let dst_off = (slot as usize) * PAGE_SIZE + page_off;
            self.psram_pool[dst_off..dst_off + len].copy_from_slice(data);
            return Ok(());
        }
        for (i, &b) in data.iter().enumerate() {
            let bpa = pa + i as u64;
            let brel = rel + i;
            let slot = self.ensure_writable_slot(brel >> PAGE_SHIFT, bpa)?;
            let dst_off = (slot as usize) * PAGE_SIZE + (brel & PAGE_MASK);
            self.psram_pool[dst_off] = b;
        }
        Ok(())
    }

    /// Corrupt one byte inside the first active compressed entry (for testing only).
    #[cfg(test)]
    pub fn flip_first_compressed_byte_for_test(&mut self) -> Option<u16> {
        for e in &self.meta.comp_entries {
            if e.len > 0 {
                let off = self.arena_base + (e.offset as usize) + (e.len as usize) / 2;
                self.psram_pool[off] ^= 0x01;
                return Some(e.guest_page);
            }
        }
        None
    }
}

impl<'a> GuestRam for CompressedSparseRam<'a> {
    #[inline]
    fn read_u8(&mut self, pa: u64) -> Result<u8, MemFault> {
        let mut b = [0u8; 1];
        self.read_bytes(pa, &mut b)?;
        Ok(b[0])
    }

    /// Read a byte without updating LRU order for hot frames (audio DMA peek).
    #[inline]
    fn peek_u8(&mut self, pa: u64) -> Result<u8, MemFault> {
        let rel = self.check_bounds(pa, 1)?;
        let page_idx = rel >> PAGE_SHIFT;
        let page_off = rel & PAGE_MASK;
        let cur = self.meta.page_slot[page_idx];
        if cur < self.hot_cap {
            return Ok(self.psram_pool[(cur as usize) * PAGE_SIZE + page_off]);
        }
        if cur == STATE_ZERO {
            return Ok(0);
        }
        if cur == STATE_UNALLOC || cur == STATE_FLASH {
            let img_end = self.phys_base + (self.flash_img.len() as u64);
            if pa >= self.phys_base && pa < img_end {
                return Ok(self.flash_img[(pa - self.phys_base) as usize]);
            }
            return Ok(0);
        }
        self.read_u8(pa)
    }

    #[inline]
    fn read_u16(&mut self, pa: u64) -> Result<u16, MemFault> {
        let mut b = [0u8; 2];
        self.read_bytes(pa, &mut b)?;
        Ok(u16::from_le_bytes(b))
    }

    #[inline]
    fn read_u32(&mut self, pa: u64) -> Result<u32, MemFault> {
        let mut b = [0u8; 4];
        self.read_bytes(pa, &mut b)?;
        Ok(u32::from_le_bytes(b))
    }

    #[inline]
    fn read_u64(&mut self, pa: u64) -> Result<u64, MemFault> {
        let mut b = [0u8; 8];
        self.read_bytes(pa, &mut b)?;
        Ok(u64::from_le_bytes(b))
    }

    #[inline]
    fn write_u8(&mut self, pa: u64, val: u8) -> Result<(), MemFault> {
        self.write_bytes(pa, &[val], val as u64)
    }

    #[inline]
    fn write_u16(&mut self, pa: u64, val: u16) -> Result<(), MemFault> {
        self.write_bytes(pa, &val.to_le_bytes(), val as u64)
    }

    #[inline]
    fn write_u32(&mut self, pa: u64, val: u32) -> Result<(), MemFault> {
        self.write_bytes(pa, &val.to_le_bytes(), val as u64)
    }

    #[inline]
    fn write_u64(&mut self, pa: u64, val: u64) -> Result<(), MemFault> {
        self.write_bytes(pa, &val.to_le_bytes(), val)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::boxed::Box;
    use std::vec;

    use super::*;

    #[test]
    fn compressed_ram_evict_zero_flash_and_reload() {
        let mut flash = vec![0u8; PAGE_SIZE * 2];
        flash[0x10..0x18].copy_from_slice(&0x1122_3344_5566_7788u64.to_le_bytes());
        let ro = [];
        // 8 pages total: 2 hot frames, 5 arena pages, 1 scratch page.
        let mut pool = vec![0u8; PAGE_SIZE * 8];
        let mut meta = Box::new(CompressedMeta::zeroed());
        let mut ram =
            CompressedSparseRam::new(0x4000_0000, 0x0010_0000, 0x4000_0000, &flash, &ro, &mut pool, &mut meta, 2);

        // Page 0: modify then restore identical to Flash.
        ram.write_u64(0x4000_0010, 0xDEAD_BEEF).unwrap();
        ram.write_u64(0x4000_0010, 0x1122_3344_5566_7788).unwrap();
        // Page 2: write then zero out.
        ram.write_u64(0x4000_8000, 0xAAAA).unwrap();
        ram.write_u64(0x4000_8000, 0).unwrap();
        // Page 3 & Page 4: force evictions of Page 0 (Flash-same) and Page 2 (Zero).
        ram.write_u64(0x4000_C000, 0xCAFE_0001).unwrap();
        ram.write_u64(0x4001_0000, 0xCAFE_0002).unwrap();

        assert_eq!(ram.evict_flash, 1);
        assert_eq!(ram.evict_zero, 1);
        assert_eq!(ram.evict_comp, 0);
        // Reads from Flash-same and Zero bypass reloading hot frames.
        assert_eq!(ram.read_u64(0x4000_0010).unwrap(), 0x1122_3344_5566_7788);
        assert_eq!(ram.read_u64(0x4000_8000).unwrap(), 0);
        assert_eq!(ram.reloads_total, 0);
        assert_eq!(ram.read_u64(0x4000_C000).unwrap(), 0xCAFE_0001);
        assert_eq!(ram.read_u64(0x4001_0000).unwrap(), 0xCAFE_0002);
    }

    #[test]
    fn compressed_ram_compaction_and_cross_page() {
        let flash = vec![0u8; PAGE_SIZE];
        let ro = [(0x4000_0000, 0x4000_4000)];
        // 5 pages total: 2 hot frames, 2 arena pages (32 KiB), 1 scratch page.
        let mut pool = vec![0u8; PAGE_SIZE * 5];
        let mut meta = Box::new(CompressedMeta::zeroed());
        let mut ram =
            CompressedSparseRam::new(0x4000_0000, 0x0040_0000, 0x4000_0000, &flash, &ro, &mut pool, &mut meta, 2);

        // RO write must fault before touching any slot.
        assert!(matches!(
            ram.write_u32(0x4000_0004, 1),
            Err(MemFault::ReadOnlyWrite { .. })
        ));

        // Write 16 distinct compressible pages repeatedly -> triggers evictions, reloads, & compactions.
        for round in 0..4u64 {
            for p in 1..=16u64 {
                let base = 0x4000_0000 + p * PAGE_SIZE as u64;
                for off in (0..PAGE_SIZE as u64).step_by(64) {
                    ram.write_u64(base + off, (p + round).wrapping_mul(0x1000_0001) ^ off).unwrap();
                }
            }
            // Read them all back to force reloads & fragmentation.
            for p in 1..=16u64 {
                let base = 0x4000_0000 + p * PAGE_SIZE as u64;
                for off in (0..PAGE_SIZE as u64).step_by(64) {
                    assert_eq!(
                        ram.read_u64(base + off).unwrap(),
                        (p + round).wrapping_mul(0x1000_0001) ^ off
                    );
                }
            }
        }
        assert!(ram.evict_comp > 0);
        assert!(ram.reload_decomp > 0);
        assert!(ram.compactions > 0);
        assert_eq!(ram.verify_ok, ram.reload_decomp + ram.reload_raw);

        // Cross-page unaligned write/read spanning two compressed/hot pages.
        let cross_pa = 0x4000_0000 + 2 * PAGE_SIZE as u64 - 3;
        let val = 0x0123_4567_89AB_CDEFu64;
        ram.write_u64(cross_pa, val).unwrap();
        assert_eq!(ram.read_u64(cross_pa).unwrap(), val);
    }

    #[test]
    fn compressed_ram_detects_bit_flip_corruption() {
        let flash = vec![0u8; PAGE_SIZE];
        let mut pool = vec![0u8; PAGE_SIZE * 8];
        let mut meta = Box::new(CompressedMeta::zeroed());
        let mut ram =
            CompressedSparseRam::new(0x4000_0000, 0x0010_0000, 0x4000_0000, &flash, &[], &mut pool, &mut meta, 2);

        // Create compressible non-zero data across 3 pages to evict page 1.
        for p in 1..=3u64 {
            let base = 0x4000_0000 + p * PAGE_SIZE as u64;
            for off in (0..1024u64).step_by(8) {
                ram.write_u64(base + off, 0x1111_2222_3333_0000 | p).unwrap();
            }
        }
        let corrupted_page = ram.flip_first_compressed_byte_for_test().expect("must have compressed page");
        let fault_pa = 0x4000_0000 + (corrupted_page as u64) * PAGE_SIZE as u64;
        assert!(matches!(
            ram.read_u64(fault_pa),
            Err(MemFault::DecompressCorrupt { .. })
        ));
    }
}
