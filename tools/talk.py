#!/usr/bin/env python3
"""Interactive no-reset serial chat + live audio player/recorder for esp32-xnu.

Copyright (c) 2026 haruka_apps. MIT License.

Opens the ESP32-S3 USB-Serial-JTAG port WITHOUT toggling DTR/RTS and clears
HUPCL so connecting and disconnecting do not reset the board.
Provides instant local echo with visual Backspace and suppresses duplicate
remote echoes from the board. Restores host terminal attributes on normal
exit, exceptions, USB disconnects, and termination signals.
Intercepts:
  --- ESP32XNU_AUDIO_BEGIN rate=8000 samples=N fnv32=0xXXXXXXXX ---
  ... Base64 16-bit LE signed mono PCM ...
  --- ESP32XNU_AUDIO_END fnv32=0xXXXXXXXX ---
verifies FNV-1a 32-bit, saves a WAV file, and plays it via macOS `afplay`.
Also saves any `ESP32XNU_LCD_BEGIN..END` lossless PNG dumps and writes a
sanitized `session.log` + `events.jsonl` (suitable for `tools/make_demo_mp4.py`).
"""

from __future__ import annotations

import argparse
import atexit
import base64
from collections import deque
import datetime as dt
import glob
import io
import json
import os
import pty
import re
import select
import shutil
import signal
import subprocess
import sys
import termios
import time
import wave
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import export_serial_artifacts as esa  # noqa: E402

AUDIO_BEGIN_RE = re.compile(
    r"---\s*ESP32XNU_AUDIO_BEGIN\s+rate=(\d+)\s+samples=(\d+)\s+fnv32=0x([0-9A-Fa-f]{8})\s*---"
)
AUDIO_END_RE = re.compile(
    r"---\s*ESP32XNU_AUDIO_END\s+fnv32=0x([0-9A-Fa-f]{8})\s*---"
)


def fnv1a_32_bytes(data: bytes) -> int:
    h = 0x811C9DC5
    for b in data:
        h ^= b
        h = (h * 0x01000193) & 0xFFFFFFFF
    return h


def find_port() -> str | None:
    ports = sorted(glob.glob("/dev/cu.usbmodem*"))
    return ports[0] if ports else None


def open_serial_no_reset(port: str) -> int:
    fd = os.open(port, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
    attrs = termios.tcgetattr(fd)
    attrs[0] = 0  # iflag
    attrs[1] = 0  # oflag
    # Clear HUPCL to avoid dropping DTR/RTS on close; keep CLOCAL | CREAD | CS8.
    attrs[2] = (
        attrs[2] & ~(termios.PARENB | termios.CSTOPB | termios.CSIZE | termios.HUPCL)
    ) | termios.CS8 | termios.CREAD | termios.CLOCAL
    attrs[3] = 0  # lflag
    attrs[4] = termios.B115200
    attrs[5] = termios.B115200
    termios.tcsetattr(fd, termios.TCSANOW, attrs)
    return fd


def sanitize_text(text: str) -> str:
    text = esa.MAC_RE.sub("<MAC_REDACTED>", text)
    text = esa.SERIAL_PORT_RE.sub("<PORT_REDACTED>", text)
    text = esa.USERS_PATH_RE.sub("<HOME_REDACTED>", text)
    return text


def slugify_cmd(cmd: str) -> str:
    s = re.sub(r"[^A-Za-z0-9]+", "_", cmd.strip().lower()).strip("_")
    return s[:24] if s else "voice"


def write_wav(path: Path, pcm_le16: bytes, sample_rate: int = 8000) -> None:
    with wave.open(str(path), "wb") as wf:
        wf.setnchannels(1)
        wf.setsampwidth(2)
        wf.setframerate(sample_rate)
        wf.writeframes(pcm_le16)


class TerminalGuard:
    """Enters non-canonical no-echo mode (preserving OPOST) and always restores."""

    def __init__(self, fd: int, install_signals: bool = True) -> None:
        self.fd = fd
        self.install_signals = install_signals
        self.old_attrs: list | None = None
        self._restored = False
        self._prev_handlers: dict[int, object] = {}

    def restore(self) -> None:
        if self.old_attrs is not None and not self._restored:
            self._restored = True
            try:
                termios.tcsetattr(self.fd, termios.TCSANOW, self.old_attrs)
            except Exception:
                pass

    def _handle_signal(self, signum: int, _frame) -> None:
        self.restore()
        raise SystemExit(128 + signum)

    def __enter__(self) -> "TerminalGuard":
        if not os.isatty(self.fd):
            return self
        raw = termios.tcgetattr(self.fd)
        self.old_attrs = [raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], list(raw[6])]
        self._restored = False
        atexit.register(self.restore)

        if self.install_signals:
            for sig in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT, signal.SIGQUIT):
                try:
                    self._prev_handlers[sig] = signal.getsignal(sig)
                    signal.signal(sig, self._handle_signal)
                except Exception:
                    pass

        new_attrs = [raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], list(raw[6])]
        new_attrs[0] &= ~(termios.ICRNL | termios.IXON)
        # Preserve OPOST so normal lines and tracebacks render cleanly.
        new_attrs[3] &= ~(
            termios.ICANON
            | termios.ECHO
            | termios.ECHOE
            | termios.ECHOK
            | termios.ECHONL
            | termios.ISIG
        )
        new_attrs[6][termios.VMIN] = 1
        new_attrs[6][termios.VTIME] = 0
        termios.tcsetattr(self.fd, termios.TCSANOW, new_attrs)
        return self

    def __exit__(self, _exc_type, _exc, _tb) -> None:
        self.restore()
        try:
            atexit.unregister(self.restore)
        except Exception:
            pass
        for sig, prev in self._prev_handlers.items():
            try:
                signal.signal(sig, prev)
            except Exception:
                pass
        self._prev_handlers.clear()


class LocalLineEditor:
    """Buffers the current input line with instant local echo and visual Backspace."""

    def __init__(self, echo_fn, submit_fn) -> None:
        self.echo_fn = echo_fn
        self.submit_fn = submit_fn
        self.user_buf = bytearray()
        self.esc_state = 0  # 0=normal, 1=saw ESC, 2=inside CSI/SS3 sequence

    def feed_keys(self, data: bytes) -> bool:
        """Process raw key bytes. Return False when the user requests exit."""
        for byte in data:
            if self.esc_state == 1:
                if byte in (ord("["), ord("O")):
                    self.esc_state = 2
                    continue
                self.esc_state = 0
                if byte == 0x1B:
                    self.esc_state = 1
                    continue
            elif self.esc_state == 2:
                # CSI/SS3 sequences end with a byte in 0x40..0x7E.
                if 0x40 <= byte <= 0x7E:
                    self.esc_state = 0
                continue

            if byte == 0x1B:
                self.esc_state = 1
                continue
            if byte in (0x1D, 0x03):  # Ctrl-] or Ctrl-C
                return False
            if byte == 0x04 and not self.user_buf:  # Ctrl-D on empty line
                return False
            if byte in (0x0D, 0x0A):
                self.echo_fn(b"\r\n")
                cmd = self.user_buf.decode("ascii", errors="replace")
                self.user_buf.clear()
                self.submit_fn(cmd)
            elif byte in (0x08, 0x7F):
                if self.user_buf:
                    self.user_buf.pop()
                    self.echo_fn(b"\x08 \x08")
            elif byte == 0x15:  # Ctrl-U: erase current line visually
                if self.user_buf:
                    self.echo_fn(b"\x08 \x08" * len(self.user_buf))
                    self.user_buf.clear()
            elif 0x20 <= byte <= 0x7E:
                self.user_buf.append(byte)
                self.echo_fn(bytes((byte,)))
        return True

    def clear_for_async(self) -> None:
        if self.user_buf:
            self.echo_fn(b"\r\x1b[2K")

    def redraw_after_async(self) -> None:
        if self.user_buf:
            self.echo_fn(bytes(self.user_buf))


class StreamProcessor:
    """Separates normal chat text from framed AUDIO and LCD base64 blocks."""

    def __init__(
        self,
        out_dir: Path,
        play_audio: bool = True,
        echo_fn=None,
        before_emit=None,
        after_emit=None,
    ) -> None:
        self.out_dir = out_dir
        self.out_dir.mkdir(parents=True, exist_ok=True)
        self.play_audio = play_audio and (shutil.which("afplay") is not None)
        self.echo_fn = echo_fn or (lambda b: (sys.stdout.buffer.write(b), sys.stdout.buffer.flush()))
        self.before_emit = before_emit or (lambda: None)
        self.after_emit = after_emit or (lambda: None)
        self.t0 = time.monotonic()
        self.session_fp = open(out_dir / "session.log", "w", encoding="utf-8")
        self.events_fp = open(out_dir / "events.jsonl", "w", encoding="utf-8")
        self.audio_idx = 0
        self.lcd_idx = 0
        self.last_cmd = "hello"
        self.pending_echoes: deque[str] = deque()
        self.mode = "text"  # "text" | "audio" | "lcd"
        self.line_buf = bytearray()
        self.block_meta: dict = {}
        self.block_b64 = bytearray()
        self.osc_state = 0
        self.saved_wavs: list[Path] = []
        self.saved_pngs: list[Path] = []
        self.verified_fnvs: list[int] = []

    def close(self) -> None:
        if self.line_buf:
            self._emit_text(bytes(self.line_buf))
            self.line_buf.clear()
        self.session_fp.close()
        self.events_fp.close()

    def submit_user_line(self, cmd: str) -> None:
        """Record a locally echoed user line and suppress its remote echo once."""
        clean_cmd = sanitize_text(cmd)
        self.session_fp.write(clean_cmd + "\n")
        self.session_fp.flush()
        self.pending_echoes.append(cmd)
        stripped = cmd.strip()
        if stripped:
            self.last_cmd = stripped
            self._log_event({"type": "user", "text": sanitize_text(stripped)})

    def _log_event(self, ev: dict) -> None:
        ev = dict(ev)
        ev["t"] = round(time.monotonic() - self.t0, 4)
        self.events_fp.write(json.dumps(ev, ensure_ascii=False) + "\n")
        self.events_fp.flush()

    def _emit_text(self, raw: bytes) -> None:
        txt = raw.decode("utf-8", errors="replace")
        self.before_emit()
        self.echo_fn(raw)
        self.after_emit()
        clean = sanitize_text(txt)
        self.session_fp.write(clean)
        self.session_fp.flush()
        self._log_event({"type": "text", "text": clean})

    def feed(self, data: bytes) -> None:
        for b in data:
            # Strip any stray internal OSC sequences (defensive).
            if self.mode == "text":
                if self.osc_state == 0 and b == 0x1B:
                    self.osc_state = 1
                    continue
                if self.osc_state == 1:
                    if b == ord("]"):
                        self.osc_state = 2
                        continue
                    self.osc_state = 0
                    self.line_buf.append(0x1B)
                elif self.osc_state == 2:
                    if b == 0x07:
                        self.osc_state = 0
                    elif b == 0x1B:
                        self.osc_state = 1
                    continue

            self.line_buf.append(b)
            if b == ord("\n"):
                line_bytes = bytes(self.line_buf)
                self.line_buf.clear()
                self._handle_line(line_bytes)
            elif self.mode == "text" and bytes(self.line_buf) == b"> ":
                self._emit_text(bytes(self.line_buf))
                self.line_buf.clear()

    def _handle_line(self, line_bytes: bytes) -> None:
        line_str = line_bytes.decode("utf-8", errors="replace").strip()

        if self.mode == "text":
            if "--- INTERACTIVE READY" in line_str:
                # Discard any echoes typed before the board entered interactive mode.
                self.pending_echoes.clear()
            m_a = AUDIO_BEGIN_RE.fullmatch(line_str)
            if m_a:
                self.mode = "audio"
                self.block_meta = {
                    "rate": int(m_a.group(1)),
                    "samples": int(m_a.group(2)),
                    "fnv32": int(m_a.group(3), 16),
                }
                self.block_b64.clear()
                return
            m_l = esa.LCD_BEGIN_RE.fullmatch(line_str)
            if m_l:
                self.mode = "lcd"
                self.block_meta = {
                    "w": int(m_l.group(1)),
                    "h": int(m_l.group(2)),
                    "palette": [int(x, 16) for x in m_l.group(3).split(",")],
                }
                self.block_b64.clear()
                return

            # Suppress duplicate remote echo for locally echoed command lines.
            raw_no_eol = line_bytes.decode("utf-8", errors="replace").rstrip("\r\n")
            if self.pending_echoes and raw_no_eol == self.pending_echoes[0]:
                self.pending_echoes.popleft()
                return

            self._emit_text(line_bytes)
            return

        if self.mode == "audio":
            m_end = AUDIO_END_RE.fullmatch(line_str)
            if m_end:
                end_fnv = int(m_end.group(1), 16)
                self._finish_audio(end_fnv)
                self.mode = "text"
                return
            self.block_b64.extend(line_str.encode("ascii", errors="ignore"))
            return

        if self.mode == "lcd":
            m_end = esa.LCD_END_RE.fullmatch(line_str)
            if m_end:
                exp_px = int(m_end.group(1))
                exp_fnv = int(m_end.group(2), 16)
                self._finish_lcd(exp_px, exp_fnv)
                self.mode = "text"
                return
            self.block_b64.extend(line_str.encode("ascii", errors="ignore"))

    def _finish_audio(self, end_fnv: int) -> None:
        exp_fnv = self.block_meta["fnv32"]
        exp_samples = self.block_meta["samples"]
        rate = self.block_meta["rate"]
        try:
            pcm = base64.b64decode(bytes(self.block_b64), validate=False)
        except Exception as exc:
            msg = f"\r\n[talk] AUDIO decode error: {exc}\r\n"
            self._emit_text(msg.encode("utf-8"))
            return
        got_fnv = fnv1a_32_bytes(pcm)
        ok = (len(pcm) == exp_samples * 2) and (got_fnv == exp_fnv) and (got_fnv == end_fnv)
        self.audio_idx += 1
        slug = slugify_cmd(self.last_cmd)
        wav_path = self.out_dir / f"audio_{self.audio_idx:02d}_{slug}.wav"
        write_wav(wav_path, pcm, rate)
        self.saved_wavs.append(wav_path)
        self.verified_fnvs.append(got_fnv)
        dur_s = exp_samples / max(rate, 1)
        status = "OK" if ok else f"MISMATCH(exp=0x{exp_fnv:08x},got=0x{got_fnv:08x},len={len(pcm)})"
        notice = f"[talk] audio saved: {wav_path.name} ({dur_s:.2f}s, fnv32=0x{got_fnv:08x}, {status})\r\n"
        self.before_emit()
        self.echo_fn(notice.encode("utf-8"))
        self.after_emit()
        self.session_fp.write(notice.replace("\r\n", "\n"))
        self.session_fp.flush()
        self._log_event({
            "type": "audio",
            "wav": wav_path.name,
            "rate": rate,
            "samples": exp_samples,
            "duration_s": round(dur_s, 3),
            "fnv32": f"0x{got_fnv:08x}",
            "ok": ok,
        })
        if ok and self.play_audio:
            subprocess.Popen(
                ["afplay", str(wav_path)],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )

    def _finish_lcd(self, exp_px: int, exp_fnv: int) -> None:
        w = self.block_meta["w"]
        h = self.block_meta["h"]
        pal = self.block_meta["palette"]
        try:
            raw = base64.b64decode(bytes(self.block_b64), validate=False)
            pixels = esa.decode_pal8_rle1(raw, pal, exp_px)
            got_fnv = esa.fnv1a_32_rgb565_le(pixels)
            self.lcd_idx += 1
            png_path = self.out_dir / f"lcd_{self.lcd_idx:02d}.png"
            esa.write_png_rgb888(png_path, w, h, pixels, scale=2)
            self.saved_pngs.append(png_path)
            status = "OK" if got_fnv == exp_fnv else f"MISMATCH(got=0x{got_fnv:08x})"
            notice = f"[talk] lcd saved: {png_path.name} (fnv32=0x{got_fnv:08x}, {status})\r\n"
            self.before_emit()
            self.echo_fn(notice.encode("utf-8"))
            self.after_emit()
            self._log_event({
                "type": "lcd",
                "png": png_path.name,
                "fnv32": f"0x{got_fnv:08x}",
                "ok": got_fnv == exp_fnv,
            })
        except Exception as exc:
            self.before_emit()
            self.echo_fn(f"[talk] LCD decode error: {exc}\r\n".encode("utf-8"))
            self.after_emit()


def _test_audio_block() -> None:
    import tempfile
    pcm = b"\x00\x00\x01\x10\xfe\xef\x00\x20" * 16
    fnv = fnv1a_32_bytes(pcm)
    nsamp = len(pcm) // 2
    b64 = base64.b64encode(pcm).decode("ascii")
    stream = (
        f"hello\r\n"
        f"hello, haruka_apps. I am Darwin 25.5.0 on ESP32-S3.\r\n"
        f"--- ESP32XNU_AUDIO_BEGIN rate=8000 samples={nsamp} fnv32=0x{fnv:08x} ---\r\n"
        f"{b64}\r\n"
        f"--- ESP32XNU_AUDIO_END fnv32=0x{fnv:08x} ---\r\n"
        f"> "
    ).encode("utf-8")
    captured = io.BytesIO()
    with tempfile.TemporaryDirectory() as td:
        sp = StreamProcessor(Path(td), play_audio=False, echo_fn=captured.write)
        sp.submit_user_line("hello")
        sp.feed(stream)
        sp.close()
        assert len(sp.saved_wavs) == 1, "expected 1 wav"
        assert sp.verified_fnvs == [fnv], "fnv mismatch"
        assert sp.saved_wavs[0].exists()
        with wave.open(str(sp.saved_wavs[0]), "rb") as wf:
            assert wf.getframerate() == 8000
            assert wf.getnchannels() == 1
            assert wf.readframes(nsamp) == pcm
        assert b"hello\r\n" not in captured.getvalue(), "remote echo should be suppressed"
        ev_lines = (Path(td) / "events.jsonl").read_text(encoding="utf-8").splitlines()
        assert len(ev_lines) >= 3
        print(f"  [1/3] audio & echo-dedup PASS (samples={nsamp}, fnv32=0x{fnv:08x}, events={len(ev_lines)})")


def _test_local_echo_and_backspace() -> None:
    import tempfile
    out = bytearray()
    sent = bytearray()

    def echo_fn(b: bytes) -> None:
        out.extend(b)

    with tempfile.TemporaryDirectory() as td:
        sp = StreamProcessor(Path(td), play_audio=False, echo_fn=echo_fn)
        def submit(cmd: str) -> None:
            sp.submit_user_line(cmd)
            sent.extend(cmd.encode("ascii") + b"\r")

        ed = LocalLineEditor(echo_fn=echo_fn, submit_fn=submit)
        sp.before_emit = ed.clear_for_async
        sp.after_emit = ed.redraw_after_async

        # Arrow key sequence should be ignored; Backspace erases visually; Enter submits once.
        assert ed.feed_keys(b"helx\x1b[A\x7flo\r")
        assert bytes(out) == b"helx\x08 \x08lo\r\n", f"unexpected local echo: {bytes(out)!r}"
        assert bytes(sent) == b"hello\r", f"unexpected serial tx: {bytes(sent)!r}"

        # Simulated board reply includes echoed command line.
        sp.feed(b"hello\r\nhello, haruka_apps. I am Darwin 25.5.0 on ESP32-S3.\r\n> ")
        # Test Backspace on empty line does nothing, Ctrl-U clears typed chars.
        assert ed.feed_keys(b"\x7f\x08abc\x15")
        assert bytes(out).endswith(b"> abc\x08 \x08\x08 \x08\x08 \x08"), f"unexpected ctrl-u: {bytes(out)!r}"
        # Test Ctrl-] requests exit.
        assert not ed.feed_keys(b"\x1d")
        # Test async serial text preserves mid-typed input.
        assert ed.feed_keys(b"me")
        sp.feed(b"note\r\n")
        assert bytes(out).endswith(b"\r\x1b[2Knote\r\nme"), f"unexpected async redraw: {bytes(out)!r}"
        sp.close()

        # Verify remote echo suppression: session.log has "hello" line only once.
        sess = (Path(td) / "session.log").read_text(encoding="utf-8")
        assert sess.splitlines().count("hello") == 1, f"duplicate hello in session.log: {sess!r}"
        assert b"hello\r\n" not in bytes(out), f"remote echo leaked to stdout: {bytes(out)!r}"
        print("  [2/3] local echo, Backspace, Ctrl-U, arrow filter & dedup PASS")


def _test_terminal_restore() -> None:
    master_fd, slave_fd = pty.openpty()
    try:
        orig = termios.tcgetattr(slave_fd)
        # Ensure ECHO and ICANON are initially enabled on the pty.
        orig[3] |= termios.ECHO | termios.ICANON
        termios.tcsetattr(slave_fd, termios.TCSANOW, orig)

        check_mask = (
            termios.ICANON
            | termios.ECHO
            | termios.ECHOE
            | termios.ECHOK
            | termios.ECHONL
            | termios.ISIG
        )

        # Normal exit
        with TerminalGuard(slave_fd, install_signals=False):
            mid = termios.tcgetattr(slave_fd)
            assert (mid[3] & termios.ECHO) == 0
            assert (mid[3] & termios.ICANON) == 0
            assert (mid[1] & termios.OPOST) != 0
        after_ok = termios.tcgetattr(slave_fd)
        assert (after_ok[3] & check_mask) == (orig[3] & check_mask), "lflag not restored after normal exit"

        # Exception exit
        raised = False
        try:
            with TerminalGuard(slave_fd, install_signals=False):
                mid = termios.tcgetattr(slave_fd)
                assert (mid[3] & termios.ECHO) == 0
                raise RuntimeError("boom")
        except RuntimeError:
            raised = True
        assert raised
        after_err = termios.tcgetattr(slave_fd)
        assert (after_err[3] & check_mask) == (orig[3] & check_mask), "lflag not restored after exception"

        # SIGTERM exit in subprocess inheriting the same slave pty fd
        child_code = (
            "import os, signal, sys, termios, time; "
            f"sys.path.insert(0, {str(Path(__file__).resolve().parent)!r}); "
            "import talk; "
            f"fd = {slave_fd}; "
            "g = talk.TerminalGuard(fd, install_signals=True); "
            "g.__enter__(); "
            "sys.stdout.write('READY\\n'); sys.stdout.flush(); "
            "time.sleep(10)"
        )
        proc = subprocess.Popen(
            [sys.executable, "-c", child_code],
            pass_fds=(slave_fd,),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        assert proc.stdout is not None
        ready = proc.stdout.readline().decode("utf-8", errors="replace").strip()
        assert ready == "READY", f"child failed to start: {ready!r}"
        mid_sig = termios.tcgetattr(slave_fd)
        assert (mid_sig[3] & termios.ECHO) == 0
        proc.terminate()
        proc.wait(timeout=5)
        after_sig = termios.tcgetattr(slave_fd)
        assert (after_sig[3] & check_mask) == (orig[3] & check_mask), "lflag not restored after SIGTERM"
        print("  [3/3] TerminalGuard restore (normal / exception / SIGTERM) PASS")
    finally:
        os.close(master_fd)
        os.close(slave_fd)


def run_self_test() -> int:
    _test_audio_block()
    _test_local_echo_and_backspace()
    _test_terminal_restore()
    print("talk.py self-test PASS")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--port", default=None, help="Serial device path (auto-detect /dev/cu.usbmodem*)")
    ap.add_argument("--out-dir", type=Path, default=None, help="Directory for session.log, events.jsonl, WAVs, PNGs")
    ap.add_argument("--no-play", action="store_true", help="Save WAV files without calling afplay")
    ap.add_argument("--self-test", action="store_true", help="Run offline decode/echo/pty tests (no serial port)")
    args = ap.parse_args()

    if args.self_test:
        return run_self_test()

    port = args.port or find_port()
    if not port:
        print("Error: no /dev/cu.usbmodem* port found.", file=sys.stderr)
        return 1

    ts = dt.datetime.now(dt.timezone.utc).strftime("%Y%m%d_%H%M%SZ")
    out_dir = args.out_dir or (Path("captures") / f"talk_{ts}")
    stdin_fd = sys.stdin.fileno()
    sp = StreamProcessor(out_dir, play_audio=not args.no_play)
    fd: int | None = None
    tty_guard = TerminalGuard(stdin_fd, install_signals=True)

    def echo_local(b: bytes) -> None:
        sys.stdout.buffer.write(b)
        sys.stdout.buffer.flush()

    def write_serial_all(data: bytes) -> None:
        if fd is None:
            return
        view = memoryview(data)
        sent = 0
        while sent < len(data):
            try:
                n = os.write(fd, view[sent:])
                if n <= 0:
                    break
                sent += n
            except BlockingIOError:
                time.sleep(0.005)

    def submit_cmd(cmd: str) -> None:
        sp.submit_user_line(cmd)
        write_serial_all(cmd.encode("ascii", errors="replace") + b"\r")

    editor = LocalLineEditor(echo_fn=echo_local, submit_fn=submit_cmd)
    sp.before_emit = editor.clear_for_async
    sp.after_emit = editor.redraw_after_async

    print(f"[talk] connected (no-reset, ~HUPCL | CLOCAL) -> saving to {out_dir}")
    print("[talk] type commands (hello, help, uname, mem, say konnichiwa); Ctrl-] to quit.")

    try:
        fd = open_serial_no_reset(port)
        with tty_guard:
            while True:
                rlist, _, _ = select.select([fd, stdin_fd], [], [], 0.1)
                if fd in rlist:
                    try:
                        chunk = os.read(fd, 4096)
                        if not chunk:
                            print("\r\n[talk] serial disconnected.")
                            break
                        sp.feed(chunk)
                    except BlockingIOError:
                        pass
                    except OSError as exc:
                        print(f"\r\n[talk] serial read error: {exc}")
                        break
                if stdin_fd in rlist:
                    try:
                        ch = os.read(stdin_fd, 256)
                    except OSError:
                        break
                    if not ch:
                        break
                    try:
                        if not editor.feed_keys(ch):
                            break
                    except OSError as exc:
                        print(f"\r\n[talk] serial write error: {exc}")
                        break
    except KeyboardInterrupt:
        pass
    finally:
        # Restore terminal first so any subsequent message prints normally.
        tty_guard.restore()
        if fd is not None:
            try:
                os.close(fd)
            except OSError:
                pass
        sp.close()
        print(f"\n[talk] closed (no reset). Saved {len(sp.saved_wavs)} WAV(s), {len(sp.saved_pngs)} PNG(s) in {out_dir}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
