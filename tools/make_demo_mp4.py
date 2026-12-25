#!/usr/bin/env python3
"""Render a camera-free 640x480 demo MP4 (LCD + real XNU voice) with fast-forward badge.

Copyright (c) 2026 haruka_apps. MIT License.

Uses exact 8x8 bitmap glyphs parsed from `firmware/esp32s3/src/font.rs`,
renders the 320x240 ILI9341 layout (18 text rows + 48px waveform strip)
scaled 2x nearest-neighbor to 640x480, overlays a small macOS CoreGraphics
"待ち時間は早送り" badge when idle/compute wait times are compressed, and
muxes the unmodified 8 kHz XNU WAV audio with `ffmpeg`.
"""

from __future__ import annotations

import argparse
import json
import re
import struct
import subprocess
import tempfile
import wave
from pathlib import Path

W, H = 320, 240
SCALE = 2
OUT_W, OUT_H = W * SCALE, H * SCALE
COLS, ROWS = 40, 18
CELL_H, TOP_MARGIN = 10, 4
WAVE_Y0, WAVE_H = 188, 48
WAVE_MID, WAVE_AMP = WAVE_Y0 + WAVE_H // 2, 20

BG = (0, 0, 0)
WHITE = (255, 255, 255)
GREEN = (0, 255, 0)
CYAN = (0, 255, 255)
GRAY = (132, 130, 132)

FONT_RS = Path(__file__).resolve().parent.parent / "firmware/esp32s3/src/font.rs"
FPS = 15
SR = 8000


def load_font_8x8(path: Path = FONT_RS) -> list[list[int]]:
    txt = path.read_text(encoding="utf-8")
    glyphs: list[list[int]] = []
    for m in re.finditer(r"\[((?:\s*0x[0-9A-Fa-f]{2}\s*,?){8})\]", txt):
        vals = [int(x, 16) for x in re.findall(r"0x[0-9A-Fa-f]{2}", m.group(1))]
        if len(vals) == 8:
            glyphs.append(vals)
    if len(glyphs) < 95:
        raise RuntimeError(f"Expected >= 95 glyphs in {path}, got {len(glyphs)}")
    return glyphs


class LcdCanvas:
    def __init__(self, glyphs: list[list[int]]) -> None:
        self.glyphs = glyphs
        self.lines = [[32] * COLS for _ in range(ROWS)]
        self.colors = [WHITE] * ROWS
        self.row = 0
        self.col = 0
        self.wave_min = [0] * W
        self.wave_max = [0] * W
        self.wave_cols = 0
        self.wave_color = CYAN

    def scroll_up(self) -> None:
        for r in range(ROWS - 1):
            self.lines[r] = self.lines[r + 1][:]
            self.colors[r] = self.colors[r + 1]
        self.lines[ROWS - 1] = [32] * COLS
        self.colors[ROWS - 1] = WHITE
        self.row = ROWS - 1
        self.col = 0

    def print_line(self, color: tuple[int, int, int], text: str) -> None:
        if self.row >= ROWS:
            self.scroll_up()
        r = self.row
        self.lines[r] = [32] * COLS
        b = text.encode("ascii", errors="replace")[:COLS]
        for i, ch in enumerate(b):
            self.lines[r][i] = ch
        self.colors[r] = color
        self.row += 1
        self.col = 0

    def put_text(self, color: tuple[int, int, int], text: str) -> None:
        for ch in text:
            if ch == "\r":
                self.col = 0
            elif ch == "\n":
                self.col = 0
                self.row += 1
                if self.row >= ROWS:
                    self.scroll_up()
            elif ch in ("\x08", "\x7f"):
                if self.col > 0:
                    self.col -= 1
                    self.lines[self.row][self.col] = 32
            elif 0x20 <= ord(ch) <= 0x7E:
                if self.col >= COLS:
                    self.col = 0
                    self.row += 1
                    if self.row >= ROWS:
                        self.scroll_up()
                self.lines[self.row][self.col] = ord(ch)
                self.colors[self.row] = color
                self.col += 1

    def set_wave_from_samples(self, samples: list[int], cols: int, color: tuple[int, int, int]) -> None:
        self.wave_min = [0] * W
        self.wave_max = [0] * W
        self.wave_color = color
        inner = W - 2
        total = max(len(samples), 1)
        cols = max(0, min(cols, inner))
        self.wave_cols = cols
        for x in range(1, cols + 1):
            s0 = ((x - 1) * total) // inner
            s1 = max(s0 + 1, (x * total) // inner)
            seg = samples[s0:min(s1, len(samples))]
            if not seg:
                continue
            mn = min(seg)
            mx = max(seg)
            lo = max(-WAVE_AMP, min(WAVE_AMP, (mn * WAVE_AMP) // 26000))
            hi = max(-WAVE_AMP, min(WAVE_AMP, (mx * WAVE_AMP) // 26000))
            self.wave_min[x] = min(lo, hi)
            self.wave_max[x] = max(lo, hi)

    def render_rgb24(self) -> bytes:
        fb = bytearray(W * H * 3)
        # Text area
        for r in range(ROWS):
            fg = self.colors[r]
            y_base = TOP_MARGIN + r * CELL_H
            for c in range(COLS):
                code = self.lines[r][c]
                if code < 0x20 or code > 0x7E:
                    continue
                g = self.glyphs[code - 0x20]
                x_base = c * 8
                for sub in range(8):
                    bits = g[sub]
                    if bits == 0:
                        continue
                    row_off = (y_base + sub) * W * 3
                    for bit in range(8):
                        if bits & (0x80 >> bit):
                            o = row_off + (x_base + bit) * 3
                            fb[o] = fg[0]
                            fb[o + 1] = fg[1]
                            fb[o + 2] = fg[2]
        # Waveform strip
        for x in range(W):
            for y in (WAVE_Y0, WAVE_Y0 + WAVE_H - 1):
                o = (y * W + x) * 3
                fb[o] = GRAY[0]; fb[o + 1] = GRAY[1]; fb[o + 2] = GRAY[2]
        for y in range(WAVE_Y0, WAVE_Y0 + WAVE_H):
            for x in (0, W - 1):
                o = (y * W + x) * 3
                fb[o] = GRAY[0]; fb[o + 1] = GRAY[1]; fb[o + 2] = GRAY[2]
        for x in range(1, W - 1):
            o = (WAVE_MID * W + x) * 3
            fb[o] = GRAY[0]; fb[o + 1] = GRAY[1]; fb[o + 2] = GRAY[2]
        wc = self.wave_color
        for x in range(1, min(self.wave_cols, W - 2) + 1):
            lo = self.wave_min[x]
            hi = self.wave_max[x]
            for dy in range(lo, hi + 1):
                y = WAVE_MID + dy
                o = (y * W + x) * 3
                fb[o] = wc[0]; fb[o + 1] = wc[1]; fb[o + 2] = wc[2]
        return bytes(fb)


def read_wav_mono16(path: Path) -> tuple[int, list[int]]:
    with wave.open(str(path), "rb") as wf:
        sr = wf.getframerate()
        raw = wf.readframes(wf.getnframes())
    samples = list(struct.unpack(f"<{len(raw) // 2}h", raw))
    return sr, samples


def render_badge_png(out_png: Path, text: str) -> None:
    swift_code = f"""
import AppKit
let text = "{text}" as NSString
let font = NSFont.systemFont(ofSize: 13, weight: .medium)
let attrs: [NSAttributedString.Key: Any] = [
    .font: font,
    .foregroundColor: NSColor(calibratedWhite: 0.95, alpha: 0.95),
]
let size = text.size(withAttributes: attrs)
let padX: CGFloat = 8
let padY: CGFloat = 4
let imgW = Int(ceil(size.width + padX * 2))
let imgH = Int(ceil(size.height + padY * 2))
let rep = NSBitmapImageRep(
    bitmapDataPlanes: nil, pixelsWide: imgW, pixelsHigh: imgH,
    bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
    colorSpaceName: .calibratedRGB, bytesPerRow: 0, bitsPerPixel: 0
)!
NSGraphicsContext.saveGraphicsState()
NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
NSColor(calibratedWhite: 0.08, alpha: 0.80).setFill()
let path = NSBezierPath(roundedRect: NSRect(x: 0, y: 0, width: imgW, height: imgH), xRadius: 4, yRadius: 4)
path.fill()
text.draw(at: NSPoint(x: padX, y: padY), withAttributes: attrs)
NSGraphicsContext.restoreGraphicsState()
let data = rep.representation(using: .png, properties: [:])!
try data.write(to: URL(fileURLWithPath: "{out_png}"))
"""
    subprocess.run(
        ["swift", "-module-cache-path", str(out_png.parent / "modcache"), "-e", swift_code],
        check=True,
    )


def build_segments_from_wav_demo(hello_wav: Path, konnichiwa_wav: Path) -> list[dict]:
    _, s_hello = read_wav_mono16(hello_wav)
    _, s_kon = read_wav_mono16(konnichiwa_wav)
    return [
        {
            "prompt": "hello",
            "reply": "hello, haruka_apps. I am Darwin 25.5.0\non ESP32-S3.\n",
            "samples": s_hello,
        },
        {
            "prompt": "say konnichiwa",
            "reply": "saying: konnichiwa\n",
            "samples": s_kon,
        },
    ]


def build_segments_from_session(session_dir: Path) -> list[dict]:
    ev_path = session_dir / "events.jsonl"
    events = [json.loads(ln) for ln in ev_path.read_text(encoding="utf-8").splitlines() if ln.strip()]
    segs: list[dict] = []
    cur_cmd = ""
    cur_reply: list[str] = []
    for ev in events:
        t = ev.get("type")
        if t == "user":
            if cur_cmd and cur_reply:
                segs.append({"prompt": cur_cmd, "reply": "".join(cur_reply), "samples": None})
            cur_cmd = ev.get("text", "")
            cur_reply = []
        elif t == "text":
            txt = ev.get("text", "")
            if txt not in ("> ",):
                cur_reply.append(txt.replace("\r", ""))
        elif t == "audio":
            wav_p = session_dir / ev["wav"]
            samples = read_wav_mono16(wav_p)[1] if wav_p.exists() else []
            segs.append({
                "prompt": cur_cmd or "hello",
                "reply": "".join(cur_reply),
                "samples": samples,
            })
            cur_cmd = ""
            cur_reply = []
    if cur_cmd and cur_reply:
        segs.append({"prompt": cur_cmd, "reply": "".join(cur_reply), "samples": None})
    return segs


def encode_mp4(
    segments: list[dict],
    out_mp4: Path,
    badge_text: str | None = "待ち時間は早送り",
) -> None:
    glyphs = load_font_8x8()
    canvas = LcdCanvas(glyphs)
    canvas.print_line(CYAN, "=== esp32-xnu 0.7.0 (XNU 25.5.0) ===")
    canvas.print_line(WHITE, "Darwin Kernel Version 25.5.0")
    canvas.print_line(GREEN, "hello from haruka_apps")
    canvas.print_line(CYAN, "INTERACTIVE READY")
    canvas.put_text(GREEN, "> ")

    audio_pcm = bytearray()
    frames_rgb: list[bytes] = []

    def push_frame(silence_samples: int) -> None:
        frames_rgb.append(canvas.render_rgb24())
        audio_pcm.extend(b"\x00\x00" * silence_samples)

    spf = SR // FPS  # ~533 samples per video frame (exact accumulation below)
    sample_acc = 0

    def emit_with_audio(samples_slice: list[int]) -> None:
        nonlocal sample_acc
        frames_rgb.append(canvas.render_rgb24())
        audio_pcm.extend(struct.pack(f"<{len(samples_slice)}h", *samples_slice))
        sample_acc += len(samples_slice)

    # Brief intro hold (0.4 s)
    for _ in range(6):
        push_frame(spf)

    for seg in segments:
        # Type command cleanly
        canvas.put_text(GREEN, seg["prompt"] + "\n")
        for _ in range(4):
            push_frame(spf)
        # Show text reply immediately BEFORE waveform synthesis starts
        reply = seg["reply"]
        if reply:
            canvas.put_text(GREEN, reply)
            for _ in range(5):
                push_frame(spf)
        samples = seg["samples"]
        if samples:
            # Fast-forwarded progressive CYAN waveform computation (~0.9 s animation)
            gen_frames = 14
            for i in range(1, gen_frames + 1):
                cols = ((W - 2) * i) // gen_frames
                canvas.set_wave_from_samples(samples, cols, CYAN)
                push_frame(spf)
            # Play unmodified real XNU WAV audio with GREEN waveform
            canvas.set_wave_from_samples(samples, W - 2, GREEN)
            total = len(samples)
            n_vid = max(1, (total * FPS + SR - 1) // SR)
            for fi in range(n_vid):
                a0 = (fi * total) // n_vid
                a1 = ((fi + 1) * total) // n_vid
                emit_with_audio(samples[a0:a1])
            for _ in range(5):
                push_frame(spf)
        canvas.put_text(GREEN, "> ")
        for _ in range(4):
            push_frame(spf)

    out_mp4.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as td:
        td_p = Path(td)
        raw_vid = td_p / "video.rgb"
        raw_wav = td_p / "audio.wav"
        raw_vid.write_bytes(b"".join(frames_rgb))
        with wave.open(str(raw_wav), "wb") as wf:
            wf.setnchannels(1)
            wf.setsampwidth(2)
            wf.setframerate(SR)
            wf.writeframes(bytes(audio_pcm))

        cmd = [
            "ffmpeg", "-y", "-hide_banner", "-loglevel", "error",
            "-f", "rawvideo", "-pix_fmt", "rgb24", "-s", f"{W}x{H}", "-r", str(FPS),
            "-i", str(raw_vid),
            "-i", str(raw_wav),
        ]
        if badge_text:
            badge_png = td_p / "badge.png"
            render_badge_png(badge_png, badge_text)
            cmd += [
                "-i", str(badge_png),
                "-filter_complex",
                f"[0:v]scale={OUT_W}:{OUT_H}:flags=neighbor[bg];[bg][2:v]overlay=W-w-8:344[v]",
                "-map", "[v]", "-map", "1:a",
            ]
        else:
            cmd += ["-vf", f"scale={OUT_W}:{OUT_H}:flags=neighbor", "-map", "0:v", "-map", "1:a"]

        cmd += [
            "-c:v", "libx264", "-pix_fmt", "yuv420p", "-crf", "20", "-preset", "fast",
            "-c:a", "aac", "-b:a", "64k", "-shortest",
            str(out_mp4),
        ]
        subprocess.run(cmd, check=True)
    print(f"wrote {out_mp4} ({len(frames_rgb)} frames, {out_mp4.stat().st_size} bytes)")


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("session_dir", nargs="?", type=Path, default=None, help="Directory created by tools/talk.py")
    ap.add_argument("--wav-demo", nargs=2, type=Path, metavar=("HELLO_WAV", "KONNICHIWA_WAV"),
                    help="Build preview MP4 directly from hello.wav and konnichiwa.wav")
    ap.add_argument("--out", type=Path, required=True, help="Output MP4 path")
    ap.add_argument("--no-badge", action="store_true", help="Omit fast-forward corner notice")
    args = ap.parse_args()

    if args.wav_demo:
        segs = build_segments_from_wav_demo(args.wav_demo[0], args.wav_demo[1])
    elif args.session_dir:
        segs = build_segments_from_session(args.session_dir)
    else:
        ap.error("specify session_dir or --wav-demo HELLO_WAV KONNICHIWA_WAV")
    if not segs:
        print("Error: no segments found.", flush=True)
        return 1
    badge = None if args.no_badge else "待ち時間は早送り"
    encode_mp4(segs, args.out, badge_text=badge)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
