#!/usr/bin/env bash
# build-windows-client.sh — build lgx-client and its helpers for Windows.
#
# Works from MSYS2 (native) or from Linux with mingw-w64 plus Windows SDL3 and
# FFmpeg development libraries. The Rust target is x86_64-pc-windows-gnu.
#
#   scripts/build-windows-client.sh              # target/windows-client
#   scripts/build-windows-client.sh /tmp/out     # somewhere else
#
# Cross-compiling from Linux needs Windows builds of SDL3 and FFmpeg. Point
# LGX_FFMPEG_DIR at an FFmpeg tree (include/, lib/, bin/) and LGX_SDL3_DIR at
# an SDL3 tree (include/, lib/, bin/), and make sure pkg-config can see the
# FFmpeg .pc files (or set FFMPEG_INCLUDE_DIR / FFMPEG_LIB_DIR). The source
# build script honours those variables when compiling dec_shim.c.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT="${1:-$ROOT/target/windows-client}"
TARGET="x86_64-pc-windows-gnu"
TARGET_ENV_NAME="x86_64_pc_windows_gnu"

if [ -n "${LGX_CC:-}" ]; then
    CC="$LGX_CC"
elif command -v x86_64-w64-mingw32-gcc >/dev/null 2>&1; then
    CC="x86_64-w64-mingw32-gcc"
else
    CC="gcc"
fi
if [ -n "${LGX_AR:-}" ]; then
    AR="$LGX_AR"
elif command -v x86_64-w64-mingw32-ar >/dev/null 2>&1; then
    AR="x86_64-w64-mingw32-ar"
else
    AR="ar"
fi

echo "==> rust client ($TARGET)"
mkdir -p "$OUT"
RUSTFLAGS_EXTRA=""
if [ -n "${LGX_SDL3_DIR:-}" ] && [ -d "$LGX_SDL3_DIR/lib" ]; then
    RUSTFLAGS_EXTRA="-L native=$LGX_SDL3_DIR/lib"
fi
(
    cd "$ROOT"
    RUSTFLAGS="${RUSTFLAGS:-} $RUSTFLAGS_EXTRA" \
    "CC_${TARGET_ENV_NAME}=$CC" \
    "AR_${TARGET_ENV_NAME}=$AR" \
    cargo build --release --locked --target "$TARGET" -p lgx-client
)
cp "$ROOT/target/$TARGET/release/lgx-client.exe" "$OUT/"

echo "==> helpers"
"$CC" -O2 -Wall -Wextra -o "$OUT/lgx-pb.exe" \
    "$ROOT/helper/lgx-pb-win.c" -lshell32 -lole32 -luser32
"$CC" -O2 -Wall -Wextra -municode -mwindows -o "$OUT/lgx-reconnect.exe" \
    "$ROOT/helper/lgx-reconnect-win.c" -lcomctl32 -lshell32 -luser32 -lgdi32
"$CC" -O2 -Wall -Wextra -municode -mwindows -o "$OUT/lgx-resize.exe" \
    "$ROOT/helper/lgx-resize-win.c" -lshell32 -luser32 -lgdi32

echo "==> runtime DLLs"
copy_dlls() {
    for dir in "$@"; do
        [ -d "$dir" ] || continue
        for pattern in SDL3.dll avcodec-*.dll avutil-*.dll swresample-*.dll vulkan-1.dll \
            libgcc_s_seh-1.dll libgcc_s_dw2-1.dll libwinpthread-1.dll; do
            for file in "$dir"/$pattern; do
                [ -f "$file" ] || continue
                base="$(basename "$file")"
                if [ ! -f "$OUT/$base" ]; then
                    cp "$file" "$OUT/$base"
                fi
            done
        done
    done
}

if command -v pkg-config >/dev/null 2>&1; then
    for pc in libavcodec SDL3; do
        bindir="$(pkg-config --variable=bindir "$pc" 2>/dev/null || true)"
        libdir="$(pkg-config --variable=libdir "$pc" 2>/dev/null || true)"
        [ -n "$bindir" ] && copy_dlls "$bindir"
        [ -n "$libdir" ] && copy_dlls "$libdir"
    done
fi
if [ -n "${LGX_FFMPEG_DIR:-}" ]; then
    copy_dlls "$LGX_FFMPEG_DIR/bin" "$LGX_FFMPEG_DIR/lib"
fi
if [ -n "${LGX_SDL3_DIR:-}" ]; then
    copy_dlls "$LGX_SDL3_DIR/bin" "$LGX_SDL3_DIR/lib"
fi
copy_dlls /mingw64/bin /ucrt64/bin /clang64/bin

if command -v zip >/dev/null 2>&1; then
    echo "==> package"
    (cd "$OUT" && zip -qr "$ROOT/target/lgx-client-windows.zip" .)
    echo "    $ROOT/target/lgx-client-windows.zip"
fi

echo "==> ok: $OUT"
echo "    Windows needs the Vulkan loader/driver (vulkan-1.dll); copy it next to the"
echo "    client if the GPU driver does not install it."
