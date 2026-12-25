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
import fcntl
import glob
import json
import os
import re
import select
import struct
import sys
import termios
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import export_serial_artifacts as exp  # noqa: E402

DEFAULT_LAYOUT = Path(__file__).resolve().parent.parent / "firmware/esp32s3/src/xnu_layout.rs"
EXPECTED_BANNER_PREFIX = "Darwin Kernel Version 25.5.0:"
EXPECTED_VM_PAGE_PREFIX = "vm_page_bootstrap:"
EXPECTED_BSD_COPY_PREFIX = "Copyright (c) 1982"
EXPECTED_HELLO_PREFIX = "hello from haruka_apps"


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
    vm_page = None
    bsd_copy = None
    hello = None
    ro_err = None
    peak_pages = None
    pool_pages = None
    hot_used = None
    peak_comp_pages = None
    sw_evict = None
    sw_evict_z = None
    sw_evict_fl = None
    sw_evict_cmp = None
    sw_evict_raw = None
    sw_reload = None
    sw_reload_z = None
    sw_reload_fl = None
    sw_reload_dec = None
    sw_reload_raw = None
    sw_compact = None
    sw_verify_ok = None
    passed = False
    reset_reason = None
    error_lines: list[str] = []
    last_chk_ok = None

    for raw in log_text.splitlines():
        line = raw.strip()
        if line.startswith(EXPECTED_BANNER_PREFIX):
            banner = line
        if line.startswith(EXPECTED_VM_PAGE_PREFIX):
            vm_page = line
        if line.startswith(EXPECTED_BSD_COPY_PREFIX):
            bsd_copy = line
        if line.startswith(EXPECTED_HELLO_PREFIX):
            hello = line
        if line.startswith("CHK ") and " OK " in line:
            last_chk_ok = line
        if line.startswith("ERR:") or line.startswith("*** PANIC"):
            error_lines.append(line)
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
        m = re.search(r"MEM\s+pk=(\d+)/(\d+)p\s+h=(\d+)\s+c=(\d+)p", line)
        if m:
            peak_pages = int(m.group(1))
            pool_pages = int(m.group(2))
            hot_used = int(m.group(3))
            peak_comp_pages = int(m.group(4))
        m = re.search(
            r"SW\s+evict=(\d+)\s+\(z=(\d+)\s+fl=(\d+)\s+cmp=(\d+)\s+raw=(\d+)\)\s+"
            r"reload=(\d+)\s+\(z=(\d+)\s+fl=(\d+)\s+dec=(\d+)\s+raw=(\d+)\)\s+"
            r"compact=(\d+)\s+verify_ok=(\d+)",
            line,
        )
        if m:
            sw_evict = int(m.group(1))
            sw_evict_z = int(m.group(2))
            sw_evict_fl = int(m.group(3))
            sw_evict_cmp = int(m.group(4))
            sw_evict_raw = int(m.group(5))
            sw_reload = int(m.group(6))
            sw_reload_z = int(m.group(7))
            sw_reload_fl = int(m.group(8))
            sw_reload_dec = int(m.group(9))
            sw_reload_raw = int(m.group(10))
            sw_compact = int(m.group(11))
            sw_verify_ok = int(m.group(12))
        m = re.search(r"RO_ERR=(\d+)", line)
        if m:
            ro_err = int(m.group(1))
        if line.startswith("PASS "):
            passed = True

    require_bsd = expected["insns"] > 50_000_000
    require_hello = expected["insns"] > 100_000_000
    ro_ok = (ro_err == 0) if ro_err is not None else (sw_evict is not None and not error_lines)
    sw_ok = True
    exp_sw = expected.get("expect_sw") or {}
    if sw_evict is not None:
        if sw_verify_ok != (sw_reload_dec + sw_reload_raw):
            sw_ok = False
    if exp_sw.get("evict") is not None and sw_evict != exp_sw["evict"]:
        sw_ok = False
    if exp_sw.get("evict_cmp") is not None and sw_evict_cmp != exp_sw["evict_cmp"]:
        sw_ok = False
    if exp_sw.get("reload") is not None and sw_reload != exp_sw["reload"]:
        sw_ok = False
    if exp_sw.get("reload_dec") is not None and sw_reload_dec != exp_sw["reload_dec"]:
        sw_ok = False
    if exp_sw.get("verify_ok") is not None and sw_verify_ok != exp_sw["verify_ok"]:
        sw_ok = False
    if exp_sw.get("peak_pages") is not None and peak_pages != exp_sw["peak_pages"]:
        sw_ok = False

    verified = (
        passed
        and banner is not None
        and (not require_bsd or bsd_copy is not None)
        and (not require_hello or hello is not None)
        and insns == expected["insns"]
        and chk_ok == expected["chk"]
        and (final_chk or "").upper() == expected["final_chk"].upper()
        and ro_ok
        and sw_ok
        and not error_lines
    )
    return {
        "verified": verified,
        "reset_reason": reset_reason,
        "banner": banner,
        "vm_page": vm_page,
        "bsd_copy": bsd_copy,
        "hello": hello,
        "insns": insns,
        "chk": chk_ok,
        "last_chk_ok": last_chk_ok,
        "error_lines": error_lines,
        "final_pc": final_pc,
        "final_chk": final_chk,
        "emu_ms": emu_ms,
        "emu_ips": emu_ips,
        "wall_ms": wall_ms,
        "wall_ips": wall_ips,
        "ro_err": ro_err,
        "peak_pages": peak_pages,
        "pool_pages": pool_pages,
        "hot_used": hot_used,
        "peak_comp_pages": peak_comp_pages,
        "sw_evict": sw_evict,
        "sw_evict_z": sw_evict_z,
        "sw_evict_fl": sw_evict_fl,
        "sw_evict_cmp": sw_evict_cmp,
        "sw_evict_raw": sw_evict_raw,
        "sw_reload": sw_reload,
        "sw_reload_z": sw_reload_z,
        "sw_reload_fl": sw_reload_fl,
        "sw_reload_dec": sw_reload_dec,
        "sw_reload_raw": sw_reload_raw,
        "sw_compact": sw_compact,
        "sw_verify_ok": sw_verify_ok,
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


LIVE_PREFIXES = (
    "=== esp32-xnu",
    "fw=",
    "Darwin Kernel Version",
    "vm_page_bootstrap:",
    "CHK ",
    "Copyright (c) 1982",
    "hello from haruka_apps",
    "MEM ",
    "SW ",
    "ERR:",
    "PASS ",
    "*** PANIC",
)


def trigger_serial_reset(port: str) -> None:
    """Pulse RTS on ESP32-S3 USB-Serial-JTAG to trigger a chip reset."""
    fd = os.open(port, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
    try:
        status = struct.unpack("i", fcntl.ioctl(fd, termios.TIOCMGET, struct.pack("i", 0)))[0]
        # DTR=0, RTS=1 -> hold 100 ms -> RTS=0
        status = (status & ~termios.TIOCM_DTR) | termios.TIOCM_RTS
        fcntl.ioctl(fd, termios.TIOCMSET, struct.pack("i", status))
        time.sleep(0.1)
        status &= ~termios.TIOCM_RTS
        fcntl.ioctl(fd, termios.TIOCMSET, struct.pack("i", status))
    finally:
        os.close(fd)


def read_one_bundle(port: str, timeout_s: float = 45.0, live_log: bool = False) -> bytes | None:
    try:
        fd = open_raw_readonly(port)
    except OSError:
        return None
    buf = bytearray()
    line_buf = bytearray()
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
            if live_log:
                for b in chunk:
                    if b == 0x0A:
                        ln = line_buf.decode("utf-8", errors="replace").strip()
                        if ln.startswith(LIVE_PREFIXES):
                            print(f"  [live] {ln}", flush=True)
                        line_buf.clear()
                    elif b != 0x0D and len(line_buf) < 256:
                        line_buf.append(b)
            if has_complete_bundle(bytes(buf)):
                return bytes(buf)
        return None
    finally:
        try:
            os.close(fd)
        except OSError:
            pass


def capture_current(out_dir: Path, prefix: str, expected: dict, boot_timeout: float, trigger: str = "capture_current") -> int:
    port = find_port()
    if not port:
        print("ERR: no USB serial device found", flush=True)
        return 1
    raw = read_one_bundle(port, timeout_s=boot_timeout, live_log=True)
    if raw is None:
        print("ERR: timed out waiting for complete log+LCD bundle", flush=True)
        return 1
    m = save_artifacts(raw, out_dir, prefix, expected)
    m["trigger"] = trigger
    metrics_path = out_dir / f"{prefix}_metrics.json"
    metrics_path.write_text(json.dumps(m, indent=2) + "\n", encoding="utf-8")
    print(
        f"[{prefix} ({trigger})] verified={m['verified']} reset={m['reset_reason']} "
        f"insns={m['insns']} chk={m['chk']} emu={m['emu_ms']}ms ({m['emu_ips']} ips) "
        f"wall={m['wall_ms']}ms ({m['wall_ips']} ips) pk={m['peak_pages']}/{m['pool_pages']}p "
        f"ev={m['sw_evict']}(cmp={m['sw_evict_cmp']}) rl={m['sw_reload']}(dec={m['sw_reload_dec']}) "
        f"ok={m['sw_verify_ok']} fnv32={m['lcd_fnv32']} "
        f"log={m['log_file']} png={m['lcd_png']} png2x={m['lcd_png_2x']}",
        flush=True,
    )
    if not m["verified"]:
        print(f"[{prefix}] FIRST DIVERGENCE: last_chk_ok={m['last_chk_ok']} errors={m['error_lines']}", flush=True)
    return 0 if m["verified"] else 1


def watch_powercycles(count: int, out_dir: Path, expected: dict, boot_timeout: float) -> int:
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
            raw = read_one_bundle(port, timeout_s=boot_timeout)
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


def watch_hybrid(powercycles: int, serial_resets: int, out_dir: Path, expected: dict, boot_timeout: float, start_run: int = 1) -> int:
    out_dir.mkdir(parents=True, exist_ok=True)
    count = powercycles + serial_resets
    total = start_run + count - 1
    results: list[dict] = []
    summary_path = out_dir / (f"summary_{start_run}_{total}.json" if start_run > 1 else "summary.json")

    for offset in range(count):
        i = start_run + offset
        trigger = "usb_power_cycle" if offset < powercycles else "serial_rts_reset"
        if trigger == "usb_power_cycle":
            if find_port() is not None:
                print(f"[run {i}/{total} ({trigger})] Waiting for USB unplug...", flush=True)
                while find_port() is not None:
                    time.sleep(0.1)
            print(f"[run {i}/{total} ({trigger})] USB disconnected -> waiting for replug...", flush=True)
            while True:
                port = find_port()
                while port is None:
                    time.sleep(0.1)
                    port = find_port()
                time.sleep(0.15)
                print(f"[run {i}/{total} ({trigger})] USB reconnected -> capturing boot log & LCD...", flush=True)
                raw = read_one_bundle(port, timeout_s=boot_timeout, live_log=True)
                if raw is None:
                    print(f"[run {i}/{total} ({trigger})] Disconnected/incomplete -> waiting for replug...", flush=True)
                    while find_port() is not None:
                        time.sleep(0.1)
                    continue
                break
        else:
            port = find_port()
            while port is None:
                time.sleep(0.1)
                port = find_port()
            print(f"[run {i}/{total} ({trigger})] Pulsing RTS to reset board...", flush=True)
            trigger_serial_reset(port)
            # Wait briefly in case USB-Serial-JTAG re-enumerates after reset.
            time.sleep(0.5)
            port = find_port()
            while port is None:
                time.sleep(0.1)
                port = find_port()
            print(f"[run {i}/{total} ({trigger})] Capturing boot log & LCD...", flush=True)
            raw = read_one_bundle(port, timeout_s=boot_timeout, live_log=True)
            if raw is None:
                print(f"[run {i}/{total} ({trigger})] FAIL: timeout waiting for complete bundle", flush=True)
                results.append({"run": i, "trigger": trigger, "verified": False, "error_lines": ["timeout"]})
                summary_path.write_text(json.dumps({"all_verified": False, "count": total, "runs": results}, indent=2) + "\n", encoding="utf-8")
                return 1

        try:
            m = save_artifacts(raw, out_dir, f"run{i}", expected)
        except Exception as e:
            print(f"[run {i}/{total} ({trigger})] FAIL: artifact parse error: {e}", flush=True)
            results.append({"run": i, "trigger": trigger, "verified": False, "error_lines": [str(e)]})
            summary_path.write_text(json.dumps({"all_verified": False, "count": total, "runs": results}, indent=2) + "\n", encoding="utf-8")
            return 1

        results.append({"run": i, "trigger": trigger, **m})
        print(
            f"[run {i}/{total} ({trigger})] {'PASS' if m['verified'] else 'FAIL'} "
            f"reset={m['reset_reason']} insns={m['insns']} chk={m['chk']} "
            f"emu={m['emu_ms']}ms ({m['emu_ips']} ips) pk={m['peak_pages']}/{m['pool_pages']}p "
            f"ev={m['sw_evict']}(cmp={m['sw_evict_cmp']}) rl={m['sw_reload']}(dec={m['sw_reload_dec']}) "
            f"ok={m['sw_verify_ok']} fnv32={m['lcd_fnv32']} "
            f"log={m['log_file']} png={m['lcd_png_2x']}",
            flush=True,
        )
        if not m["verified"]:
            print(f"[run {i}/{total}] FIRST DIVERGENCE: last_chk_ok={m['last_chk_ok']} errors={m['error_lines']}", flush=True)
            summary_path.write_text(json.dumps({"all_verified": False, "count": count, "runs": results}, indent=2) + "\n", encoding="utf-8")
            return 1

    all_ok = len(results) == count and all(r["verified"] for r in results)
    summary = {"all_verified": all_ok, "count": count, "runs": results}
    summary_path.write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    print(f"DONE: all_verified={all_ok} summary={summary_path}", flush=True)
    return 0 if all_ok else 1


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--capture-current", type=Path, help="Capture one bundle from current port into DIR")
    ap.add_argument("--prefix", default="boot0_rts", help="Output filename prefix for --capture-current")
    ap.add_argument("--trigger", default="capture_current", help="Trigger label recorded in metrics JSON")
    ap.add_argument("--watch-powercycles", type=int, help="Wait for N USB unplug/replug cycles")
    ap.add_argument("--watch-hybrid", action="store_true", help="Run power-cycles followed by serial RTS resets")
    ap.add_argument("--powercycles", type=int, default=1, help="Number of USB power-cycles in --watch-hybrid")
    ap.add_argument("--serial-resets", type=int, default=2, help="Number of serial RTS resets in --watch-hybrid")
    ap.add_argument("--start-run", type=int, default=1, help="Starting run index for --watch-hybrid")
    ap.add_argument("--out-dir", type=Path, default=Path("third_party/s3_runs"))
    ap.add_argument("--layout", type=Path, default=DEFAULT_LAYOUT, help="xnu_layout.rs the firmware was built with")
    ap.add_argument("--boot-timeout", type=float, default=600.0, help="Seconds to wait for a complete boot bundle")
    ap.add_argument("--expect-evict", type=int)
    ap.add_argument("--expect-evict-cmp", type=int)
    ap.add_argument("--expect-reload", type=int)
    ap.add_argument("--expect-reload-dec", type=int)
    ap.add_argument("--expect-verify-ok", type=int)
    ap.add_argument("--expect-peak-pages", type=int)
    args = ap.parse_args()
    expected = load_expected(args.layout)
    expected["expect_sw"] = {
        "evict": args.expect_evict,
        "evict_cmp": args.expect_evict_cmp,
        "reload": args.expect_reload,
        "reload_dec": args.expect_reload_dec,
        "verify_ok": args.expect_verify_ok,
        "peak_pages": args.expect_peak_pages,
    }

    if args.capture_current is not None:
        return capture_current(args.capture_current, args.prefix, expected, args.boot_timeout, args.trigger)
    if args.watch_hybrid:
        return watch_hybrid(args.powercycles, args.serial_resets, args.out_dir, expected, args.boot_timeout, args.start_run)
    if args.watch_powercycles is not None:
        return watch_powercycles(args.watch_powercycles, args.out_dir, expected, args.boot_timeout)
    ap.error("Specify --capture-current, --watch-powercycles, or --watch-hybrid")
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
