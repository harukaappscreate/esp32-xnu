#!/usr/bin/env python3
"""Extract a sanitized serial boot log and lossless LCD PNG from ESP32-S3 serial output.

Copyright (c) 2026 haruka_apps. MIT License.
Uses only Python 3 standard library (no Pillow or third-party packages required).
"""

from __future__ import annotations

import argparse
import base64
import re
import struct
import sys
import zlib
from pathlib import Path

LOG_BEGIN = "--- ESP32XNU_LOG_BEGIN ---"
LOG_END = "--- ESP32XNU_LOG_END ---"
LCD_BEGIN_RE = re.compile(
    r"---\s*ESP32XNU_LCD_BEGIN\s+(\d+)\s+(\d+)\s+PAL8_RLE1\s+([0-9A-Fa-f,]+)\s*---"
)
LCD_END_RE = re.compile(
    r"---\s*ESP32XNU_LCD_END\s+pixels=(\d+)\s+fnv32=0x([0-9A-Fa-f]{8})\s*---"
)

MAC_RE = re.compile(r"\b(?:[0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}\b")
SERIAL_PORT_RE = re.compile(
    r"(?:/dev/(?:cu|tty)\.[A-Za-z0-9._-]+|usbmodem[A-Za-z0-9._-]+|SLAB_USBtoUART)",
    re.IGNORECASE,
)
USERS_PATH_RE = re.compile(r"/Users/[^/\s\"'<>)]+(?:/[^\s\"'<>)]*)?")


def fnv1a_32_rgb565_le(pixels: list[int]) -> int:
    h = 0x811C9DC5
    for px in pixels:
        h ^= px & 0xFF
        h = (h * 0x01000193) & 0xFFFFFFFF
        h ^= (px >> 8) & 0xFF
        h = (h * 0x01000193) & 0xFFFFFFFF
    return h


def rgb565_to_rgb888(px: int) -> tuple[int, int, int]:
    r5 = (px >> 11) & 0x1F
    g6 = (px >> 5) & 0x3F
    b5 = px & 0x1F
    return (
        (r5 << 3) | (r5 >> 2),
        (g6 << 2) | (g6 >> 4),
        (b5 << 3) | (b5 >> 2),
    )


def decode_pal8_rle1(raw: bytes, palette: list[int], expected_pixels: int) -> list[int]:
    pixels: list[int] = []
    i = 0
    n = len(raw)
    while i < n:
        tok = raw[i]
        i += 1
        idx = (tok >> 5) & 0x7
        cnt = tok & 0x1F
        if cnt == 0:
            if i + 2 > n:
                raise ValueError("Truncated extended RLE token")
            cnt = raw[i] | (raw[i + 1] << 8)
            i += 2
        if idx >= len(palette):
            raise ValueError(f"Palette index {idx} out of range ({len(palette)})")
        pixels.extend([palette[idx]] * cnt)
    if len(pixels) != expected_pixels:
        raise ValueError(f"Decoded {len(pixels)} pixels, expected {expected_pixels}")
    return pixels


def encode_pal8_rle1(pixels: list[int], palette: list[int]) -> bytes:
    lut = {c: i for i, c in enumerate(palette)}
    out = bytearray()
    if not pixels:
        return b""
    cur_idx = lut[pixels[0]]
    cur_len = 1
    for px in pixels[1:]:
        idx = lut[px]
        if idx == cur_idx:
            cur_len += 1
        else:
            _emit_run(out, cur_idx, cur_len)
            cur_idx = idx
            cur_len = 1
    _emit_run(out, cur_idx, cur_len)
    return bytes(out)


def _emit_run(out: bytearray, idx: int, count: int) -> None:
    while count > 0:
        if count <= 31:
            out.append((idx << 5) | count)
            count = 0
        else:
            chunk = min(count, 65535)
            out.append(idx << 5)
            out.append(chunk & 0xFF)
            out.append((chunk >> 8) & 0xFF)
            count -= chunk


def _png_chunk(ctype: bytes, data: bytes) -> bytes:
    crc = zlib.crc32(ctype + data) & 0xFFFFFFFF
    return struct.pack(">I", len(data)) + ctype + data + struct.pack(">I", crc)


def write_png_rgb888(path: Path, width: int, height: int, pixels_rgb565: list[int], scale: int = 1) -> bytes:
    if scale < 1 or scale > 4:
        raise ValueError("scale must be between 1 and 4")
    out_w = width * scale
    out_h = height * scale
    raw_rows = bytearray()
    for y in range(height):
        row = bytearray([0])  # filter type 0 (None)
        base = y * width
        for x in range(width):
            r, g, b = rgb565_to_rgb888(pixels_rgb565[base + x])
            px_bytes = bytes((r, g, b))
            row.extend(px_bytes * scale)
        for _ in range(scale):
            raw_rows.extend(row)

    ihdr = struct.pack(">IIBBBBB", out_w, out_h, 8, 2, 0, 0, 0)  # 8-bit RGB
    idat = zlib.compress(bytes(raw_rows), level=9)
    png = b"\x89PNG\r\n\x1a\n" + _png_chunk(b"IHDR", ihdr) + _png_chunk(b"IDAT", idat) + _png_chunk(b"IEND", b"")
    path.write_bytes(png)
    return png


def redact_text(text: str, extra_users: list[str]) -> tuple[str, dict[str, int]]:
    counts = {"mac": 0, "serial_port": 0, "users_path": 0, "extra_user": 0}

    def repl_mac(_m: re.Match[str]) -> str:
        counts["mac"] += 1
        return "<MAC_REDACTED>"

    def repl_port(_m: re.Match[str]) -> str:
        counts["serial_port"] += 1
        return "<SERIAL_PORT>"

    def repl_users(m: re.Match[str]) -> str:
        counts["users_path"] += 1
        parts = m.group(0).split("/", 3)
        if len(parts) >= 4:
            return f"<HOME>/{parts[3]}"
        return "<HOME>"

    text = MAC_RE.sub(repl_mac, text)
    text = SERIAL_PORT_RE.sub(repl_port, text)
    text = USERS_PATH_RE.sub(repl_users, text)
    for u in extra_users:
        if not u:
            continue
        pat = re.compile(rf"(?<![A-Za-z0-9_]){re.escape(u)}(?![A-Za-z0-9_])")
        text, n = pat.subn("<USER>", text)
        counts["extra_user"] += n
    return text, counts


def extract_latest_log(text: str) -> str:
    idx_begin = text.rfind(LOG_BEGIN)
    if idx_begin != -1:
        idx_end = text.find(LOG_END, idx_begin + len(LOG_BEGIN))
        if idx_end != -1:
            body = text[idx_begin + len(LOG_BEGIN) : idx_end]
            return body.strip("\r\n") + "\n"
    # Fallback: strip any LCD base64 blocks from the raw capture.
    cleaned_lines = []
    in_lcd = False
    for line in text.splitlines():
        if LCD_BEGIN_RE.search(line):
            in_lcd = True
            continue
        if in_lcd:
            if LCD_END_RE.search(line):
                in_lcd = False
            continue
        cleaned_lines.append(line)
    return "\n".join(cleaned_lines).strip() + "\n"


def extract_latest_lcd(text: str) -> tuple[int, int, list[int], int]:
    matches = list(LCD_BEGIN_RE.finditer(text))
    if not matches:
        raise ValueError("No ESP32XNU_LCD_BEGIN block found in serial capture")
    # Pick the latest complete block.
    for m_begin in reversed(matches):
        m_end = LCD_END_RE.search(text, m_begin.end())
        if not m_end:
            continue
        w = int(m_begin.group(1))
        h = int(m_begin.group(2))
        palette = [int(p, 16) for p in m_begin.group(3).split(",")]
        expected_pixels = int(m_end.group(1))
        expected_fnv = int(m_end.group(2), 16)
        if expected_pixels != w * h:
            raise ValueError(f"Header {w}x{h} != footer pixels={expected_pixels}")
        b64_payload = "".join(text[m_begin.end() : m_end.start()].split())
        raw = base64.b64decode(b64_payload, validate=True)
        pixels = decode_pal8_rle1(raw, palette, expected_pixels)
        actual_fnv = fnv1a_32_rgb565_le(pixels)
        if actual_fnv != expected_fnv:
            raise ValueError(
                f"FNV-32 mismatch: expected 0x{expected_fnv:08x}, got 0x{actual_fnv:08x}"
            )
        return w, h, pixels, actual_fnv
    raise ValueError("Found ESP32XNU_LCD_BEGIN without matching ESP32XNU_LCD_END")


def verify_png_bytes(png: bytes, expected_w: int, expected_h: int) -> None:
    assert png[:8] == b"\x89PNG\r\n\x1a\n", "bad PNG signature"
    pos = 8
    seen = []
    while pos < len(png):
        length = struct.unpack_from(">I", png, pos)[0]
        ctype = png[pos + 4 : pos + 8]
        data = png[pos + 8 : pos + 8 + length]
        crc_file = struct.unpack_from(">I", png, pos + 8 + length)[0]
        crc_calc = zlib.crc32(ctype + data) & 0xFFFFFFFF
        assert crc_file == crc_calc, f"CRC mismatch in {ctype!r}"
        if ctype == b"IHDR":
            w, h, depth, color = struct.unpack_from(">IIBB", data, 0)
            assert (w, h, depth, color) == (expected_w, expected_h, 8, 2)
        seen.append(ctype)
        pos += 12 + length
    assert seen[0] == b"IHDR" and b"IDAT" in seen and seen[-1] == b"IEND"


def run_self_test() -> int:
    import tempfile

    w, h = 320, 240
    palette = [0x0000, 0xFFFF, 0x07E0, 0xFFE0, 0xF800, 0x07FF, 0x001F, 0x8410]
    pixels = [palette[(y // 30) % len(palette)] if x % 17 != 0 else palette[1] for y in range(h) for x in range(w)]
    rle = encode_pal8_rle1(pixels, palette)
    b64 = base64.b64encode(rle).decode("ascii")
    fnv = fnv1a_32_rgb565_le(pixels)

    # Synthetic test fixture (not real user data)
    sample = (
        "MAC: AA:BB:CC:DD:EE:FF port=/dev/cu.usbmodem123401 path=/Users/alice/work/esp32-xnu\r\n"
        f"{LOG_BEGIN}\r\n"
        "=== esp32-xnu ===\r\n"
        "MAC: 11:22:33:44:55:66\r\n"
        "port /dev/tty.usbmodem999\r\n"
        "file /Users/alice/Downloads/esp32-xnu/out.bin\r\n"
        "user alice built this\r\n"
        f"{LOG_END}\r\n"
        f"--- ESP32XNU_LCD_BEGIN {w} {h} PAL8_RLE1 0000,FFFF,07E0,FFE0,F800,07FF,001F,8410 ---\r\n"
        + "\r\n".join(b64[i : i + 76] for i in range(0, len(b64), 76))
        + f"\r\n--- ESP32XNU_LCD_END pixels={w * h} fnv32=0x{fnv:08x} ---\r\n"
    )

    log_raw = extract_latest_log(sample)
    log_clean, counts = redact_text(log_raw, ["alice"])
    assert "11:22:33:44:55:66" not in log_clean
    assert "usbmodem" not in log_clean
    assert "/Users/" not in log_clean
    assert "alice" not in log_clean
    assert counts["mac"] == 1 and counts["serial_port"] == 1 and counts["users_path"] == 1 and counts["extra_user"] == 1

    dw, dh, dpixels, dfnv = extract_latest_lcd(sample)
    assert (dw, dh, dfnv) == (w, h, fnv)
    assert dpixels == pixels

    with tempfile.TemporaryDirectory() as td:
        p1 = Path(td) / "lcd.png"
        png = write_png_rgb888(p1, dw, dh, dpixels, scale=2)
        verify_png_bytes(png, w * 2, h * 2)

    print(f"SELF-TEST PASS: rle={len(rle)}B b64={len(b64)}B fnv32=0x{fnv:08x} counts={counts}")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("input", nargs="?", type=Path, help="Raw serial capture text file")
    ap.add_argument("--in", dest="in_file", type=Path, help="Raw serial capture text file")
    ap.add_argument("--out-log", type=Path, help="Output path for sanitized text log")
    ap.add_argument("--out-png", type=Path, help="Output path for lossless LCD PNG image")
    ap.add_argument("--scale", type=int, default=1, help="Integer PNG scale factor (1-4, default: 1)")
    ap.add_argument("--redact-user", action="append", default=[], help="Extra username to redact (repeatable)")
    ap.add_argument("--self-test", action="store_true", help="Run built-in decoder/PNG/redaction self-test")
    args = ap.parse_args()

    if args.self_test:
        return run_self_test()

    in_path = args.in_file or args.input
    if not in_path:
        ap.error("Provide an input serial capture file (or --self-test)")
    text = in_path.read_text(encoding="utf-8", errors="replace")

    if args.out_log:
        log_raw = extract_latest_log(text)
        log_clean, counts = redact_text(log_raw, args.redact_user)
        args.out_log.parent.mkdir(parents=True, exist_ok=True)
        args.out_log.write_text(log_clean, encoding="utf-8")
        print(f"LOG OK: {args.out_log} ({len(log_clean)} B, redacted={counts})")

    if args.out_png:
        w, h, pixels, fnv = extract_latest_lcd(text)
        args.out_png.parent.mkdir(parents=True, exist_ok=True)
        png = write_png_rgb888(args.out_png, w, h, pixels, scale=args.scale)
        verify_png_bytes(png, w * args.scale, h * args.scale)
        print(f"PNG OK: {args.out_png} ({w * args.scale}x{h * args.scale}, {len(png)} B, fnv32=0x{fnv:08x})")

    if not args.out_log and not args.out_png:
        ap.error("Specify --out-log and/or --out-png")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
