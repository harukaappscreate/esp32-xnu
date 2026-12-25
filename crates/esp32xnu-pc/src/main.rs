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
use vmapple_machine::pl011::Pl011Sink;
use vmapple_machine::{GuestRam, SparseBootRam, VmAppleBus};

const TRACE_REC_SIZE: usize = 272;
/// Compare NZCV | PAN | DAIF | EL | SPSel only.
/// Not compared: SSBS (bit 12), UAO (23), DIT (24), TCO (25), and the transient BTI BTYPE bits [11:10].
const PSTATE_MASK: u32 = 0xF040_03CF;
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

        if let Err(err) = cpu.step_with_opcode(cur.opcode, &mut bus, &mut timer, &mut hvc) {
            eprintln!("=== EXEC ERROR at step {steps}: PC=0x{:016x} opcode=0x{:08x} err={err:?} ===", cur.pc, cur.opcode);
            dump_mismatch(steps, &cur, &next, cpu.pc, cpu.sp, cpu.pstate(), &cpu.x, mask_pac);
            return ExitCode::FAILURE;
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
        // In QEMU TCG, `next` may jump to VBAR_EL1+0x100/0x300 right AFTER `cur` (e.g. msr DAIFClr).
        if cpu.sys.vbar_el1 != 0
            && cpu.pc != next.pc
            && (next.pc == cpu.sys.vbar_el1.wrapping_add(0x100)
                || next.pc == cpu.sys.vbar_el1.wrapping_add(0x300))
        {
            if (cpu.sys.daif & 0x40) != 0 {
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
        "LOCKSTEP PASS: {steps} / {denom} instructions matched 100% (mask_pac={mask_pac}, pac_masked_diffs={pac_masked_diffs}, pacga_synced={pacga_synced}, fiqs={lockstep_fiqs}) in {elapsed:.3}s ({:.2} MIPS)",
        (steps as f64) / elapsed / 1e6
    );
    if let Some(banner) = bus.uart.banner_str() {
        println!("BANNER: {banner}");
    } else {
        eprintln!("WARNING: banner line not observed on PL011!");
        return ExitCode::FAILURE;
    }
    if stop_at == StopAt::VmPage || stop_at == StopAt::Bsd {
        if let Some(vm_page) = bus.uart.vm_page_str() {
            println!("VM_PAGE: {vm_page}");
        } else {
            eprintln!("WARNING: vm_page_bootstrap line not observed on PL011!");
            return ExitCode::FAILURE;
        }
    }
    if stop_at == StopAt::Bsd {
        if let Some(bsd_copy) = bus.uart.bsd_copy_str() {
            println!("BSD_COPY: {bsd_copy}");
        } else {
            eprintln!("WARNING: Copyright (c) 1982 line not observed on PL011!");
            return ExitCode::FAILURE;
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

    fs::write(out_path, s).expect("write s3 config");
    println!("EMITTED S3 CONFIG: {} ({} RO ranges, {} checkpoints)", out_path.display(), ro_ranges.len(), checkpoints.len());
}

fn boot_loop<M: GuestRam>(
    bus: &mut VmAppleBus<M, StdoutSink>,
    entry_pa: u64,
    boot_args_pa: u64,
    max_insns: u64,
    checkpoint_interval: u64,
    stop_at: StopAt,
) -> Result<(u64, u64, u64, Vec<(u64, u64, u64)>, f64), ExitCode> {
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

    let t0 = Instant::now();
    let mut fiq_count = 0u64;
    for step in 0..max_insns {
        let fiq = bus.fiq_pending(&cpu.sys, timer.peek_cntvct(cpu.insns));
        if cpu.maybe_take_fiq(fiq) {
            fiq_count += 1;
        }
        if let Err(err) = cpu.step(bus, &mut timer, &mut hvc) {
            match err {
                StepError::Memory(MemFault::ReadOnlyWrite { pa, size, val }) => {
                    eprintln!(
                        "\nBOOT RO WRITE FAULT at step {}: PC=0x{:016x} VA=0x{:016x} PA=0x{pa:016x} size={size} val=0x{val:016x}",
                        step + 1,
                        cpu.pc,
                        cpu.last_mem_va
                    );
                }
                other => {
                    eprintln!(
                        "\nBOOT ERROR at step {}: PC=0x{:016x} VA=0x{:016x} err={other:?}",
                        step + 1,
                        cpu.pc,
                        cpu.last_mem_va
                    );
                }
            }
            return Err(ExitCode::FAILURE);
        }
        let insns = step + 1;
        if checkpoint_interval > 0 && insns % checkpoint_interval == 0 {
            let chk = cpu.reg_checksum();
            checkpoints.push((insns, cpu.pc, chk));
            println!("CHK step={insns} pc=0x{:016x} chk=0x{chk:016x}", cpu.pc);
        }
        let done = match stop_at {
            StopAt::Banner => bus.uart.banner_seen,
            StopAt::VmPage => bus.uart.vm_page_seen,
            StopAt::Bsd => bus.uart.bsd_copy_seen,
        };
        if done {
            let elapsed = t0.elapsed().as_secs_f64();
            let final_chk = cpu.reg_checksum();
            eprintln!("[boot] fiqs={fiq_count}");
            return Ok((insns, cpu.pc, final_chk, checkpoints, elapsed));
        }
    }
    eprintln!("\nBOOT TIMEOUT: reached max_insns={max_insns} without target line");
    Err(ExitCode::FAILURE)
}

fn run_boot(
    meas_dir: &PathBuf,
    max_insns: u64,
    sparse: bool,
    checkpoint_interval: u64,
    emit_config: Option<&PathBuf>,
    stop_at: StopAt,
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

    let (insns, final_pc, final_chk, checkpoints, elapsed, io_r, io_w, tx_bytes, banner, vm_page, bsd_copy) = if sparse {
        let mut psram_pool = vec![0u8; 8 * 1024 * 1024];
        let ram = SparseBootRam::new(ram_base, ram_size, phys_base, &img, &ro_ranges, &mut psram_pool);
        let mut bus = VmAppleBus::new(ram, StdoutSink { bytes: Vec::new(), echo: true });
        let Ok((insns, fpc, fchk, chks, el)) = boot_loop(&mut bus, entry_pa, boot_args_pa, max_insns, checkpoint_interval, stop_at) else {
            return ExitCode::FAILURE;
        };
        println!(
            "SPARSE RAM: allocated={}/{} pages ({} KiB) cow_copies={} zero_allocs={} ro_ranges={}",
            bus.ram.allocated_slots,
            bus.ram.max_slots,
            (bus.ram.allocated_slots as usize) * 16,
            bus.ram.cow_copies,
            bus.ram.zero_allocs,
            ro_ranges.len()
        );
        let banner = bus.uart.banner_str().unwrap_or("").to_string();
        let vm_page = bus.uart.vm_page_str().unwrap_or("").to_string();
        let bsd_copy = bus.uart.bsd_copy_str().unwrap_or("").to_string();
        (insns, fpc, fchk, chks, el, bus.io_reads, bus.io_writes, bus.uart.tx_bytes, banner, vm_page, bsd_copy)
    } else {
        let mut ram = FlatRam::new(ram_base, ram_size as usize);
        ram.load_at(phys_base, &img);
        let mut bus = VmAppleBus::new(ram, StdoutSink { bytes: Vec::new(), echo: true });
        let Ok((insns, fpc, fchk, chks, el)) = boot_loop(&mut bus, entry_pa, boot_args_pa, max_insns, checkpoint_interval, stop_at) else {
            return ExitCode::FAILURE;
        };
        let banner = bus.uart.banner_str().unwrap_or("").to_string();
        let vm_page = bus.uart.vm_page_str().unwrap_or("").to_string();
        let bsd_copy = bus.uart.bsd_copy_str().unwrap_or("").to_string();
        (insns, fpc, fchk, chks, el, bus.io_reads, bus.io_writes, bus.uart.tx_bytes, banner, vm_page, bsd_copy)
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

    if let Some(out) = emit_config {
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
    let mut max_insns = 20_000_000u64;
    let mut checkpoint_interval = 100_000u64;
    let mut emit_config: Option<PathBuf> = None;
    let mut stop_at = StopAt::Banner;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--lockstep" => mode = "lockstep",
            "--boot" => mode = "boot",
            "--mask-pac" => mask_pac = true,
            "--sparse" => sparse = true,
            "--meas-dir" => { i += 1; meas_dir = PathBuf::from(&args[i]); }
            "--trace" => { i += 1; trace_path = PathBuf::from(&args[i]); }
            "--max-insns" => { i += 1; max_insns = args[i].parse().unwrap(); }
            "--checkpoint-interval" => { i += 1; checkpoint_interval = args[i].parse().unwrap(); }
            "--emit-s3-config" => { i += 1; emit_config = Some(PathBuf::from(&args[i])); }
            "--stop-at" => {
                i += 1;
                stop_at = match args[i].as_str() {
                    "banner" => StopAt::Banner,
                    "vm_page" => StopAt::VmPage,
                    "bsd" => StopAt::Bsd,
                    other => {
                        eprintln!("Unknown --stop-at value: {other} (expected banner|vm_page|bsd)");
                        return ExitCode::FAILURE;
                    }
                };
            }
            other => {
                eprintln!("Unknown arg: {other}");
                return ExitCode::FAILURE;
            }
        }
        i += 1;
    }

    match mode {
        "lockstep" => run_lockstep(&meas_dir, &trace_path, mask_pac, stop_at),
        "boot" => run_boot(&meas_dir, max_insns, sparse, checkpoint_interval, emit_config.as_ref(), stop_at),
        _ => {
            eprintln!("Usage: esp32xnu-pc (--lockstep [--trace PATH] [--mask-pac] | --boot [--sparse] [--checkpoint-interval N] [--emit-s3-config PATH] [--max-insns N]) [--stop-at banner|vm_page|bsd] [--meas-dir DIR]");
            ExitCode::FAILURE
        }
    }
}
