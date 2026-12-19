#!/usr/bin/env bash
# build-macos-client.sh — assemble the self-contained "LGX Client.app".
#
# The bundle contains the Rust client (`lgx-client`) and its helpers:
#   lgx-pb            NSPasteboard bridge (text, HTML and files)
#   lgx-reconnect-macos  AppKit reconnect dialog
#   lgx-resize-macos     AppKit display-mode dialog
#
# SDL3 and FFmpeg are taken from Homebrew and copied into the bundle's
# Frameworks directory (with their dynamic-library references rewritten).
# Vulkan is still a runtime dependency: install MoltenVK + vulkan-loader
# (for example `brew install molten-vk vulkan-loader`).
#
#   ./scripts/build-macos-client.sh              # into /Applications
#   ./scripts/build-macos-client.sh /tmp/x.app   # somewhere else
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP="${1:-/Applications/LGX Client.app}"
IDENT="dev.b612s.lgx.client"
HELPERS="$ROOT/target/macos-client-helper"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)"

echo "==> rust client"
# Homebrew installs SDL3/FFmpeg under /opt/homebrew (arm64) or /usr/local
# (Intel); make sure the linker finds them even when sdl3-sys only adds one of
# those search paths.
export LIBRARY_PATH="/opt/homebrew/lib:/usr/local/lib${LIBRARY_PATH:+:$LIBRARY_PATH}"
cargo build --release --locked -p lgx-client --manifest-path "$ROOT/Cargo.toml"

echo "==> swift helpers"
mkdir -p "$HELPERS"
swiftc -O -o "$HELPERS/lgx-pb" "$ROOT/helper/lgx-pb.swift" \
  -framework AppKit -framework Foundation
swiftc -O -o "$HELPERS/lgx-reconnect-macos" "$ROOT/helper/lgx-reconnect-macos.swift" \
  -framework AppKit -framework Foundation
swiftc -O -o "$HELPERS/lgx-resize-macos" "$ROOT/helper/lgx-resize-macos.swift" \
  -framework AppKit -framework Foundation

echo "==> bundle $APP"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources" "$APP/Contents/Frameworks"
EXE="$APP/Contents/MacOS/lgx-client"
FW="$APP/Contents/Frameworks"
cp "$ROOT/target/release/lgx-client" "$EXE"
cp "$HELPERS/lgx-pb" "$APP/Contents/MacOS/"
cp "$HELPERS/lgx-reconnect-macos" "$APP/Contents/MacOS/"
cp "$HELPERS/lgx-resize-macos" "$APP/Contents/MacOS/"
chmod 755 "$APP/Contents/MacOS/"*
[ -f "$ROOT/assets/lgx.icns" ] && cp "$ROOT/assets/lgx.icns" "$APP/Contents/Resources/lgx.icns"
[ -f "$ROOT/assets/Assets.car" ] && cp "$ROOT/assets/Assets.car" "$APP/Contents/Resources/Assets.car"

# Find the on-disk file for a dylib reference seen by otool.
resolve_dylib() {
    local lib="$1" fw="$2"
    case "$lib" in
        /usr/lib/*|/System/Library/*) return 0 ;;
        @executable_path/*|@loader_path/*)
            local base="${lib##*/}"
            [ -f "$fw/$base" ] && printf '%s\n' "$fw/$base"
            ;;
        @rpath/*)
            local base="${lib#@rpath/}"
            local dir
            for dir in "$fw" /opt/homebrew/lib /usr/local/lib; do
                if [ -f "$dir/$base" ]; then
                    printf '%s\n' "$dir/$base"
                    return 0
                fi
            done
            ;;
        *)
            [ -f "$lib" ] && printf '%s\n' "$lib"
            ;;
    esac
    return 0
}

# Pull every non-system dylib into Frameworks, recursively.
changed=1
while [ "$changed" -eq 1 ]; do
    changed=0
    for bin in "$EXE" "$FW"/*.dylib; do
        [ -f "$bin" ] || continue
        while IFS= read -r lib; do
            [ -n "$lib" ] || continue
            case "$lib" in
                /usr/lib/*|/System/Library/*) continue ;;
            esac
            src="$(resolve_dylib "$lib" "$FW")"
            [ -n "$src" ] && [ -f "$src" ] || continue
            base="$(basename "$src")"
            if [ ! -f "$FW/$base" ]; then
                cp "$src" "$FW/$base"
                chmod u+w "$FW/$base"
                changed=1
            fi
        done < <(otool -L "$bin" | tail -n +2 | awk '{print $1}')
    done
done

# Rewrite every dependency to the bundle and give the copied dylibs stable ids.
for bin in "$EXE" "$FW"/*.dylib; do
    [ -f "$bin" ] || continue
    while IFS= read -r lib; do
        [ -n "$lib" ] || continue
        case "$lib" in
            /usr/lib/*|/System/Library/*) continue ;;
        esac
        base="${lib##*/}"
        # @rpath and @loader_path references may carry a versioned basename.
        resolved="$(resolve_dylib "$lib" "$FW")"
        [ -n "$resolved" ] || continue
        base="$(basename "$resolved")"
        [ -f "$FW/$base" ] || continue
        install_name_tool -change "$lib" "@executable_path/../Frameworks/$base" "$bin" 2>/dev/null || true
    done < <(otool -L "$bin" | tail -n +2 | awk '{print $1}')
done
for lib in "$FW"/*.dylib; do
    [ -f "$lib" ] || continue
    install_name_tool -id "@executable_path/../Frameworks/$(basename "$lib")" "$lib" 2>/dev/null || true
done

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>LGX Client</string>
    <key>CFBundleDisplayName</key><string>LGX Client</string>
    <key>CFBundleIdentifier</key><string>$IDENT</string>
    <key>CFBundleExecutable</key><string>lgx-client</string>
    <key>CFBundleIconFile</key><string>lgx.icns</string>
    <key>CFBundleIconName</key><string>AppIcon</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$VERSION</string>
    <key>CFBundleVersion</key><string>1</string>
    <key>LSMinimumSystemVersion</key><string>13.0</string>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST

SIGN_ID="${LGX_SIGN_ID:-}"
if [ -n "$SIGN_ID" ]; then
    for bin in "$APP/Contents/MacOS/"* "$FW"/*.dylib; do
        [ -f "$bin" ] || continue
        codesign --force --sign "$SIGN_ID" --timestamp=none "$bin"
    done
    codesign --force --sign "$SIGN_ID" --timestamp=none "$APP"
else
    for bin in "$APP/Contents/MacOS/"* "$FW"/*.dylib; do
        [ -f "$bin" ] || continue
        codesign --force --sign - --timestamp=none "$bin"
    done
    codesign --force --sign - --timestamp=none "$APP"
fi

echo "==> ok: $APP"
echo "    runtime: MoltenVK and the Vulkan loader must be installed (brew install molten-vk vulkan-loader)"
