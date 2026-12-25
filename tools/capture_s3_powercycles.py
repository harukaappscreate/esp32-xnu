#!/usr/bin/env python3
"""Auto-reconnecting ESP32-S3 USB serial capture and LCD-to-PNG exporter.

Copyright (c) 2026 haruka_apps. MIT License.
Uses only Python 3 standard library plus `export_serial_artifacts.py`.
Never logs actual serial port device names into output artifacts.
The expected instruction count and checksums are read from the xnu_layout.rs that the
firmware was built with, so a kernel you built yourself is checked against its own values.
`*_raw.txt` is the capture before redaction: do not publish it.
"""

from __future__ import annotations

import argparse
import errno
import glob
import json
import os
import re
import select
import sys
import termios
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import export_serial_artifacts as exp  # noqa: E402

DEFAULT_LAYOUT = Path(__file__).resolve().parent.parent / "firmware/esp32s3/src/xnu_layout.rs"
EXPECTED_BANNER_PREFIX = "Darwin Kernel Version 25.5.0:"


def load_expected(layout: Path) -> dict:
    """Read the golden values that `esp32xnu-pc --emit-s3-config` wrote."""
    text = layout.read_text(encoding="utf-8")
    insns = re.search(r"FINAL_BANNER_INSNS: u64 = (\d+);", text)
    chk = re.search(r"FINAL_BANNER_CHK: u64 = (0x[0-9A-Fa-f]+);", text)
    table = re.search(r"CHECKPOINTS: [^=]+= &\[(.*?)\];", text, re.S)
    if not (insns and chk and table):
        raise ValueError(f"no golden values in {layout}")
    count = table.group(1).count("(")
    return {"insns": int(insns.group(1)), "final_chk": chk.group(1), "chk": f"{count}/{count} OK"}


def find_port() -> str | None:
    ports = sorted(glob.glob("/dev/cu.usbmodem*"))
    return ports[0] if ports else None


def open_raw_readonly(port: str) -> int:
    fd = os.open(port, os.O_RDONLY | os.O_NOCTTY | os.O_NONBLOCK)
    attrs = termios.tcgetattr(fd)
    attrs[0] = 0  # iflag
    attrs[1] = 0  # oflag
    attrs[2] = (
        attrs[2] & ~(termios.PARENB | termios.CSTOPB | termios.CSIZE | termios.HUPCL)
    ) | termios.CS8 | termios.CREAD | termios.CLOCAL
    attrs[3] = 0  # lflag
    attrs[4] = termios.B115200
    attrs[5] = termios.B115200
    termios.tcsetattr(fd, termios.TCSANOW, attrs)
    return fd


def has_complete_bundle(buf: bytes) -> bool:
    log_b = buf.rfind(exp.LOG_BEGIN.encode("ascii"))
    if log_b == -1:
        return False
    log_e = buf.find(exp.LOG_END.encode("ascii"), log_b)
    if log_e == -1:
        return False
    lcd_b = buf.rfind(b"--- ESP32XNU_LCD_BEGIN ")
    if lcd_b == -1:
        return False
    lcd_e = buf.find(b"--- ESP32XNU_LCD_END ", lcd_b)
    if lcd_e == -1:
        return False
    end_nl = buf.find(b"\n", lcd_e)
    return end_nl != -1


def parse_metrics(log_text: str, expected: dict) -> dict:
    insns = None
    chk_ok = None
    final_pc = None
    final_chk = None
    emu_ms = None
    emu_ips = None
    wall_ms = None
    wall_ips = None
    banner = None
    ro_err = None
    passed = False
    reset_reason = None

    for raw in log_text.splitlines():
        line = raw.strip()
        if line.startswith(EXPECTED_BANNER_PREFIX):
            banner = line
        m = re.search(r"(?:reset|rst)=([A-Za-z0-9_()]+)", line)
        if m:
            reset_reason = m.group(1)
        m = re.search(r"INSNS=(\d+)\s+\(PC match\)\s+CHK=(\d+/\d+\s+OK)", line)
        if m:
            insns = int(m.group(1))
            chk_ok = m.group(2)
        m = re.search(r"FINAL\s+pc=(0x[0-9A-Fa-f]+)\s+chk=(0x[0-9A-Fa-f]+)", line)
        if m:
            final_pc = m.group(1)
            final_chk = m.group(2)
        m = re.search(r"EMU=(\d+)ms\s+\((\d+)\s+insns/s\)", line)
        if m:
            emu_ms = int(m.group(1))
            emu_ips = int(m.group(2))
        m = re.search(r"WALL=(\d+)ms\s+\((\d+)\s+insns/s\)", line)
        if m:
            wall_ms = int(m.group(1))
            wall_ips = int(m.group(2))
        m = re.search(r"RO_ERR=(\d+)", line)
        if m:
            ro_err = int(m.group(1))
        if line.startswith("PASS "):
            passed = True

    verified = (
        passed
        and banner is not None
        and insns == expected["insns"]
        and chk_ok == expected["chk"]
        and (final_chk or "").upper() == expected["final_chk"].upper()
        and ro_err == 0
    )
    return {
        "verified": verified,
        "reset_reason": reset_reason,
        "banner": banner,
        "insns": insns,
        "chk": chk_ok,
        "final_pc": final_pc,
        "final_chk": final_chk,
        "emu_ms": emu_ms,
        "emu_ips": emu_ips,
        "wall_ms": wall_ms,
        "wall_ips": wall_ips,
        "ro_err": ro_err,
    }


def save_artifacts(raw_bytes: bytes, out_dir: Path, prefix: str, expected: dict) -> dict:
    out_dir.mkdir(parents=True, exist_ok=True)
    raw_path = out_dir / f"{prefix}_raw.txt"
    log_path = out_dir / f"{prefix}_log.txt"
    png1_path = out_dir / f"{prefix}_lcd.png"
    png2_path = out_dir / f"{prefix}_lcd_2x.png"

    text = raw_bytes.decode("utf-8", errors="replace")
    raw_path.write_text(text, encoding="utf-8")

    log_raw = exp.extract_latest_log(text)
    log_clean, counts = exp.redact_text(log_raw, [])
    log_path.write_text(log_clean, encoding="utf-8")

    w, h, pixels, fnv = exp.extract_latest_lcd(text)
    png1 = exp.write_png_rgb888(png1_path, w, h, pixels, scale=1)
    exp.verify_png_bytes(png1, w, h)
    png2 = exp.write_png_rgb888(png2_path, w, h, pixels, scale=2)
    exp.verify_png_bytes(png2, w * 2, h * 2)

    metrics = parse_metrics(log_clean, expected)
    metrics["lcd_fnv32"] = f"0x{fnv:08x}"
    metrics["lcd_png"] = str(png1_path)
    metrics["lcd_png_2x"] = str(png2_path)
    metrics["log_file"] = str(log_path)
    metrics["redactions"] = counts
    return metrics


def read_one_bundle(port: str, timeout_s: float = 45.0) -> bytes | None:
    try:
        fd = open_raw_readonly(port)
    except OSError:
        return None
    buf = bytearray()
    t0 = time.time()
    try:
        while time.time() - t0 < timeout_s:
            r, _, _ = select.select([fd], [], [], 0.25)
            if not r:
                continue
            try:
                chunk = os.read(fd, 4096)
            except OSError as e:
                if e.errno in (errno.EAGAIN, errno.EWOULDBLOCK):
                    continue
                # Device unplugged mid-read.
                return None
            if not chunk:
                return None
            buf.extend(chunk)
            if has_complete_bundle(bytes(buf)):
                return bytes(buf)
        return None
    finally:
        try:
            os.close(fd)
        except OSError:
            pass


def capture_current(out_dir: Path, prefix: str, expected: dict) -> int:
    port = find_port()
    if not port:
        print("ERR: no USB serial device found", flush=True)
        return 1
    raw = read_one_bundle(port, timeout_s=30.0)
    if raw is None:
        print("ERR: timed out waiting for complete log+LCD bundle", flush=True)
        return 1
    m = save_artifacts(raw, out_dir, prefix, expected)
    print(
        f"[{prefix}] verified={m['verified']} reset={m['reset_reason']} "
        f"insns={m['insns']} chk={m['chk']} emu={m['emu_ms']}ms ({m['emu_ips']} ips) "
        f"wall={m['wall_ms']}ms ({m['wall_ips']} ips) fnv32={m['lcd_fnv32']} "
        f"log={m['log_file']} png={m['lcd_png']} png2x={m['lcd_png_2x']}",
        flush=True,
    )
    return 0 if m["verified"] else 1


def watch_powercycles(count: int, out_dir: Path, expected: dict) -> int:
    out_dir.mkdir(parents=True, exist_ok=True)
    results: list[dict] = []

    for i in range(1, count + 1):
        # Wait for USB unplug first so every captured run is a fresh power-on.
        if find_port() is not None:
            print(f"[run {i}/{count}] Waiting for USB unplug...", flush=True)
            while find_port() is not None:
                time.sleep(0.1)
        print(f"[run {i}/{count}] USB disconnected -> waiting for replug...", flush=True)

        while True:
            port = find_port()
            while port is None:
                time.sleep(0.1)
                port = find_port()
            time.sleep(0.15)
            print(f"[run {i}/{count}] USB reconnected -> capturing boot log & LCD...", flush=True)
            raw = read_one_bundle(port, timeout_s=60.0)
            if raw is None:
                print(f"[run {i}/{count}] Disconnected/incomplete -> waiting for replug...", flush=True)
                while find_port() is not None:
                    time.sleep(0.1)
                continue
            try:
                m = save_artifacts(raw, out_dir, f"run{i}", expected)
            except Exception as e:
                print(f"[run {i}/{count}] Artifact parse error: {e} -> retrying next dump...", flush=True)
                continue
            results.append({"run": i, **m})
            print(
                f"[run {i}/{count}] {'PASS' if m['verified'] else 'FAIL'} "
                f"reset={m['reset_reason']} insns={m['insns']} chk={m['chk']} "
                f"emu={m['emu_ms']}ms ({m['emu_ips']} ips) fnv32={m['lcd_fnv32']} "
                f"log={m['log_file']} png={m['lcd_png_2x']}",
                flush=True,
            )
            break

    all_ok = len(results) == count and all(r["verified"] for r in results)
    summary = {"all_verified": all_ok, "count": count, "runs": results}
    summary_path = out_dir / "summary.json"
    summary_path.write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    print(f"DONE: all_verified={all_ok} summary={summary_path}", flush=True)
    return 0 if all_ok else 1


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--capture-current", type=Path, help="Capture one bundle from current port into DIR")
    ap.add_argument("--prefix", default="boot0_rts", help="Output filename prefix for --capture-current")
    ap.add_argument("--watch-powercycles", type=int, help="Wait for N USB unplug/replug cycles")
    ap.add_argument("--out-dir", type=Path, default=Path("third_party/s3_runs"))
    ap.add_argument("--layout", type=Path, default=DEFAULT_LAYOUT, help="xnu_layout.rs the firmware was built with")
    args = ap.parse_args()
    expected = load_expected(args.layout)

    if args.capture_current is not None:
        return capture_current(args.capture_current, args.prefix, expected)
    if args.watch_powercycles is not None:
        return watch_powercycles(args.watch_powercycles, args.out_dir, expected)
    ap.error("Specify --capture-current or --watch-powercycles")
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
