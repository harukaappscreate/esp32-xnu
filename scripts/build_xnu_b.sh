#!/usr/bin/env bash
# Build Target B: xnu-12377.121.6 (RELEASE_ARM64_VMAPPLE, arm64e) without KDK.
#
# Copyright (c) 2026 haruka_apps. MIT License.
#
# Adapted from scripts/build-xnu.sh, scripts/xnu/deps.sh and scripts/apply-patches.sh of
# elkir0/darwintv (https://github.com/elkir0/darwintv), MIT License:
# Copyright (c) 2026 DarwinTV contributors. See LICENSES/DarwinTV-MIT.txt.
#
# Uses Apple's published sources (xnu, AvailabilityVersions, libdispatch, libpthread) and Xcode 27.3.
# No KDK is used. The only Apple-built archive linked into the kernel is
# libclang_rt.cc_kext.a, the compiler runtime that ships with Xcode.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
XNU="$ROOT/third_party/xnu-b"
DEPS="$ROOT/third_party/xnu-deps-b"
PATCH_DIR="$ROOT/patches/xnu-12377.121.6"
LOGS="$DEPS/logs"
SRC="$DEPS/src"
OVERLAY="$DEPS/sdk/MacOSX.xnu.sdk"
LOCAL="$OVERLAY/usr/local"
KLIBS="$DEPS/lib/kernel"
BUILD="$DEPS/build"

JOBS="${JOBS:-$(sysctl -n hw.ncpu)}"
KERNEL_CONFIGS="${KERNEL_CONFIGS:-RELEASE}"
ARCH_CONFIGS="${ARCH_CONFIGS:-ARM64}"
MACHINE_CONFIGS="${MACHINE_CONFIGS:-VMAPPLE}"
XNU_ARCH="${XNU_ARCH:-arm64e}"
XNU_MACHINE_FLAGS="${XNU_MACHINE_FLAGS:--DARM64_BOARD_CONFIG_VMAPPLE}"
XNU_BUILDER="${XNU_BUILDER:-haruka_apps}"

PYTHON="${PYTHON:-/opt/homebrew/bin/python3}"
TRUSTCACHE="$ROOT/third_party/xnu-a/EXTERNAL_HEADERS/TrustCache"

die() {
    echo "error: $*" >&2
    exit 1
}

# Check the inputs first. The XNU tree must be a git clone: in an unpacked archive inside
# another git repository, `git apply` skips every patch and still reports success.
[ -e "$XNU/.git" ] || die "third_party/xnu-b is not a git clone of xnu-12377.121.6 (README, step 1)"
[ -f "$SRC/AvailabilityVersions/availability.pl" ] || die "third_party/xnu-deps-b/src/AvailabilityVersions is missing (README, step 1)"
[ -f "$SRC/libdispatch/src/firehose/firehose_buffer.c" ] || die "third_party/xnu-deps-b/src/libdispatch is missing (README, step 1)"
[ -f "$SRC/libpthread-539.100.4/kern/kern_init.c" ] || die "third_party/xnu-deps-b/src/libpthread-539.100.4 is missing (README, step 1)"
[ -d "$TRUSTCACHE" ] || die "third_party/xnu-a/EXTERNAL_HEADERS/TrustCache is missing (README, step 1)"
[ -x "$PYTHON" ] || die "$PYTHON not found; install Homebrew's python or set PYTHON=/path/to/python3"

mkdir -p "$LOGS" "$BUILD" "$KLIBS" "$DEPS/bin"

# Override whoami so config/newvers.pl stamps XNU_BUILDER instead of the local username.
printf '#!/bin/sh\necho "%s"\n' "$XNU_BUILDER" > "$DEPS/bin/whoami"
chmod +x "$DEPS/bin/whoami"
export PATH="$DEPS/bin:$PATH"

# Stamp UTC build date and clean relative objroot path into the kernel banner.
export KERNEL_BUILD_DATE="${KERNEL_BUILD_DATE:-$(LC_ALL=C TZ=UTC date '+%a %b %e %H:%M:%S UTC %Y')}"
export KERNEL_BUILD_OBJROOT="${KERNEL_BUILD_OBJROOT:-xnu-12377.121.6/RELEASE_ARM64_VMAPPLE}"

# Strip host absolute paths from __FILE__ and debug strings.
PREFIX_MAP_FLAGS="-ffile-prefix-map=$ROOT=. -ffile-prefix-map=$HOME=~"

# Apply patches idempotently.
shopt -s nullglob
patches=("$PATCH_DIR"/*.patch)
through=-1
for ((i = ${#patches[@]} - 1; i >= 0; i--)); do
    if git -C "$XNU" apply --reverse --check "${patches[$i]}" >/dev/null 2>&1; then
        through=$i
        break
    fi
done
for ((i = 0; i < ${#patches[@]}; i++)); do
    p="${patches[$i]}"
    if ((i <= through)); then
        continue
    fi
    echo "==> applying $(basename "$p")"
    git -C "$XNU" apply --check "$p"
    git -C "$XNU" apply "$p"
done

export DEVELOPER_DIR="${DEVELOPER_DIR:-$(xcode-select -p)}"
mac_sdk="$(SDKROOT=macosx xcrun -sdk macosx -show-sdk-path)"
mac_ver="$(SDKROOT=macosx xcrun -sdk macosx -show-sdk-version)"
cc_kext="$(xcrun -sdk macosx clang -print-runtime-dir)/libclang_rt.cc_kext.a"

link() {
    mkdir -p "$(dirname "$2")"
    if [ "$(readlink "$2" 2>/dev/null || true)" != "$1" ]; then
        ln -sfn "$1" "$2"
    fi
}

update_file() {
    cat > "$1.new"
    if cmp -s "$1.new" "$1" 2>/dev/null; then
        rm -f "$1.new"
    else
        mv -f "$1.new" "$1"
    fi
}

base="$DEPS/sdk/.base-sdk"
if [ ! -d "$OVERLAY/usr/include" ] || [ "$(cat "$base" 2>/dev/null || true)" != "$mac_sdk" ]; then
    echo "==> building MacOSX SDK overlay"
    rm -rf "${OVERLAY:?}"
    mkdir -p "$OVERLAY/usr"
    for entry in "$mac_sdk"/*; do
        [ "$(basename "$entry")" = usr ] || link "$entry" "$OVERLAY/$(basename "$entry")"
    done
    for entry in "$mac_sdk"/usr/*; do
        [ "$(basename "$entry")" = local ] || link "$entry" "$OVERLAY/usr/$(basename "$entry")"
    done
    mkdir -p "$DEPS/sdk"
    echo "$mac_sdk" >"$base"
fi

mkdir -p "$LOCAL/libexec" "$LOCAL/include/kernel/os" "$LOCAL/include/os" "$LOCAL/include/iBoot" \
    "$LOCAL/include/kernel/AppleFeatures" "$LOCAL/include/kernel/platform" "$KLIBS/platform"
mkdir -p "$LOCAL/include/kernel/TrustCache"
cp -R "$TRUSTCACHE/"* "$LOCAL/include/kernel/TrustCache/"
update_file "$LOCAL/libexec/availability.pl" <"$SRC/AvailabilityVersions/availability.pl"
chmod +x "$LOCAL/libexec/availability.pl"

{
    unifdef -DKERNEL=1 -DOS_FIREHOSE_SPI=1 -DOS_VOUCHER_ACTIVITY_SPI_TYPES=1 \
        -UOS_VOUCHER_ACTIVITY_SPI "$SRC/libdispatch/os/firehose_buffer_private.h" || [ $? -eq 1 ]
} | update_file "$LOCAL/include/kernel/os/firehose_buffer_private.h"
update_file "$LOCAL/include/os/firehose_types.defs" <"$SRC/libdispatch/src/firehose/firehose_types.defs"
link "$cc_kext" "$KLIBS/libcc_kext.a"
link "$KLIBS" "$LOCAL/lib/kernel"

# Pre-export all Xcode tool paths so MakeInc.cmd skips slow xcodebuild lookups.
export SDKROOT="$OVERLAY"
export SDKROOT_RESOLVED="$OVERLAY"
export HOST_SDKROOT="$mac_sdk"
export HOST_SDKROOT_RESOLVED="$mac_sdk"
export PLATFORMPATH="$(SDKROOT=macosx xcrun -sdk macosx -show-sdk-platform-path)"
export HOST_OS_VERSION="$(sw_vers -productVersion)"
export CC="$(xcrun -sdk macosx -find clang)"
export CXX="$(xcrun -sdk macosx -find clang++)"
export MIG="$(xcrun -sdk macosx -find mig)"
export MIGCOM="$(xcrun -sdk macosx -find migcom)"
export MIGCC="$CC"
export IIG="$(xcrun -sdk macosx -find iig)"
export STRIP="$(xcrun -sdk macosx -find strip)"
export LIPO="$(xcrun -sdk macosx -find lipo)"
export LIBTOOL="$(xcrun -sdk macosx -find libtool)"
export OTOOL="$(xcrun -sdk macosx -find otool)"
export NM="$(xcrun -sdk macosx -find nm)"
export UNIFDEF="$(xcrun -sdk macosx -find unifdef)"
export DSYMUTIL="$(xcrun -sdk macosx -find dsymutil)"
export NMEDIT="$(xcrun -sdk macosx -find nmedit)"
export GIT="$(xcrun -sdk macosx -find git)"
export SCAN_BUILD=""
export CTFINSERT=""
export CTFCONVERT=""
export CTFMERGE=""
export CTFDUMP=""
export DOCC=""
export PYTHON
export OBJDUMP="$(xcrun -sdk macosx -find objdump)"
export HOST_CC="$CC"
export HOST_FLEX="$(xcrun -sdk macosx -find flex)"
export HOST_BISON="$(xcrun -sdk macosx -find bison)"
export HOST_GM4="$(xcrun -sdk macosx -find gm4)"
export HOST_CODESIGN="/usr/bin/codesign"
export HOST_CODESIGN_ALLOCATE="$(xcrun -sdk macosx -find codesign_allocate)"

MAKE_ARGS=(
    "SDKROOT=$OVERLAY"
    "KERNEL_CONFIGS=$KERNEL_CONFIGS"
    "ARCH_CONFIGS=$ARCH_CONFIGS"
    "MACHINE_CONFIGS=$MACHINE_CONFIGS"
    "ARCH_STRING_FOR_CURRENT_MACHINE_CONFIG=$XNU_ARCH"
    "SDKVERSION=$mac_ver"
    "PLATFORM=MacOSX"
    "KPINCDIR=usr/local/include/kernel"
    "DO_CTFMERGE=0"
    "BUILD_WERROR=0"
    "BUILD_LTO=0"
    "TIGHTBEAMC=/usr/bin/true"
    "RC_DARWIN_KERNEL_VERSION=25.5.0"
    "CWARNFLAGS_STD=-Wno-reserved-identifier"
    "CFLAGS_EXTRA=-Wno-reserved-identifier $PREFIX_MAP_FLAGS"
    "CXXFLAGS_EXTRA=-Wno-reserved-identifier $PREFIX_MAP_FLAGS"
)

mkdir -p "$XNU/BUILD/obj/EXPORT_HDRS/libsa"
echo "==> exporthdrs (Target B)"
/usr/bin/make -C "$XNU" -j"$JOBS" "${MAKE_ARGS[@]}" exporthdrs >"$LOGS/exporthdrs.log" 2>&1 || {
    echo "FAILED exporthdrs; see $LOGS/exporthdrs.log" >&2
    grep -E -m1 -A10 ': error:|fatal error:|Error [0-9]+$' "$LOGS/exporthdrs.log" >&2 || tail -n 30 "$LOGS/exporthdrs.log" >&2
    exit 1
}

HDRS="$XNU/BUILD/obj/EXPORT_HDRS"
CLANG_INC="$("$CC" -print-resource-dir)/include"
mkdir -p "$BUILD/firehose"
echo "==> building libfirehose_kernel.a ($XNU_ARCH)"
"$CC" -arch "$XNU_ARCH" -c -Os -mkernel -nostdinc -fno-builtin -Wno-packed \
    $PREFIX_MAP_FLAGS \
    -DKERNEL=1 -DKERNEL_PRIVATE=1 -DXNU_KERNEL_PRIVATE -DPRIVATE=1 \
    -D__DARWIN_64_BIT_INO_T=1 -DDISPATCH_USE_DTRACE=0 -DOS_FIREHOSE_SPI=1 \
    -DOS_ATOMIC_CONFIG_MEMORY_ORDER_DEPENDENCY=1 -DOS_ATOMIC_CONFIG_STARVATION_FREE_ONLY=0 \
    $XNU_MACHINE_FLAGS \
    "-I$SRC/libdispatch" "-I$SRC/libdispatch/src" "-I$SRC/libdispatch/src/firehose" \
    "-I$HDRS/osfmk" "-I$HDRS/bsd" "-I$HDRS/libkern" "-I$HDRS/libkern/os" "-I$HDRS/pexpert" \
    "-I$HDRS/iokit" "-I$HDRS/security" \
    "-I$XNU/libkern/firehose" "-I$XNU/EXTERNAL_HEADERS" "-I$LOCAL/include/kernel" \
    "-isystem$CLANG_INC" \
    -o "$BUILD/firehose/firehose_buffer.o" "$SRC/libdispatch/src/firehose/firehose_buffer.c"
"$LIBTOOL" -static -o "$KLIBS/libfirehose_kernel.a" "$BUILD/firehose/firehose_buffer.o"

# Build libpthread_kern.a (kernel half of libpthread-539.100.4, adapted from
# elkir0/darwintv scripts/xnu/deps.sh for PLATFORM=MacOSX).
FRAME_COMPONENTS=(osfmk bsd libkern iokit pexpert libsa security san)
FRAME_UNIFDEF=(
    -DXNU_PLATFORM_MacOSX
    -UXNU_PLATFORM_iPhoneOS -UXNU_PLATFORM_DriverKit -UXNU_PLATFORM_iPhoneSimulator
    -UXNU_PLATFORM_iPhoneNanoSimulator -UXNU_PLATFORM_tvSimulator -UXNU_PLATFORM_AppleTVSimulator
    -UXNU_PLATFORM_WatchSimulator -UXNU_PLATFORM_iPhoneOSNano -UXNU_PLATFORM_tvOS
    -UXNU_PLATFORM_AppleTVOS -UXNU_PLATFORM_WatchOS -UXNU_PLATFORM_BridgeOS
    -UMACH_KERNEL_PRIVATE -UBSD_KERNEL_PRIVATE -UIOKIT_KERNEL_PRIVATE -ULIBKERN_KERNEL_PRIVATE
    -ULIBSA_KERNEL_PRIVATE -UPEXPERT_KERNEL_PRIVATE -UXNU_KERNEL_PRIVATE
    -DKERNEL_PRIVATE -DKERNEL -DPRIVATE -UDRIVERKIT -UEXCLAVEKIT -UEXCLAVECORE -UMODULES_SUPPORTED -USCHED_TEST_HARNESS -U_OPEN_SOURCE_ -U__OPEN_SOURCE__
)
FRAME_DIR="$BUILD/kernel_private"
FRAME_STAMP="$BUILD/kernel_private.stamp"
if [ ! -f "$FRAME_STAMP" ] || [ "$(cat "$FRAME_STAMP")" != "${FRAME_UNIFDEF[*]}" ] || \
   [ -n "$(find "$HDRS" -type f -newer "$FRAME_STAMP" -print -quit)" ]; then
    echo "==> generating Kernel.framework private headers for libpthread_kern.a"
    rm -rf "$FRAME_DIR"
    mkdir -p "$FRAME_DIR"
    for comp in "${FRAME_COMPONENTS[@]}"; do
        [ -d "$HDRS/$comp" ] && cp -R "$HDRS/$comp" "$FRAME_DIR/$comp"
    done
    while IFS= read -r -d '' f; do
        if "$UNIFDEF" "${FRAME_UNIFDEF[@]}" "$f" >"$f.unifdef"; then
            rm -f "$f.unifdef"
        elif [ $? -eq 1 ]; then
            mv -f "$f.unifdef" "$f"
        else
            die "unifdef failed on ${f#"$FRAME_DIR/"}"
        fi
    done < <(find "$FRAME_DIR" -type f -name '*.h' -print0)
    echo "${FRAME_UNIFDEF[*]}" >"$FRAME_STAMP"
fi

LP="$SRC/libpthread-539.100.4"
PTH_OBJ="$BUILD/pthread"
mkdir -p "$PTH_OBJ"
PTH_CFLAGS=(
    -arch "$XNU_ARCH" -c -Os -mkernel -nostdinc -fno-builtin -fno-common -std=gnu11
    $PREFIX_MAP_FLAGS
    -isysroot "$mac_sdk" -mmacosx-version-min="$mac_ver"
    -Wno-int-conversion -Wno-sign-conversion -Wno-implicit-int-conversion -Wno-packed
    -DKERNEL=1 -DKERNEL_PRIVATE=1 -DPRIVATE=1
    -DXNU_KERNEL_PRIVATE=1 -DMACH_KERNEL_PRIVATE=1 -DABSOLUTETIME_SCALAR_TYPE
    -DNEEDS_SCHED_CALL_T -D__PTHREAD_EXPOSE_INTERNALS__
    "-I$LP" "-I$LP/private" "-I$LP/include"
)
for comp in "${FRAME_COMPONENTS[@]}"; do
    [ -d "$FRAME_DIR/$comp" ] && PTH_CFLAGS+=("-I$FRAME_DIR/$comp")
done
PTH_CFLAGS+=("-I$XNU/EXTERNAL_HEADERS" "-isystem$CLANG_INC" "-isystem$mac_sdk/usr/include")
echo "==> building libpthread_kern.a ($XNU_ARCH)"
PTH_OBJECTS=()
for f in kern_init kern_support kern_synch; do
    "$CC" "${PTH_CFLAGS[@]}" -o "$PTH_OBJ/$f.o" "$LP/kern/$f.c"
    PTH_OBJECTS+=("$PTH_OBJ/$f.o")
done
printf '_pthread_start\n' >"$PTH_OBJ/exported_symbols"
"$(xcrun -sdk macosx -find ld)" -r -arch "$XNU_ARCH" -o "$PTH_OBJ/libpthread_kern.o" \
    "${PTH_OBJECTS[@]}" -exported_symbols_list "$PTH_OBJ/exported_symbols"
"$LIBTOOL" -static -o "$KLIBS/libpthread_kern.a" "$PTH_OBJ/libpthread_kern.o"

echo "==> building XNU Target B ($KERNEL_CONFIGS $ARCH_CONFIGS $MACHINE_CONFIGS, $XNU_ARCH, -j$JOBS)"
/usr/bin/make -C "$XNU" -j"$JOBS" "${MAKE_ARGS[@]}" build >"$LOGS/build.log" 2>&1 || {
    echo "FAILED build; errors in $LOGS/build.log:" >&2
    grep -E -m3 -A8 ': error:|fatal error:|Undefined symbols|Error [0-9]+$' "$LOGS/build.log" >&2 || tail -n 40 "$LOGS/build.log" >&2
    exit 1
}

OUT="$XNU/BUILD/obj/${KERNEL_CONFIGS}_${ARCH_CONFIGS}_${MACHINE_CONFIGS}/kernel.release.vmapple"
echo "==> built: $OUT ($(stat -L -f %z "$OUT") bytes)"
otool -l "$OUT" | awk '
    /cmd LC_SEGMENT_64/ { in_seg = 1; in_th = 0; next }
    /cmd LC_UNIXTHREAD/ { in_th = 1; in_seg = 0; next }
    in_seg && /segname/ { name = $2 }
    in_seg && /vmaddr/  { va = $2 }
    in_seg && /vmsize/  { vs = $2 }
    in_seg && /fileoff/ { fo = $2 }
    in_seg && /filesize/ { printf "  seg %-16s vmaddr %-18s vmsize %-12s fileoff %-10s filesize %s\n", name, va, vs, fo, $2 }
    in_th && /[[:space:]]pc[[:space:]]/ { printf "  entry pc %s\n", $NF }
'
UNDEF="$(nm -u "$OUT" | wc -l | tr -d ' ')"
echo "  undefined symbols: $UNDEF"
[ "$UNDEF" -eq 0 ]
