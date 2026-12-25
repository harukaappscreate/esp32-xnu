#!/usr/bin/env python3
"""Pack an ESP32-S3 ELF, partition table, and bootloader into a single 0x0 image.

Copyright (c) 2026 haruka_apps. MIT License.

The app image layout (segment merging, app descriptor first, padding with RAM segments,
checksum and digests) and the bootloader header update are adapted from
espflash/src/image_format/idf.rs of esp-rs/espflash (MIT OR Apache-2.0, used under MIT):
Copyright (c) 2022-2025 The Espflash Project Developers. See LICENSES/espflash-MIT.txt.

Pure Python 3 implementation (no external esptool/espflash required).
Targets ESP32-S3 (chip_id=0x0009), DIO flash mode (0x02), 40 MHz, 16 MB (0x40).
"""

import argparse
import hashlib
import struct
import sys
from pathlib import Path

ESP_MAGIC = 0xE9
ESP_CHECKSUM_MAGIC = 0xEF
WP_PIN_DISABLED = 0xEE
ESP32S3_CHIP_ID = 0x0009
MMU_PAGE_SIZE = 0x10000
SEG_HEADER_LEN = 8
APP_DESC_MAGIC = 0xABCD5432
APP_DESC_SIZE = 256
APP_DESC_SHA_OFF = 144

# Flash settings: DIO (0x02), 16 MB (0x4) << 4 | 40 MHz (0x0) = 0x40
FLASH_MODE_DIO = 0x02
FLASH_CONFIG_16MB_40MHZ = 0x40

SHT_PROGBITS = 1
SHF_ALLOC = 0x2

# ESP32-S3 internal SRAM (DIRAM) aliases DRAM and IRAM at a fixed 0x6F0000 offset.
DIRAM_DRAM_LOW = 0x3FC88000
DIRAM_DRAM_HIGH = 0x3FCF0000
DIRAM_IRAM_LOW = 0x40378000
DIRAM_IRAM_HIGH = 0x403E0000
DIRAM_ALIAS_OFFSET = DIRAM_IRAM_LOW - DIRAM_DRAM_LOW

PT_OFFSET = 0x8000
PT_SIZE = 0x1000
APP_OFFSET = 0x10000

# ESP32-S3 flash-mapped (IROM/DROM) virtual address ranges.
ROM_RANGES = [
    (0x3C000000, 0x3D000000),  # DROM
    (0x42000000, 0x43000000),  # IROM
]

# ESP32-S3 RAM virtual address ranges loaded by the bootloader.
RAM_RANGES = [
    (0x3FC88000, 0x3FD00000),  # DRAM
    (0x40370000, 0x403E0000),  # IRAM
    (0x50000000, 0x50002000),  # RTC SLOW
    (0x600FE000, 0x60100000),  # RTC FAST
]

TYPE_MAP = {"app": 0x00, "data": 0x01}
SUBTYPE_MAP = {
    "factory": 0x00,
    "phy": 0x01,
    "nvs": 0x02,
    "fat": 0x81,
    **{f"ota_{i}": 0x10 + i for i in range(16)},
}


def in_ranges(addr: int, ranges: list[tuple[int, int]]) -> bool:
    return any(lo <= addr < hi for lo, hi in ranges)


def xor_checksum(data: bytes, seed: int = ESP_CHECKSUM_MAGIC) -> int:
    c = seed
    for b in data:
        c ^= b
    return c


def parse_elf32(elf_bytes: bytes):
    if elf_bytes[:4] != b"\x7fELF" or elf_bytes[4] != 1 or elf_bytes[5] != 1:
        raise ValueError("Not a 32-bit little-endian ELF file")

    e_entry = struct.unpack_from("<I", elf_bytes, 24)[0]
    e_shoff = struct.unpack_from("<I", elf_bytes, 32)[0]
    e_shentsize, e_shnum, e_shstrndx = struct.unpack_from("<HHH", elf_bytes, 46)

    # Collect SHT_PROGBITS + SHF_ALLOC sections instead of PT_LOAD segments so
    # leading NOBITS dummy sections (.rwdata_dummy, .rotext_dummy) are excluded.
    # Otherwise .rwdata_dummy overlaps .vectors/.rwtext in physical DIRAM and
    # the ESP-IDF bootloader double-unscrambles executable code.
    app_desc_addr = None
    rom_segs = []
    ram_segs = []
    shstr_off = struct.unpack_from("<I", elf_bytes, e_shoff + e_shstrndx * e_shentsize + 16)[0]
    for i in range(e_shnum):
        off = e_shoff + i * e_shentsize
        sh_name, sh_type, sh_flags, sh_addr, sh_offset, sh_size = struct.unpack_from(
            "<IIIIII", elf_bytes, off
        )
        end = elf_bytes.index(b"\x00", shstr_off + sh_name)
        name = elf_bytes[shstr_off + sh_name : end].decode("ascii", errors="replace")
        if name == ".flash.appdesc":
            app_desc_addr = sh_addr
        if sh_type != SHT_PROGBITS or (sh_flags & SHF_ALLOC) == 0 or sh_size == 0:
            continue
        data = bytearray(elf_bytes[sh_offset : sh_offset + sh_size])
        if in_ranges(sh_addr, ROM_RANGES):
            rom_segs.append([sh_addr, data])
        elif in_ranges(sh_addr, RAM_RANGES):
            ram_segs.append([sh_addr, data])
        else:
            raise ValueError(
                f"Unexpected PROGBITS+ALLOC section {name!r} at 0x{sh_addr:08x} size 0x{sh_size:x}"
            )

    return e_entry, app_desc_addr, merge_and_pad(rom_segs), merge_and_pad(ram_segs)


def merge_and_pad(segs: list) -> list:
    segs.sort(key=lambda s: s[0])
    merged = []
    for addr, data in segs:
        if merged and merged[-1][0] + len(merged[-1][1]) == addr:
            merged[-1][1].extend(data)
        else:
            merged.append([addr, bytearray(data)])
    for _addr, data in merged:
        rem = len(data) % 4
        if rem:
            data.extend(b"\x00" * (4 - rem))
    return merged


def build_app_image(elf_bytes: bytes) -> bytes:
    entry, app_desc_addr, flash_segs, ram_segs = parse_elf32(elf_bytes)

    # Bubble the segment containing .flash.appdesc to position 0 and patch app_elf_sha256.
    if app_desc_addr is not None:
        pos = next(
            (i for i, (a, d) in enumerate(flash_segs) if a <= app_desc_addr < a + len(d)),
            None,
        )
        if pos is None:
            raise ValueError(".flash.appdesc not found in flash segments")
        seg = flash_segs.pop(pos)
        flash_segs.insert(0, seg)
        rel = app_desc_addr - seg[0]
        magic = struct.unpack_from("<I", seg[1], rel)[0]
        if magic != APP_DESC_MAGIC:
            raise ValueError(f"Bad app descriptor magic: 0x{magic:08x}")
        elf_sha = hashlib.sha256(elf_bytes).digest()
        seg[1][rel + APP_DESC_SHA_OFF : rel + APP_DESC_SHA_OFF + 32] = elf_sha

    header = bytearray(
        struct.pack(
            "<BBBBIBBBBHBHH4sB",
            ESP_MAGIC,
            0,  # segment_count patched later
            FLASH_MODE_DIO,
            FLASH_CONFIG_16MB_40MHZ,
            entry,
            WP_PIN_DISABLED,
            0,
            0,
            0,
            ESP32S3_CHIP_ID,
            0,
            0,
            0xFFFF,
            b"\x00" * 4,
            1,  # append_digest
        )
    )
    assert len(header) == 24

    out = bytearray(header)
    checksum = ESP_CHECKSUM_MAGIC
    seg_count = 0

    def emit_seg(addr: int, data: bytes, include_checksum: bool = True):
        nonlocal checksum, seg_count
        out.extend(struct.pack("<II", addr, len(data)))
        out.extend(data)
        if include_checksum:
            checksum = xor_checksum(data, checksum)
        seg_count += 1

    # Emit flash segments aligned to MMU_PAGE_SIZE, filling alignment gaps with RAM data
    # or zero padding segments (addr=0, excluded from checksum per espflash idf.rs).
    for addr, data in flash_segs:
        while True:
            align_past = (addr - SEG_HEADER_LEN) % MMU_PAGE_SIZE
            cur_mod = len(out) % MMU_PAGE_SIZE
            if cur_mod == align_past:
                break
            gap = (align_past - cur_mod) % MMU_PAGE_SIZE
            if gap > SEG_HEADER_LEN and ram_segs:
                payload_len = gap - SEG_HEADER_LEN
                payload_len -= payload_len % 4
                raddr, rdata = ram_segs[0]
                if len(rdata) <= payload_len:
                    emit_seg(raddr, bytes(rdata))
                    ram_segs.pop(0)
                else:
                    emit_seg(raddr, bytes(rdata[:payload_len]))
                    ram_segs[0] = [raddr + payload_len, rdata[payload_len:]]
            else:
                pad_len = gap - SEG_HEADER_LEN if gap >= SEG_HEADER_LEN else gap + MMU_PAGE_SIZE - SEG_HEADER_LEN
                emit_seg(0, b"\x00" * pad_len, include_checksum=False)
        emit_seg(addr, bytes(data))

    for raddr, rdata in ram_segs:
        emit_seg(raddr, bytes(rdata))

    pad_tail = 15 - (len(out) % 16)
    out.extend(b"\x00" * pad_tail)
    out.append(checksum)
    out[1] = seg_count
    assert len(out) % 16 == 0

    digest = hashlib.sha256(out).digest()
    out.extend(digest)
    return bytes(out)


def build_partition_table(csv_text: str) -> bytes:
    entries = bytearray()
    for lineno, raw in enumerate(csv_text.splitlines(), 1):
        line = raw.split("#", 1)[0].strip()
        if not line:
            continue
        parts = [p.strip() for p in line.split(",")]
        if len(parts) < 5:
            raise ValueError(f"partitions.csv line {lineno}: expected >= 5 columns")
        name, type_s, subtype_s, off_s, sz_s = parts[:5]
        flags_s = parts[5] if len(parts) > 5 else ""
        t = TYPE_MAP[type_s] if type_s in TYPE_MAP else int(type_s, 0)
        st = SUBTYPE_MAP[subtype_s] if subtype_s in SUBTYPE_MAP else int(subtype_s, 0)
        off = int(off_s, 0)
        sz = int(sz_s, 0)
        flags = 1 if flags_s == "encrypted" else (int(flags_s, 0) if flags_s else 0)
        name_b = name.encode("ascii")[:16].ljust(16, b"\x00")
        entries.extend(struct.pack("<2sBBII16sI", b"\xaa\x50", t, st, off, sz, name_b, flags))
    md5_entry = b"\xeb\xeb" + b"\xff" * 14 + hashlib.md5(entries).digest()
    table = bytes(entries) + md5_entry
    if len(table) > PT_SIZE:
        raise ValueError(f"partition table exceeds {PT_SIZE} bytes")
    return table + b"\xff" * (PT_SIZE - len(table))


def patch_bootloader(bl_bytes: bytes) -> bytes:
    bl = bytearray(bl_bytes)
    if bl[0] != ESP_MAGIC:
        raise ValueError("Bootloader missing 0xE9 magic")
    seg_count = bl[1]
    pos = 24
    for _ in range(seg_count):
        _addr, length = struct.unpack_from("<II", bl, pos)
        pos += 8 + length
    bl[2] = FLASH_MODE_DIO
    bl[3] = FLASH_CONFIG_16MB_40MHZ
    pos += 1  # checksum byte
    pos += (16 - (pos % 16)) % 16
    sha = hashlib.sha256(bl[:pos]).digest()
    bl[pos : pos + 32] = sha
    return bytes(bl)


def verify_esp_image(name: str, img: bytes, check_flash_align: bool) -> None:
    if img[0] != ESP_MAGIC:
        raise AssertionError(f"{name}: bad magic 0x{img[0]:02x}")
    seg_count, flash_mode, flash_cfg, entry = struct.unpack_from("<BBBI", img, 1)
    if flash_mode != FLASH_MODE_DIO or flash_cfg != FLASH_CONFIG_16MB_40MHZ:
        raise AssertionError(f"{name}: unexpected flash mode/cfg 0x{flash_mode:02x}/0x{flash_cfg:02x}")
    pos = 24
    chk = ESP_CHECKSUM_MAGIC
    diram_intervals = []
    for i in range(seg_count):
        addr, length = struct.unpack_from("<II", img, pos)
        pos += 8
        seg_data = img[pos : pos + length]
        if check_flash_align and in_ranges(addr, ROM_RANGES):
            if (pos % MMU_PAGE_SIZE) != (addr % MMU_PAGE_SIZE):
                raise AssertionError(
                    f"{name}: seg {i} addr 0x{addr:08x} misaligned at file offset 0x{pos:x}"
                )
        if addr != 0 and in_ranges(addr, RAM_RANGES):
            seg_end = addr + length
            if DIRAM_DRAM_LOW <= addr < DIRAM_DRAM_HIGH:
                diram_intervals.append((addr, seg_end, i, addr, seg_end))
            elif DIRAM_IRAM_LOW <= addr < DIRAM_IRAM_HIGH:
                diram_intervals.append(
                    (addr - DIRAM_ALIAS_OFFSET, seg_end - DIRAM_ALIAS_OFFSET, i, addr, seg_end)
                )
        if addr != 0:
            chk = xor_checksum(seg_data, chk)
        pos += length
    diram_intervals.sort()
    for a, b in zip(diram_intervals, diram_intervals[1:]):
        if b[0] < a[1]:
            raise AssertionError(
                f"{name}: DIRAM overlap between seg {a[2]} (0x{a[3]:08x}..0x{a[4]:08x}) "
                f"and seg {b[2]} (0x{b[3]:08x}..0x{b[4]:08x})"
            )
    pos += 15 - (pos % 16)
    if img[pos] != chk:
        # Bootloader images produced by ESP-IDF include zero-addr segments in checksum only if non-empty.
        raise AssertionError(f"{name}: checksum mismatch (file=0x{img[pos]:02x}, calc=0x{chk:02x})")
    pos += 1
    expected_sha = hashlib.sha256(img[:pos]).digest()
    if img[pos : pos + 32] != expected_sha:
        raise AssertionError(f"{name}: SHA-256 mismatch")
    print(f"  VERIFY PASS: {name} ({len(img)} B, {seg_count} segs, entry=0x{entry:08x})")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--elf", required=True, help="Path to firmware ELF")
    parser.add_argument("--bootloader", required=True, help="Path to esp32s3-bootloader.bin")
    parser.add_argument("--partitions", required=True, help="Path to partitions.csv")
    parser.add_argument("--out-app", required=True, help="Output path for standalone app .bin (0x10000)")
    parser.add_argument("--out-all", required=True, help="Output path for merged .bin (0x0)")
    parser.add_argument(
        "--extra-part",
        action="append",
        default=[],
        help="Extra raw partition to append as OFFSET:PATH (repeatable, e.g. 0x110000:kernel_mem.bin)",
    )
    args = parser.parse_args()

    elf_bytes = open(args.elf, "rb").read()
    bl_raw = open(args.bootloader, "rb").read()
    pt_csv = open(args.partitions, "r", encoding="utf-8").read()

    bl = patch_bootloader(bl_raw)
    if len(bl) > PT_OFFSET:
        raise ValueError(f"Bootloader ({len(bl)} B) exceeds 0x{PT_OFFSET:x}")
    pt = build_partition_table(pt_csv)
    app = build_app_image(elf_bytes)

    verify_esp_image("bootloader", bl, check_flash_align=False)
    verify_esp_image("app", app, check_flash_align=True)
    assert pt[:2] == b"\xaa\x50" and len(pt) == PT_SIZE

    merged = bytearray(
        bl
        + b"\xff" * (PT_OFFSET - len(bl))
        + pt
        + b"\xff" * (APP_OFFSET - PT_OFFSET - len(pt))
        + app
    )

    extras = []
    for spec in args.extra_part:
        off_s, path_s = spec.split(":", 1)
        extras.append((int(off_s, 0), path_s))
    extras.sort(key=lambda x: x[0])
    for off, path_s in extras:
        if off < len(merged):
            raise ValueError(
                f"Extra partition {path_s} at 0x{off:x} overlaps current image end 0x{len(merged):x}"
            )
        raw = open(path_s, "rb").read()
        merged.extend(b"\xff" * (off - len(merged)))
        merged.extend(raw)
        print(f"  extra: 0x{off:06x}..0x{off + len(raw):06x} ({len(raw)} B) <- {path_s}")

    if len(merged) > 16 * 1024 * 1024:
        raise ValueError(f"Merged image ({len(merged)} B) exceeds 16 MiB flash")
    merged = bytes(merged)

    for out in (args.out_app, args.out_all):
        Path(out).parent.mkdir(parents=True, exist_ok=True)
    with open(args.out_app, "wb") as f:
        f.write(app)
    with open(args.out_all, "wb") as f:
        f.write(merged)

    print(f"  app : {args.out_app} ({len(app)} B, md5={hashlib.md5(app).hexdigest()})")
    print(f"  all : {args.out_all} ({len(merged)} B, md5={hashlib.md5(merged).hexdigest()})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
