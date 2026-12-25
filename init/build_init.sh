#!/usr/bin/env bash
# Build the minimal static ARM64 PID 1 (init) with ad-hoc code signature.
#
# Copyright (c) 2026 haruka_apps. MIT License.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="${1:-$ROOT/third_party/meas/b_64m/init}"
mkdir -p "$(dirname "$OUT")"

clang -arch arm64 -nostdlib -static \
  -Wl,-e,__start \
  -Wl,-adhoc_codesign \
  "$ROOT/init/init.S" -o "$OUT"

ls -lh "$OUT"
otool -l "$OUT" | grep -E "cmd LC_|filetype|dylinker|dylib|codesig" || true
