#!/usr/bin/env bash
# Build the minimal static ARM64 PID 1 shell with ad-hoc code signature.
#
# Copyright (c) 2026 haruka_apps. MIT License.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="${1:-$ROOT/third_party/meas/b_64m/init}"
mkdir -p "$(dirname "$OUT")"

TMPDIR_OBJ="$(mktemp -d)"
trap 'rm -rf "$TMPDIR_OBJ"' EXIT

clang -arch arm64 -Os -ffreestanding -fno-stack-protector -fno-builtin \
  -fno-vectorize -fno-slp-vectorize \
  -c "$ROOT/init/shell.c" -o "$TMPDIR_OBJ/shell.o"
clang -arch arm64 -O2 -ffreestanding -fno-stack-protector -fno-builtin \
  -fno-vectorize -fno-slp-vectorize \
  -c "$ROOT/init/synth.c" -o "$TMPDIR_OBJ/synth.o"
clang -arch arm64 -nostdlib -static \
  -Wl,-e,__start \
  -Wl,-adhoc_codesign \
  "$ROOT/init/start.S" "$TMPDIR_OBJ/shell.o" "$TMPDIR_OBJ/synth.o" -o "$OUT"

ls -lh "$OUT"
otool -l "$OUT" | grep -E "cmd LC_|filetype|dylinker|dylib|codesig" || true
