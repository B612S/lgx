# lgx

lgx is a low-latency HEVC remote desktop for a LAN. It captures a macOS desktop
with ScreenCaptureKit, encodes it with VideoToolbox, and streams it over QUIC to
a cross-platform client.

- **Server:** `lgx-server-macos` — macOS 14.2 or newer, ScreenCaptureKit and
  VideoToolbox.
- **Clients:** Linux, macOS and Windows — SDL3, Vulkan, hardware HEVC decode.
- **Transport:** QUIC over UDP only. There is no TCP fallback, no raw-UDP video
  path and no server discovery.

```
macOS server                          client
ScreenCaptureKit                      decoder
  -> VideoToolbox HEVC       QUIC       -> Vulkan Video / CUDA / VAAPI /
  -> QUIC streams + datagrams  ----->      VideoToolbox / D3D11VA / software
                                        -> Vulkan swapchain
```

## How it works

One QUIC connection on UDP 5902 carries the video/control session. A
bidirectional QUIC stream carries authentication, input, cursor and clipboard
messages inside the token-authenticated AES-256-GCM record layer; HEVC access
units travel as QUIC application datagrams on the same connection. Audio uses a
separate QUIC connection on UDP 5903, and pairing uses a temporary QUIC listener
on UDP 5904.

QUIC TLS uses an ephemeral self-signed server certificate that clients do not
pin. The token, or the one-time pairing code, is the PSK of an X25519/HKDF-SHA256
handshake inside the QUIC stream; that handshake and the AES-256-GCM record layer
provide identity and message authentication. The token is never sent before the
handshake and never appears in plaintext.

Video is sent as fragmented QUIC datagrams. QUIC encrypts and authenticates
them; there is no per-datagram AES key and no NACK repair. If a fragment is
lost, the client drops the frame, requests an IDR over the control stream, and
resynchronizes on the next complete keyframe. The server never falls back to a
stream for video.

The macOS server is change-driven: ScreenCaptureKit produces frames only when
the desktop changes, so an idle desktop sends no video. Geometry, refresh rate
and bitrate follow the server. The client presents only the newest decoded
frame; the pre-decode queue evicts old frames instead of building latency.
Decoding happens in-process; there is no FFmpeg subprocess and no shared-memory
transport.

## Requirements

### macOS server

- macOS 14.2 or newer.
- Xcode Command Line Tools (`clang`, `swiftc`) and a stable Rust toolchain.
- Screen Recording, Accessibility and System Audio Recording permissions.
- For a server you intend to keep using, a stable code-signing identity. TCC
  grants are bound to the code signature; ad-hoc rebuilds change it and reset
  permissions. See [scripts/sign-and-install.sh](scripts/sign-and-install.sh)
  for the signing and LaunchAgent workflow.

### Linux client

- A Wayland session and a Vulkan 1.3 driver (Mesa or NVIDIA).
- SDL3, FFmpeg development files (`libavcodec`, `libavutil`), PipeWire, the
  native PipeWire client library, `libxkbcommon`, `wl-clipboard`, FreeType and
  fontconfig.
- Qt6 Widgets to build the separate reconnect and resize dialogs. The client
  binary itself does not link Qt.
- On Arch the complete dependency list is in
  [packaging/lgx-client/PKGBUILD](packaging/lgx-client/PKGBUILD).

### macOS client

- macOS 13 or newer.
- Xcode Command Line Tools, Rust, SDL3 and FFmpeg development files, and a
  Vulkan runtime: MoltenVK plus the Vulkan loader. With Homebrew:

  ```bash
  brew install sdl3 ffmpeg pkg-config molten-vk vulkan-loader
  ```

### Windows client

- Windows 10 or 11.
- Rust with the `x86_64-pc-windows-gnu` target, mingw-w64, SDL3, FFmpeg
  development files and the GPU's Vulkan driver (including `vulkan-1.dll`).
  MSYS2 packages `mingw-w64-x86_64-SDL3` and `mingw-w64-x86_64-ffmpeg` work
  from a native MSYS2 shell.

## Build and install

### Arch Linux client package

The repository builds the Arch package with:

```bash
./packaging/build.sh
sudo pacman -U ./lgx-client-<version>-<pkgrel>-x86_64.pkg.tar.zst
```

`packaging/build.sh` archives the committed tree, refuses a dirty working tree,
builds the package under `packaging/lgx-client`, and writes the finished
`*.pkg.tar.zst` to the repository root. The package contains `lgx-client`, the
Qt reconnect/resize helpers, the desktop entry and icons. Bump `pkgrel` before a
rebuild that should replace an installed package.

### Linux client from source

```bash
cargo build --release -p lgx-client
g++ -std=c++17 -O2 -fPIC helper/lgx-reconnect-qt.cpp \
  -o target/release/lgx-reconnect-qt $(pkg-config --cflags --libs Qt6Widgets)
g++ -std=c++17 -O2 -fPIC helper/lgx-resize-qt.cpp \
  -o target/release/lgx-resize-qt $(pkg-config --cflags --libs Qt6Widgets)
```

The build compiles `crates/lgx-client/src/dec_shim.c` against the installed
FFmpeg headers (via `build.rs`). Run `target/release/lgx-client` from that
directory so it finds the two helpers, or install it and both helpers into a
directory on `PATH`. The Qt helpers are only used for the reconnect and
display-change dialogs; the main client does not link Qt.

### macOS server

```bash
./scripts/build-macos-app.sh                    # ad-hoc app in /Applications
./scripts/sign-and-install.sh                   # build, sign, install, restart
./scripts/build-dmg.sh [OUT.dmg]                # optional drag-to-Applications DMG
```

`build-macos-app.sh [APP_PATH]` builds `lgx-server-bin` and all helpers
(`lgx-vtenc`, `lgx-cginput`, `lgx-macos-audio`, `lgx-macos-cursor`, `lgx-pb`,
`lgx-launcher`) and assembles `LGX Server.app`. With `LGX_SIGN_ID` set it signs
with that stable identity; otherwise it ad-hoc signs. `sign-and-install.sh`
uses a stable identity by default, verifies the bundle, installs it and
restarts an existing LaunchAgent. Run the signing scripts from a Terminal in
the logged-in GUI session so the login keychain is available. The app must stay
owned by the login user; do not build or install it with sudo.

The app icon source is `assets/AppIcon.icon`; `scripts/compile-macos-icon.sh`
regenerates `assets/Assets.car` and `assets/lgx.icns` with `actool`.

### macOS client

```bash
./scripts/build-macos-client.sh                 # /Applications/LGX Client.app
./scripts/build-macos-client.sh /tmp/lgx.app    # elsewhere
```

The script builds the Rust client and the Swift helpers (`lgx-pb`,
`lgx-reconnect-macos`, `lgx-resize-macos`), copies SDL3 and FFmpeg dylibs into
the bundle, rewrites their install names and signs the bundle. It expects
Homebrew SDL3/FFmpeg; MoltenVK and the Vulkan loader remain system
dependencies. Launch the bundled executable with a profile name:

```bash
"/Applications/LGX Client.app/Contents/MacOS/lgx-client" macbook
```

### Windows client

```bash
rustup target add x86_64-pc-windows-gnu
./scripts/build-windows-client.sh
```

The script builds `lgx-client.exe`, `lgx-pb.exe`, `lgx-reconnect.exe` and
`lgx-resize.exe`, collects SDL3/FFmpeg/Vulkan runtime DLLs it finds, and writes
`target/windows-client/` plus `target/lgx-client-windows.zip` when `zip` is
available. When cross-compiling from Linux, point `LGX_FFMPEG_DIR` and
`LGX_SDL3_DIR` at Windows builds of FFmpeg and SDL3; `LGX_CC` and `LGX_AR`
override the mingw-w64 tools. Run it with:

```powershell
lgx-client.exe macbook
```

## Running the server

The installed app is `LGX Server.app`. Its `lgx-launcher` checks Screen
Recording and Accessibility, then runs `lgx-server-bin` as its child. The
LaunchAgent should execute the launcher, not `lgx-server-bin` directly, so TCC
attributes permissions to the app.

A typical `~/Library/LaunchAgents/dev.b612s.lgx.server.plist`:

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN"
  "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>dev.b612s.lgx.server</string>
    <key>ProgramArguments</key>
    <array>
        <string>/Applications/LGX Server.app/Contents/MacOS/lgx-launcher</string>
        <string>--listen</string>
        <string>192.168.1.50:5902</string>
        <string>--bitrate</string>
        <string>50000000</string>
        <string>--vt-quality</string>
        <string>0.7</string>
    </array>
    <key>RunAtLoad</key><true/>
    <key>KeepAlive</key><true/>
    <key>StandardOutPath</key><string>/tmp/lgx-server.log</string>
    <key>StandardErrorPath</key><string>/tmp/lgx-server.log</string>
</dict>
</plist>
```

Restart it after editing:

```bash
launchctl bootout "gui/$(id -u)/dev.b612s.lgx.server" 2>/dev/null || true
launchctl bootstrap "gui/$(id -u)" ~/Library/LaunchAgents/dev.b612s.lgx.server.plist
```

`sign-and-install.sh` repoints an existing LaunchAgent and restarts it. If you
are installing the app for the first time, create the plist once and bootstrap
it as above.

### Permissions

The launcher checks Screen Recording and Accessibility and shows a window with
the missing permissions. System Audio Recording is requested by macOS when the
first audio client connects. All three grants belong to `LGX Server.app` and
must survive rebuilds: use a stable code-signing identity for every server
build. A rebuild with a different signature resets them.

If the Mac's display is asleep or the lid is closed when a client connects, the
launcher wakes the display for the session. ScreenCaptureKit only lists active
displays; if none becomes available, `lgx-vtenc` retries for five seconds before
the session fails.

### Server settings

Persistent server settings live in `~/.config/lgx/macos.conf`:

```ini
[network]
listen = 192.168.1.50:5902
token = <64 hex characters>
pair_port = 5904

[video]
fps = 120
bitrate = 50000000
display = 0
wheel_invert = true
adaptive = true
```

Command-line flags override the file. The token lives in this file, not in the
LaunchAgent. `--rotate` writes a new token and removes a legacy `--token` from
the LaunchAgent; restart the server and re-pair clients after rotating.
`--pair` uses the configured token, so run `--rotate` first if no token exists.

Common server flags:

```text
--listen ADDR              bind address (default 0.0.0.0:5902)
--fps N                    cap the capture frame rate (default: follow display)
--bitrate BPS              target bitrate (default 20000000)
--display N                ScreenCaptureKit display id
--vt-quality Q             constant quality 0..1; 0 uses the bitrate target
--vt-max-delay N           VideoToolbox MaxFrameDelayCount
--vt-keyframe-interval S   periodic keyframe interval
--no-vt-speed-over-quality disable VideoToolbox's speed hint
--wheel-invert/--no-wheel-invert
--adaptive/--no-adaptive
--audio/--no-audio         enable/disable system audio capture
--audio-listen ADDR        audio QUIC port (default 5903)
--helper/--input-helper/--audio-helper/--pb-helper PATH
--pair --pair-name NAME [--pair-port N]
--rotate
```

Video is single-client: the server serves one authenticated video/control
session at a time. Audio is also single-client, but a new audio client replaces
the previous audio session, which also releases a stale QUIC connection left by
a client that exited without closing it.

## Client profiles and pairing

Pairing is explicit and server-initiated. On the Mac, run the server binary's
pairing mode:

```bash
"/Applications/LGX Server.app/Contents/MacOS/lgx-server-bin" \
  --pair --pair-name macbook
```

It prints a one-time code and waits up to three minutes for one client (after
five failed attempts it stops). On the client:

```bash
lgx-client macbook --pair 192.168.1.50:5904 --pair-code CODE
lgx-client macbook
```

On macOS the client binary is inside the app bundle
(`"/Applications/LGX Client.app/Contents/MacOS/lgx-client"`); on Windows use
`lgx-client.exe`. The default pair port is 5904, and the default pair name is
`macbook`; the client profile name and the server `--pair-name` must match. If
the server is bound to `0.0.0.0`, use its LAN address in the client command.

Pairing uses the one-time code as the PSK. The long-term token and the current
video/audio ports are sent inside the authenticated QUIC stream and written to
the profile. The pairing listener is not an always-on endpoint.

Client profiles live in:

- Linux/macOS: `~/.config/lgx/client.conf`
- Windows: `%APPDATA%\lgx\client.conf`

The file is mode `0600` on Unix. Example:

```ini
[video]
width = 1920
height = 1080
fullscreen = false
vsync = false
decoder = auto
present_hz = 0
# 0 presents every decoded frame (lowest latency); "auto" follows the display.

[audio]
enabled = true
mute_unfocused = true

[input]
gamepads = true
cursor_grab = true
clipboard = true
clipboard_rich = true
clipboard_max_bytes = 1048576

[macbook]
server = 192.168.1.50
video_port = 5902
audio_port = 5903
pair_port = 5904
token = <token>
# Optional per-profile overrides of shared settings:
vsync = true
mute_unfocused = false
```

`[video]`, `[audio]` and `[input]` are shared sections. Every profile has
`server`, `video_port`, `audio_port`, `pair_port` and `token`, and may override
any shared setting. A profile override wins over the shared section; command
line flags win over both. Profile names are 1–64 characters of `A-Z`, `a-z`,
`0-9`, `-`, `_` or `.` and may not be a reserved section name. `server` may
include an explicit port; that port wins over `video_port`. `[audio] connect`
is an optional audio-address override. There is no LAN discovery; clients
connect exactly to the configured host and ports.

Useful checks:

```bash
lgx-client --list            # profiles and whether a token is present
lgx-client --check macbook   # validate one profile, never print the token
```

Only one client instance may run for a given server host; the client takes a
per-host instance lock. Different servers can be used side by side. The window
title is `lgx — <profile>`.

The client reconnects with exponential backoff after a lost session and
restarts itself (window and audio are created again). While waiting it shows a
separate helper dialog with an indeterminate progress line and Cancel:
`lgx-reconnect-qt` on Linux, `lgx-reconnect-macos` on macOS, and
`lgx-reconnect.exe` on Windows. Use `--no-reconnect` for tests.

## Client hotkeys and headless use

| Keys | Action |
|---|---|
| `Ctrl+Shift+Alt+F` | Toggle fullscreen |
| `Ctrl+Shift+Alt+M` | Toggle background audio for this run (runtime only) |
| `Ctrl+Shift+Alt+G` | Release/recapture the pointer |
| `Ctrl+Shift+Alt+S` | Show the live statistics card for five seconds |
| `Ctrl+Shift+Alt+Q` | Quit |

The hotkeys are swallowed and are not sent to the guest. Audio, pointer and
fullscreen toggles show an OSD card; the statistics card is also available when
`LGX_STATS_OSD=1` is set. F9–F12 are ordinary guest keys. The OSD uses FreeType
and fontconfig on Linux, and a system font with `fontdue` on macOS and Windows.

The client can run without a window for testing or benchmarking:

```bash
lgx-client macbook --no-window --bench 10 --decoder software
lgx-client macbook --no-window --frames 300 --screenshot frame.ppm
```

`--bench SECONDS` prints per-second throughput and the capture-to-present
latency; `--frames N` stops after N decoded frames; `--screenshot FILE` writes
the next decoded frame; `--no-window` skips SDL window creation. These modes
still decode in-process and use the audio path unless disabled.

Other useful client flags:

```text
--connect HOST:PORT          override the profile server
--token TOKEN                override the profile token
--client-id ID               public client id (default: profile name)
--decoder auto|vulkan|cuda|vaapi|videotoolbox|d3d11|software
--size WxH, --fullscreen, --windowed, --vsync/--no-vsync, --present-hz N
--audio/--no-audio, --audio-connect ADDR, --mute-unfocused/--no-mute-unfocused
--gamepads/--no-gamepads, --cursor-grab/--no-cursor-grab
--no-clipboard, --no-rich-clipboard, --clipboard-max-bytes N
--no-reconnect
--no-window, --bench SECONDS, --frames N, --screenshot FILE
--pair HOST:PAIRPORT --pair-code CODE
```

## Audio

The macOS server captures the system mix with a Core Audio process tap. The
helper converts the float mix once to 48 kHz stereo s16le with TPDF dither and
paces silence while no application is playing, so the client receives a
continuous stream. Local playback is muted while the tap is being read. When a
mixer such as FineTune is running, the helper captures the mixer output plus
the system sound daemon and uses a separate mute-only tap to avoid doubling
audio locally.

The app needs **System Audio Recording** permission. If it is missing, the tap
delivers no callbacks, local playback stays audible, and the server log reports
`the tap has not delivered a single callback; check System Audio Recording
permission`. Grant the permission in System Settings → Privacy & Security →
Screen & System Audio Recording, then reconnect the client.

Streams are sent as 48 kHz stereo s16le in `LGXA` records, or as one
self-contained FLAC frame per chunk in `LGXF` records when the client opts in.
`[audio] mute_unfocused = true` discards received audio and emits silence while
the window is unfocused; the network stream continues to drain. Playback is
PipeWire on Linux and SDL3 (Core Audio/WASAPI) on macOS and Windows. The client
reports audio elapsed and underruns in its periodic statistics.

## Input, cursor and clipboard

Input is injected on the Mac with CGEvent. The mouse pointer is drawn locally by
each client for low latency; the server sends the current cursor shape
(`CURSOR_IMAGE`) so the local pointer shows arrow, resize, move, wait and other
shapes. The server does not composite the pointer into the video.

The macOS server delivers function keys to the focused app, maps media keys
through `NX_SYSDEFINED`, and handles back/forward side buttons with the same
app-aware mapping used by Mac Mouse Fix (a navigation swipe in Safari/Finder and
most Apple apps, menu shortcuts where needed, raw buttons 3/4 elsewhere).
Smooth scrolling is sent as display-synced pixel events.

Clients map SDL HID scancodes to evdev codes with the same table, so keyboard
and mouse packets are identical on all platforms. The Linux client also sends
`KEYMAP`/`MODS`; the current macOS server ignores those and derives modifiers
from the `KEY` stream, so keyboard layouts follow the server's physical-key
mapping. Gamepads are sent as `GAMEPAD` snapshots, but the macOS server does
not inject virtual gamepads.

Clipboard supports plain text, rich text (`text/html` plus a plain fallback),
and one regular file up to 16 MiB in each direction. Linux uses
`wl-clipboard-rs`; macOS uses the `lgx-pb` NSPasteboard helper; Windows uses
`lgx-pb.exe` with `CF_HTML` and `CF_HDROP`. Multiple files and directories are
left untouched rather than converted to text. There are no clipboard hotkeys
and no automatic paste injection.

## Network and security

| UDP port | Purpose |
|---|---|
| 5902 | QUIC control stream and HEVC video datagrams |
| 5903 | QUIC audio stream |
| 5904 | temporary QUIC pairing listener |

There are no TCP ports and no discovery or relay. Both ends need a direct UDP
path to the configured ports. Allow UDP 5902 and 5903 on the server firewall;
UDP 5904 is needed only while pairing. Use the server's LAN address, not
`127.0.0.1`, in client profiles. If the server is still an older TCP build, or
UDP is blocked, the client's QUIC handshake fails after ten seconds with a
timeout error instead of hanging.

Control, input, clipboard and audio messages travel inside the
token-authenticated AES-256-GCM record layer on QUIC streams. Video is carried
in QUIC datagrams protected by QUIC TLS. Keep `client.conf`, `macos.conf` and
the LaunchAgent readable only by the login user (the config files are mode
`0600`). Pairing is a one-shot local administrative action; do not expose the
ports to untrusted networks.

## Troubleshooting

- **Client cannot connect:** confirm the server is a QUIC build (TCP listeners
  should be gone and UDP 5902/5903 should be open), the profile uses the Mac's
  LAN address, and the firewall allows UDP. A QUIC handshake with no response
  now times out after ten seconds.
- **No video:** check Screen Recording permission for `LGX Server.app`. The
  launcher shows a missing-permission window; the server log also records the
  permission state. A sleeping or clamshelled Mac has no available display until
  the launcher wakes it.
- **No audio / sound stays on the Mac:** grant System Audio Recording for the
  app. A working tap mutes local playback while streaming. The server log warns
  when the tap delivers no callbacks. A new audio connection replaces an older
  one, so reconnecting the client is enough after a permission change.
- **Permissions reset after a rebuild:** sign with the same stable identity
  every time. Ad-hoc signing changes the code requirement TCC uses. Run
  `scripts/sign-and-install.sh` from a GUI Terminal with the identity's keychain
  unlocked.
- **Diagnostics:** `LGX_DEBUG_FPS=1` prints client frame/bandwidth statistics;
  `LGX_STATS_OSD=1` keeps the on-screen statistics card visible;
  `LGX_DUMP_BITSTREAM=<path>` writes received Annex-B access units; and
  `LGX_AV_SYNC=1` enables optional audio-clock video hold (off by default).
  Server logs go to the LaunchAgent's `StandardOutPath`/`StandardErrorPath`.

## Limitations

- **No Linux server.** The old wlroots/portal capture server, VAAPI/NVENC
  helpers, uinput input and per-client token registry were removed. Only
  `lgx-server-macos` is built; Linux remains a supported client platform.
- **HEVC only.** 8-bit 4:2:0, full-range BT.709, one display, no HDR and no
  multi-display fan-out.
- **No TCP and no raw-UDP video.** The only transport is QUIC. The client does
  not fall back to TCP video or an older protocol.
- **Audio** is PCM or per-chunk FLAC, 48 kHz stereo; there is no Opus path. The
  macOS server requires the System Audio Recording permission.
- **Gamepads** are forwarded by clients but ignored by the macOS server.
- **Keyboard layouts** are resolved by the server's physical-key mapping; the
  Linux client's xkb layout is not applied by the current server.
- **Shortcut inhibition:** the macOS and Windows clients cannot inhibit OS
  shortcuts such as Cmd+Tab or Alt+Tab. The Linux client uses the Wayland
  shortcuts inhibitor. Fullscreen and pointer capture still work.
- **Zero-copy** is Linux-only. Linux can import decoder dma-buf planes into the
  Vulkan renderer when the decoder and renderer use the same GPU driver; macOS
  and Windows download frames to CPU NV12. The native Vulkan Video decoder is
  available on all three platforms, with a CPU readback path on macOS/Windows.
  Decoder overrides include `LGX_VULKAN_VIDEO=native|ffmpeg`; on Linux,
  `LGX_NO_DMABUF=1` forces CPU uploads and `LGX_VK_DEVICE=<substring>` pins the
  Vulkan device.
- **GPU/runtime:** the macOS client needs MoltenVK and the Vulkan loader; the
  Windows client needs a Vulkan driver and `vulkan-1.dll`. The Windows build is
  a portable directory/zip, not an installer.
- **Pairing:** one client per pairing run, three-minute window, five failed
  attempts. The server has one configured token and no per-client registry.
- RGB subpixel antialiasing appears as coloured fringes after 4:2:0 encoding.
  Use grayscale antialiasing on the server (GTK3 `gtk-xft-rgba=none`; KDE
  sub-pixel rendering = None).

## Repository layout

| Path | Contents |
|---|---|
| `crates/lgx-server-macos` | macOS server: QUIC listener, capture/encode orchestration, audio, input, clipboard |
| `crates/lgx-client` | cross-platform client: SDL3/Vulkan, decoders, audio, input, clipboard, OSD |
| `crates/lgx-proto` | wire messages, auth, secure record layer, QUIC video datagram header |
| `crates/lgx-quic` | QUIC endpoints, blocking stream adapter, datagram send/receive |
| `crates/lgx-vkvideo` | native Vulkan Video H.265 decoder |
| `crates/lgx-caps` | Linux decode capability probes |
| `helper/` | macOS/Windows/Linux helpers: capture encoder, audio tap, input, clipboard, dialogs |
| `scripts/` | build, sign/install, checks and platform helpers |
| `packaging/` | Arch Linux PKGBUILD and package build script |
| `tests/` | integration tests for protocol, secure layer, QUIC, config and sessions |
| `assets/` | app icon sources and generated icon assets |

The wire protocol is documented in [docs/protocol.md](docs/protocol.md).
Developer and maintenance rules are in [AGENTS.md](AGENTS.md).

## Development and tests

```bash
cargo test --workspace
scripts/check.sh            # clippy, release build and tests on Linux
scripts/check-container.sh  # the same check inside an Arch container
```

The workspace includes integration tests for the wire format, the secure record
layer (using an in-memory test transport), real loopback QUIC connections, client
configuration and end-to-end session messages. The macOS server and its TCC
integration require a real Mac for runtime testing.

Packaging uses `packaging/build.sh`, which archives the committed tree and
refuses uncommitted changes. Bump `pkgrel` in `packaging/lgx-client/PKGBUILD`
when rebuilding a package that replaces the installed version.

## License

MIT. The macOS back/forward input mapping is adapted from Mac Mouse Fix; see
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
