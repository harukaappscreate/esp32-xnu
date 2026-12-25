#!/usr/bin/env python3
"""Pack a built XNU Mach-O kernel for QEMU virt (Target A or Target B).

Copyright (c) 2026 haruka_apps. MIT License.

The Apple device tree writer (AdtNode, build_adt) and the default boot arguments are
adapted from tools/adt/adt.py of elkir0/darwintv (MIT):
Copyright (c) 2026 DarwinTV contributors. See LICENSES/DarwinTV-MIT.txt.

Numeric constants and field layouts follow these files of Apple's XNU (no code copied):
EXTERNAL_HEADERS/mach-o/loader.h, EXTERNAL_HEADERS/mach-o/fixup-chains.h,
pexpert/pexpert/arm64/boot.h and pexpert/pexpert/device_tree.h.

Produces:
  - stub.bin        : minimal AArch64 EL2->EL1 boot stub loaded at 0x4000_0000
  - kernel_mem.bin  : flat RAM image loaded at phys_base (kernel + ADT + boot_args)
  - layout.json     : addresses and read-only segment ranges for measurement
"""

from __future__ import annotations

import argparse
import json
import os
import struct
import subprocess
import tempfile
from dataclasses import dataclass, field
from pathlib import Path

MH_MAGIC_64 = 0xFEEDFACF
LC_SEGMENT_64 = 0x19
LC_UNIXTHREAD = 0x5
LC_DYLD_CHAINED_FIXUPS = 0x80000034
VM_PROT_READ = 0x1
VM_PROT_WRITE = 0x2
VM_PROT_EXEC = 0x4
S_ZEROFILL = 0x1

DYLD_CHAINED_PTR_ARM64E_KERNEL = 7
DYLD_CHAINED_PTR_START_NONE = 0xFFFF
DYLD_CHAINED_PTR_START_MULTI = 0x8000

ARM64_NOP = 0xD503201F
PAC_HINT_INSNS = frozenset({
    0xD503211F,  # pacia1716
    0xD503215F,  # pacib1716
    0xD503219F,  # autia1716
    0xD50321DF,  # autib1716
    0xD503231F,  # paciaz
    0xD503233F,  # paciasp
    0xD503235F,  # pacibz
    0xD503237F,  # pacibsp
    0xD503239F,  # autiaz
    0xD50323BF,  # autiasp
    0xD50323DF,  # autibz
    0xD50323FF,  # autibsp
    0xD50320FF,  # xpaclri
})

PAGE_16K = 0x4000
BLOCK_32M = 0x02000000

QEMU_RAM_BASE = 0x40000000
QEMU_SOC_BASE = 0x08000000
QEMU_SOC_SIZE = 0x02000000
QEMU_PL011_OFFSET = 0x01000000  # 0x0900_0000
QEMU_GICD_OFFSET = 0x00000000   # 0x0800_0000
QEMU_GICC_OFFSET = 0x00010000   # 0x0801_0000 (GICv2)
QEMU_GICR_OFFSET = 0x000A0000   # 0x080A_0000 (GICv3)
QEMU_GICR_SIZE = 0x00F60000
PANIC_REGION_SIZE = 1024 * 1024  # 1 MiB /pram for Target B

STUB_CONFIG_OFF = 0x0200


@dataclass
class AdtNode:
    name: str
    props: list[tuple[str, bytes]] = field(default_factory=list)
    children: list["AdtNode"] = field(default_factory=list)

    def prop(self, key: str, value: bytes | str | int) -> "AdtNode":
        if isinstance(value, str):
            data = value.encode("ascii") + b"\x00"
        elif isinstance(value, int):
            data = struct.pack("<I", value)
        else:
            data = value
        self.props.append((key, data))
        return self

    def child(self, name: str) -> "AdtNode":
        node = AdtNode(name)
        self.children.append(node)
        return node

    def build(self) -> bytes:
        all_props = [("name", self.name.encode("ascii") + b"\x00")] + self.props
        out = bytearray(struct.pack("<II", len(all_props), len(self.children)))
        for k, v in all_props:
            kb = k.encode("ascii")
            if len(kb) >= 32:
                raise ValueError(f"ADT property name too long: {k}")
            out.extend(kb.ljust(32, b"\x00"))
            out.extend(struct.pack("<I", len(v)))
            out.extend(v)
            pad = (4 - (len(v) % 4)) % 4
            out.extend(b"\x00" * pad)
        for ch in self.children:
            out.extend(ch.build())
        return bytes(out)


def u32(v: int) -> bytes:
    return struct.pack("<I", v)


def u64(v: int) -> bytes:
    return struct.pack("<Q", v)


def align_up(v: int, a: int) -> int:
    return (v + a - 1) & ~(a - 1)


def parse_macho_64(data: bytes):
    magic, _cputype, _cpusubtype, _filetype, ncmds, _sizeofcmds, _flags, _res = (
        struct.unpack_from("<IIIIIIII", data, 0)
    )
    if magic != MH_MAGIC_64:
        raise ValueError(f"Expected 64-bit Mach-O (got 0x{magic:08x})")

    segs = []
    exec_sections = []
    entry_pc = None
    chained_fixups = None
    off = 32
    for _ in range(ncmds):
        cmd, cmdsize = struct.unpack_from("<II", data, off)
        if cmd == LC_SEGMENT_64:
            segname = data[off + 8 : off + 24].split(b"\x00", 1)[0].decode("ascii", errors="replace")
            vmaddr, vmsize, fileoff, filesize, maxprot, initprot, nsects, _sflags = (
                struct.unpack_from("<QQQQIIII", data, off + 24)
            )
            if vmsize > 0 and vmaddr != 0:
                segs.append((segname, vmaddr, vmsize, fileoff, filesize, initprot, maxprot))
                if initprot & VM_PROT_EXEC:
                    soff = off + 72
                    for _s in range(nsects):
                        sectname = data[soff : soff + 16].split(b"\x00", 1)[0].decode("ascii", errors="replace")
                        saddr, ssize, _sfoff, _salign, _sreloff, _snreloc, sflags = (
                            struct.unpack_from("<QQIIIII", data, soff + 32)
                        )
                        if (sflags & 0xFF) != S_ZEROFILL and ssize >= 4:
                            exec_sections.append((segname, sectname, saddr, ssize))
                        soff += 80
        elif cmd == LC_UNIXTHREAD:
            # ARM_THREAD_STATE64: flavor(4), count(4), x0..x28(29*8), fp(8), lr(8), sp(8), pc(8)
            flavor, _count = struct.unpack_from("<II", data, off + 8)
            if flavor == 6:
                entry_pc = struct.unpack_from("<Q", data, off + 16 + 32 * 8)[0]
        elif cmd == LC_DYLD_CHAINED_FIXUPS:
            dataoff, datasize = struct.unpack_from("<II", data, off + 8)
            chained_fixups = (dataoff, datasize)
        off += cmdsize

    if not segs or entry_pc is None:
        raise ValueError("Missing LC_SEGMENT_64 or LC_UNIXTHREAD ARM64 entry PC")
    return segs, entry_pc, chained_fixups, exec_sections


def apply_chained_fixups(
    img_buf: bytearray,
    kbytes: bytes,
    cf: tuple[int, int],
    hdr_virt: int,
    virt_base: int,
) -> dict:
    doff, _dsize = cf
    fixups_version, starts_offset, _imp_off, _sym_off, imports_count, _imp_fmt, _sym_fmt = (
        struct.unpack_from("<7I", kbytes, doff)
    )
    if fixups_version != 0:
        raise ValueError(f"Unsupported chained fixups version: {fixups_version}")
    if imports_count != 0:
        raise ValueError(f"Unexpected chained fixups imports_count={imports_count}")

    img_off = doff + starts_offset
    seg_count = struct.unpack_from("<I", kbytes, img_off)[0]
    seg_info_offsets = struct.unpack_from(f"<{seg_count}I", kbytes, img_off + 4)

    hdr_off = hdr_virt - virt_base
    total = 0
    auth_cnt = 0
    unauth_cnt = 0

    for so in seg_info_offsets:
        if so == 0:
            continue
        p = img_off + so
        _sz, page_size, pointer_format, segment_offset, _max_vp, page_count = (
            struct.unpack_from("<IHHQIH", kbytes, p)
        )
        if pointer_format != DYLD_CHAINED_PTR_ARM64E_KERNEL:
            raise ValueError(f"Unsupported chained pointer_format={pointer_format}")
        page_starts = struct.unpack_from(f"<{page_count}H", kbytes, p + 22)

        for pi, ps in enumerate(page_starts):
            if ps == DYLD_CHAINED_PTR_START_NONE:
                continue
            if ps & DYLD_CHAINED_PTR_START_MULTI:
                raise ValueError(f"Unsupported multi-start chained fixup page: 0x{ps:x}")
            # segment_offset is a VM offset from hdr_virt (NOT a file offset).
            cur = hdr_off + segment_offset + pi * page_size + ps
            while True:
                val = struct.unpack_from("<Q", img_buf, cur)[0]
                auth = (val >> 63) & 1
                bind = (val >> 62) & 1
                nxt = (val >> 51) & 0x7FF
                if bind != 0:
                    raise ValueError(f"Unexpected bind fixup at offset 0x{cur:x}: 0x{val:016x}")
                if auth:
                    target = val & 0xFFFFFFFF
                    resolved = hdr_virt + target
                    auth_cnt += 1
                else:
                    target = val & ((1 << 43) - 1)
                    high8 = (val >> 43) & 0xFF
                    resolved = (hdr_virt + target) | (high8 << 56)
                    unauth_cnt += 1
                struct.pack_into("<Q", img_buf, cur, resolved)
                total += 1
                if nxt == 0:
                    break
                cur += nxt * 4

    return {"total": total, "auth": auth_cnt, "unauth": unauth_cnt}


def strip_pac_instructions(
    img_buf: bytearray,
    exec_sections: list[tuple[str, str, int, int]],
    virt_base: int,
) -> dict:
    rewritten_nop = 0
    rewritten_br = 0
    rewritten_blr = 0
    rewritten_ret = 0
    rewritten_eret = 0
    pacga_kept = 0

    for segname, sectname, saddr, ssize in exec_sections:
        rel = saddr - virt_base
        nwords = ssize // 4
        for idx in range(nwords):
            off = rel + idx * 4
            insn = struct.unpack_from("<I", img_buf, off)[0]
            new_insn = None
            if insn in PAC_HINT_INSNS:
                new_insn = ARM64_NOP
                rewritten_nop += 1
            elif (insn & 0xFFFFE000) == 0xDAC10000:
                new_insn = ARM64_NOP
                rewritten_nop += 1
            elif (insn & 0xFFFFE3E0) == 0xDAC123E0:
                new_insn = ARM64_NOP
                rewritten_nop += 1
            elif (insn & 0xFFFFFBE0) == 0xDAC143E0:
                new_insn = ARM64_NOP
                rewritten_nop += 1
            elif (insn & 0xFFFFF800) == 0xD71F0800:
                new_insn = 0xD61F0000 | (insn & 0x000003E0)
                rewritten_br += 1
            elif (insn & 0xFFFFF800) == 0xD73F0800:
                new_insn = 0xD63F0000 | (insn & 0x000003E0)
                rewritten_blr += 1
            elif (insn & 0xFFFFF81F) == 0xD61F081F:
                new_insn = 0xD61F0000 | (insn & 0x000003E0)
                rewritten_br += 1
            elif (insn & 0xFFFFF81F) == 0xD63F081F:
                new_insn = 0xD63F0000 | (insn & 0x000003E0)
                rewritten_blr += 1
            elif insn in (0xD65F0BFF, 0xD65F0FFF):
                new_insn = 0xD65F03C0
                rewritten_ret += 1
            elif insn in (0xD69F0BFF, 0xD69F0FFF):
                new_insn = 0xD69F03E0
                rewritten_eret += 1
            elif (insn & 0xFFE0FC00) == 0x9AC03000:
                pacga_kept += 1
            elif (insn & 0xFF200400) == 0xF8200400:
                raise ValueError(
                    f"Unexpected ldraa/ldrab at {segname},{sectname} va=0x{saddr + idx * 4:x}: 0x{insn:08x}"
                )
            if new_insn is not None:
                struct.pack_into("<I", img_buf, off, new_insn)

    rewritten_total = rewritten_nop + rewritten_br + rewritten_blr + rewritten_ret + rewritten_eret
    return {
        "rewritten_total": rewritten_total,
        "nop": rewritten_nop,
        "br": rewritten_br,
        "blr": rewritten_blr,
        "ret": rewritten_ret,
        "eret": rewritten_eret,
        "pacga_kept": pacga_kept,
    }


def build_adt(
    profile: str,
    phys_base: int,
    managed_mem: int,
    dram_size: int,
    timebase_hz: int,
    cmdline: str,
    panic_pa: int | None,
    ramdisk_pa: int | None = None,
    ramdisk_size: int | None = None,
) -> bytes:
    root = AdtNode("device-tree")
    root.prop("compatible", "apple,vmapple" if profile == "b" else "raspberrypi,5-model-b")
    root.prop("model", "VMAPPLE" if profile == "b" else "BCM2712")
    root.prop("#address-cells", u32(2))
    root.prop("#size-cells", u32(2))

    chosen = root.child("chosen")
    chosen.prop("dram-base", u64(phys_base))
    chosen.prop("dram-size", u64(dram_size))
    chosen.prop("boot-args", cmdline)
    # Deterministic non-zero random seed (no hardware RNG needed for boot test).
    # xnu-12377 ARM64 requests 4 * SHA512_DIGEST_LENGTH = 256 bytes.
    seed_len = 256 if profile == "b" else 64
    seed = bytes((i * 37 + 0x5A) & 0xFF for i in range(seed_len))
    chosen.prop("random-seed", seed)
    chosen.prop("AAPL,phandle", u32(10))
    mem_map = chosen.child("memory-map")
    if ramdisk_pa is not None and ramdisk_size is not None:
        mem_map.prop("RAMDisk", u64(ramdisk_pa) + u64(ramdisk_size))

    memory = root.child("memory")
    memory.prop("device_type", "memory")
    memory.prop("reg", u64(phys_base) + u64(managed_mem))

    cpus = root.child("cpus")
    cpus.prop("#address-cells", u32(1))
    cpus.prop("#size-cells", u32(0))
    cpu0 = cpus.child("cpu0")
    cpu0.prop("device_type", "cpu")
    cpu0.prop("compatible", "apple,virtual-cpu" if profile == "b" else "arm,cortex-a76")
    cpu0.prop("reg", u32(0))
    cpu0.prop("cpu-id", u32(0))
    cpu0.prop("die-cluster-id", u32(0))
    cpu0.prop("cluster-core-id", u32(0))
    cpu0.prop("logical-cpu-id", u32(0))
    cpu0.prop("state", "running")
    cpu0.prop("timebase-frequency", u32(timebase_hz))
    cpu0.prop("clock-frequency", u32(timebase_hz))
    cpu0.prop("bus-frequency", u32(timebase_hz))
    cpu0.prop("peripheral-frequency", u32(timebase_hz))
    cpu0.prop("memory-frequency", u32(timebase_hz))
    cpu0.prop("fixed-frequency", u32(timebase_hz))

    arm_io = root.child("arm-io")
    arm_io.prop("device_type", "arm-io")
    arm_io.prop("compatible", "arm-io,vmapple" if profile == "b" else "arm-io,bcm2712")
    arm_io.prop("#address-cells", u32(2))
    arm_io.prop("#size-cells", u32(2))
    arm_io.prop("ranges", u64(0) + u64(QEMU_SOC_BASE) + u64(QEMU_SOC_SIZE))

    uart0 = arm_io.child("uart0")
    uart0.prop("compatible", "arm,pl011")
    uart0.prop("reg", u64(QEMU_PL011_OFFSET) + u64(0x1000))
    uart0.prop("AAPL,phandle", u32(1))

    gic = arm_io.child("gic")
    if profile == "b":
        gic.prop("compatible", "arm,gic-v3")
        gic.prop("reg", u64(QEMU_GICD_OFFSET) + u64(0x10000) + u64(QEMU_GICR_OFFSET) + u64(QEMU_GICR_SIZE))
    else:
        gic.prop("compatible", "arm,gic-400")
        gic.prop(
            "reg",
            u64(QEMU_GICD_OFFSET) + u64(0x10000)
            + u64(QEMU_GICC_OFFSET) + u64(0x10000)
            + u64(0x00030000) + u64(0x10000)
            + u64(0x00040000) + u64(0x10000),
        )
    gic.prop("interrupt-controller", b"")
    gic.prop("#interrupt-cells", u32(3))
    gic.prop("AAPL,phandle", u32(2))

    timer = arm_io.child("timer")
    timer.prop("compatible", "arm,armv8-timer")
    timer.prop("interrupt-parent", u32(2))
    timer.prop("interrupts", u32(1) + u32(11) + u32(0xF08))

    if profile == "b" and panic_pa is not None:
        pram = root.child("pram")
        pram.prop("reg", u64(panic_pa) + u64(PANIC_REGION_SIZE))

    defaults = root.child("defaults")
    defaults.prop("serial-device", u32(1))

    return root.build()


def build_boot_args(
    profile: str,
    virt_base: int,
    phys_base: int,
    managed_mem: int,
    mem_size_actual: int,
    top_of_kernel_data: int,
    adt_va: int,
    adt_len: int,
    cmdline: str,
) -> bytes:
    cmd_len = 1024 if profile == "b" else 608
    cmd_bytes = cmdline.encode("ascii")[: cmd_len - 1].ljust(cmd_len, b"\x00")
    buf = bytearray()
    buf.extend(struct.pack("<HH4x", 2, 2))  # Revision=2, Version=2
    buf.extend(struct.pack("<QQQQ", virt_base, phys_base, managed_mem, top_of_kernel_data))
    buf.extend(b"\x00" * 48)  # Boot_Video
    buf.extend(struct.pack("<I4x", 0))  # machineType
    buf.extend(struct.pack("<QI", adt_va, adt_len))  # deviceTreeP, deviceTreeLength
    buf.extend(cmd_bytes)
    buf.extend(b"\x00" * 4)  # align to 8 bytes
    buf.extend(struct.pack("<QQ", 0, mem_size_actual))  # bootFlags, memSizeActual
    return bytes(buf)


def compile_stub(stub_s: Path, kernel_entry_pa: int, boot_args_pa: int, flags: int) -> bytes:
    """Assemble qemu_boot_stub.S with Xcode clang and extract flat __TEXT,__text."""
    with tempfile.TemporaryDirectory() as d:
        obj = Path(d) / "stub.o"
        subprocess.run(
            ["clang", "-arch", "arm64", "-c", str(stub_s), "-o", str(obj)],
            check=True,
        )
        raw = obj.read_bytes()
        # Parse Mach-O 64-bit object file to locate __TEXT,__text section bytes.
        magic, _ct, _cs, _ft, ncmds, _sc, _fl, _r = struct.unpack_from("<IIIIIIII", raw, 0)
        if magic != MH_MAGIC_64:
            raise ValueError("clang did not emit 64-bit Mach-O object")
        off = 32
        text_bytes = None
        for _ in range(ncmds):
            cmd, cmdsize = struct.unpack_from("<II", raw, off)
            if cmd == LC_SEGMENT_64:
                nsects = struct.unpack_from("<I", raw, off + 64)[0]
                soff = off + 72
                for _s in range(nsects):
                    sectname = raw[soff : soff + 16].split(b"\x00", 1)[0].decode("ascii")
                    segname = raw[soff + 16 : soff + 32].split(b"\x00", 1)[0].decode("ascii")
                    _saddr, ssize, sfoff = struct.unpack_from("<QQI", raw, soff + 32)
                    if segname == "__TEXT" and sectname == "__text":
                        text_bytes = bytearray(raw[sfoff : sfoff + ssize])
                    soff += 80
            off += cmdsize
        if text_bytes is None or len(text_bytes) < STUB_CONFIG_OFF + 24:
            raise ValueError("Failed to extract __TEXT,__text from stub.o")
        struct.pack_into("<QQQ", text_bytes, STUB_CONFIG_OFF, kernel_entry_pa, boot_args_pa, flags)
        return bytes(text_bytes)


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--profile", choices=["a", "b"], required=True)
    ap.add_argument("--kernel", type=Path, required=True)
    ap.add_argument("--out-dir", type=Path, required=True)
    ap.add_argument("--ram-mb", type=int, default=512)
    ap.add_argument("--timebase-hz", type=int, default=62500000)
    ap.add_argument("--cmdline", default="debug=0xc serial=1 cpus=1 keepsyms=1 -noprogress")
    ap.add_argument("--ramdisk", type=Path, default=None, help="Optional RAM disk image (e.g. static init for rd=md0)")
    ap.add_argument("--stub", type=Path, default=Path(__file__).with_name("qemu_boot_stub.S"))
    ap.add_argument(
        "--strip-pac",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Rewrite PAC sign/auth instructions 1:1 (keep pacga). Defaults to true for profile b.",
    )
    args = ap.parse_args()

    kbytes = args.kernel.read_bytes()
    segs, entry_pc, chained_fixups, exec_sections = parse_macho_64(kbytes)
    do_strip_pac = (args.profile == "b") if args.strip_pac is None else args.strip_pac

    hdr_virt = min(s[1] for s in segs)
    virt_base = hdr_virt - PAGE_16K

    # Choose phys_base inside QEMU RAM aligned to 32 MiB matching virt_base.
    desired_low = virt_base & (BLOCK_32M - 1)
    candidate = (QEMU_RAM_BASE & ~(BLOCK_32M - 1)) + desired_low
    if candidate < QEMU_RAM_BASE + 0x00100000:
        candidate += BLOCK_32M
    phys_base = candidate

    ram_total = args.ram_mb * 1024 * 1024
    ram_end = QEMU_RAM_BASE + ram_total
    if phys_base >= ram_end:
        raise ValueError(f"phys_base 0x{phys_base:x} >= ram_end 0x{ram_end:x}")

    dram_size = ram_end - phys_base
    if args.profile == "b":
        if dram_size <= PANIC_REGION_SIZE + 16 * 1024 * 1024:
            panic_pa = None
            managed_mem = dram_size
        else:
            panic_pa = (ram_end - PANIC_REGION_SIZE) & ~(PAGE_16K - 1)
            managed_mem = panic_pa - phys_base
            dram_size = managed_mem + PANIC_REGION_SIZE
    else:
        panic_pa = None
        managed_mem = dram_size

    # Flatten Mach-O segments into memory relative to phys_base.
    max_seg_end_off = max((s[1] + s[2]) - virt_base for s in segs)
    img_buf = bytearray(align_up(max_seg_end_off, PAGE_16K))
    ro_ranges = []
    seg_summary = []
    for segname, vmaddr, vmsize, fileoff, filesize, initprot, maxprot in segs:
        rel = vmaddr - virt_base
        if filesize > 0:
            img_buf[rel : rel + filesize] = kbytes[fileoff : fileoff + filesize]
        pa_s = phys_base + rel
        pa_e = pa_s + vmsize
        is_ro = (initprot & VM_PROT_WRITE) == 0 and (maxprot & VM_PROT_WRITE) == 0
        # Treat __DATA_CONST as RO-ish for reporting, strictly use initprot==R|RX for XIP range.
        if (initprot & VM_PROT_WRITE) == 0 and segname not in ("__LINKEDIT", "__PRELINK_INFO"):
            ro_ranges.append([pa_s, pa_e])
        seg_summary.append({
            "name": segname,
            "vmaddr": f"0x{vmaddr:x}",
            "pa_start": f"0x{pa_s:x}",
            "vmsize": vmsize,
            "filesize": filesize,
            "initprot": initprot,
            "maxprot": maxprot,
            "ro_xip": is_ro,
        })

    fixup_stats = None
    if chained_fixups is not None:
        fixup_stats = apply_chained_fixups(img_buf, kbytes, chained_fixups, hdr_virt, virt_base)

    pac_stats = None
    if do_strip_pac:
        pac_stats = strip_pac_instructions(img_buf, exec_sections, virt_base)

    # Place ADT, boot_args, and optional RAM disk immediately after kernel segments.
    adt_off = align_up(len(img_buf), PAGE_16K)
    adt_pa = phys_base + adt_off
    adt_va = virt_base + adt_off
    ba_len = 1152 if args.profile == "b" else 736

    ramdisk_bytes: bytes | None = None
    ramdisk_pa: int | None = None
    ramdisk_size: int | None = None
    # Pre-compute ADT size so we know exact ramdisk_pa before writing ADT.
    dummy_adt = build_adt(
        profile=args.profile,
        phys_base=phys_base,
        managed_mem=managed_mem,
        dram_size=dram_size,
        timebase_hz=args.timebase_hz,
        cmdline=args.cmdline,
        panic_pa=panic_pa,
        ramdisk_pa=0 if args.ramdisk is not None else None,
        ramdisk_size=0 if args.ramdisk is not None else None,
    )
    ba_off = align_up(adt_off + len(dummy_adt), PAGE_16K)
    ba_pa = phys_base + ba_off
    top_of_kernel_data = phys_base + align_up(ba_off + ba_len, PAGE_16K)

    if args.ramdisk is not None:
        raw_rd = args.ramdisk.read_bytes()
        rd_aligned_len = align_up(len(raw_rd), PAGE_16K)
        ramdisk_bytes = raw_rd + b"\x00" * (rd_aligned_len - len(raw_rd))
        rd_off = align_up(ba_off + ba_len, PAGE_16K)
        ramdisk_pa = phys_base + rd_off
        ramdisk_size = rd_aligned_len
        top_of_kernel_data = phys_base + rd_off + rd_aligned_len

    adt = build_adt(
        profile=args.profile,
        phys_base=phys_base,
        managed_mem=managed_mem,
        dram_size=dram_size,
        timebase_hz=args.timebase_hz,
        cmdline=args.cmdline,
        panic_pa=panic_pa,
        ramdisk_pa=ramdisk_pa,
        ramdisk_size=ramdisk_size,
    )
    assert len(adt) == len(dummy_adt)
    img_buf.extend(b"\x00" * (adt_off - len(img_buf)))
    img_buf.extend(adt)

    boot_args = build_boot_args(
        profile=args.profile,
        virt_base=virt_base,
        phys_base=phys_base,
        managed_mem=managed_mem,
        mem_size_actual=dram_size,
        top_of_kernel_data=top_of_kernel_data,
        adt_va=adt_va,
        adt_len=len(adt),
        cmdline=args.cmdline,
    )
    assert len(boot_args) == ba_len
    img_buf.extend(b"\x00" * (ba_off - len(img_buf)))
    img_buf.extend(boot_args)
    if ramdisk_bytes is not None:
        rd_off = ramdisk_pa - phys_base
        img_buf.extend(b"\x00" * (rd_off - len(img_buf)))
        img_buf.extend(ramdisk_bytes)
    total_img_len = align_up(len(img_buf), PAGE_16K)
    img_buf.extend(b"\x00" * (total_img_len - len(img_buf)))

    kernel_entry_pa = phys_base + (entry_pc - virt_base)
    flags = 1 if args.profile == "b" else 0
    stub = compile_stub(args.stub, kernel_entry_pa, ba_pa, flags)

    args.out_dir.mkdir(parents=True, exist_ok=True)
    stub_path = args.out_dir / "stub.bin"
    mem_path = args.out_dir / "kernel_mem.bin"
    layout_path = args.out_dir / "layout.json"

    stub_path.write_bytes(stub)
    mem_path.write_bytes(img_buf)

    layout = {
        "profile": args.profile,
        "kernel": str(args.kernel),
        "ram_base": f"0x{QEMU_RAM_BASE:x}",
        "ram_mb": args.ram_mb,
        "ram_end": f"0x{ram_end:x}",
        "virt_base": f"0x{virt_base:x}",
        "phys_base": f"0x{phys_base:x}",
        "managed_mem": managed_mem,
        "dram_size": dram_size,
        "panic_pa": f"0x{panic_pa:x}" if panic_pa is not None else None,
        "entry_pc_va": f"0x{entry_pc:x}",
        "kernel_entry_pa": f"0x{kernel_entry_pa:x}",
        "adt_pa": f"0x{adt_pa:x}",
        "adt_len": len(adt),
        "boot_args_pa": f"0x{ba_pa:x}",
        "boot_args_len": len(boot_args),
        "ramdisk_pa": f"0x{ramdisk_pa:x}" if ramdisk_pa is not None else None,
        "ramdisk_size": ramdisk_size,
        "top_of_kernel_data": f"0x{top_of_kernel_data:x}",
        "img_bytes": len(img_buf),
        "ro_ranges": [[f"0x{s:x}", f"0x{e:x}"] for s, e in ro_ranges],
        "ro_total_bytes": sum(e - s for s, e in ro_ranges),
        "chained_fixups": fixup_stats,
        "pac_strip": pac_stats,
        "segments": seg_summary,
    }
    layout_path.write_text(json.dumps(layout, indent=2) + "\n", encoding="utf-8")

    extra = ""
    if fixup_stats is not None:
        extra += f" fixups={fixup_stats['total']}(auth={fixup_stats['auth']},unauth={fixup_stats['unauth']})"
    if pac_stats is not None:
        extra += f" pac_rewritten={pac_stats['rewritten_total']}(pacga_kept={pac_stats['pacga_kept']})"
    print(
        f"packed profile={args.profile} ram={args.ram_mb}MB phys_base=0x{phys_base:x} "
        f"entry_pa=0x{kernel_entry_pa:x} img={len(img_buf)}B ro={layout['ro_total_bytes']}B "
        f"adt={len(adt)}B ba={len(boot_args)}B{extra}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
