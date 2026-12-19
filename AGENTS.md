# AGENTS.md

Rules for agents working on this repository.

## Project

`lgx` is a low-latency HEVC remote desktop. The only server is
`lgx-server-macos`, a macOS app using ScreenCaptureKit and VideoToolbox. The
client runs on Linux (Wayland, Vulkan, PipeWire), macOS (SDL3, Vulkan,
VideoToolbox) and Windows (SDL3, Vulkan, D3D11VA/CUDA). The Linux server
(wlroots/portal capture, VAAPI/NVENC helpers, uinput and the per-client token
registry) was removed on purpose.

Server and client may run on the same machine or on different machines on a
LAN. The only transport is QUIC over UDP; there is no TCP fallback and no
discovery, so the client addresses the server's LAN IP and explicit ports.

## Layout

```
crates/lgx-caps/          Vulkan/DRM/VAAPI/CUDA decode probes and the Linux decode plan
crates/lgx-proto/         wire protocol (messages, auth, secure record layer, QUIC video datagram header)
crates/lgx-quic/          QUIC endpoints/runtime, blocking stream adapter and video datagram API
crates/lgx-client/        cross-platform client: in-process HEVC decoder, Vulkan renderer,
                          platform audio/clipboard/input modules
crates/lgx-client/src/dec_shim.c   libavcodec C shim (built by build.rs)
crates/lgx-server-macos/  ScreenCaptureKit/VideoToolbox server for macOS
crates/lgx-vkvideo/       native Vulkan Video H.265 decoder
helper/lgx-vtenc.swift    ScreenCaptureKit/VideoToolbox capture encoder
helper/lgx-cginput.c      macOS CGEvent input injection
helper/lgx-frontmost.m    frontmost-application PID/bundle ID for the macOS helper
helper/lgx-media.m        NX_SYSDEFINED media keys for the macOS helper
helper/lgx-macos-audio.swift  Core Audio process tap for the macOS server
helper/lgx-macos-cursor.m NSCursor shape helper for the local pointer
helper/lgx-pb.swift       NSPasteboard bridge (server and macOS client)
helper/lgx-pb-win.c       Win32 clipboard bridge for the Windows client
helper/lgx-reconnect-qt.cpp, lgx-resize-qt.cpp       Linux client dialogs
helper/lgx-reconnect-macos.swift, lgx-resize-macos.swift  macOS client dialogs
helper/lgx-reconnect-win.c, lgx-resize-win.c         Windows client dialogs
scripts/                  platform build/packaging scripts
tests/                    integration tests (wire protocol, secure record layer,
                          QUIC transport, client config, end-to-end sessions)
```

## Language and commits

**English only.** Every comment, docstring, user-facing message, log line,
README/docs section, commit message and PR description must be written in
English. Do not add Cyrillic text anywhere in the repository.

Commit format: `area: short imperative summary`, for example
`client: fall back to CUDA when VAAPI is unavailable`.

## Codec and video path

- **HEVC only.** Do not add an H.264 path, tile streaming or shared-memory
  transport; they were removed on purpose.
- **The only server is `lgx-server-macos`.** Do not reintroduce the Linux
  wlroots/portal capture path, VAAPI/NVENC encoder helpers, `lgx-uinput`, the
  per-client token registry or the Linux packaging units. Linux remains a
  supported client platform.
- **Stream shape.** ScreenCaptureKit is change-driven: a frame is produced only
  when the desktop changes, so the stream has no fixed frame rate. The client
  presents every decoded frame (`present_hz = 0`) and keeps the last image on
  screen between changes. Width, height, refresh and bitrate are dynamic; never
  hardcode 1920x1080/160.
- **A new client must not see delayed packets from a previous client.** With
  QUIC datagrams the server starts in `video_synced = false`, waits for
  `VIDEO_READY`, sets `need_idr`, and drops non-IDR access units until it has
  sent an HEVC IDR (NAL type 19 or 20). `CURSOR`/`CLIP_*` are unaffected. The
  client drops datagrams until its decoder is open, sends `VIDEO_READY`, and
  after a gap/incomplete frame asks for an IDR and waits for a complete
  keyframe.
- **macOS capture/encode helpers.** Capture and VideoToolbox encoding live in
  `lgx-vtenc` (spawned by the server) and emit `u32 length + u64 timestamp +
  Annex-B access unit`; the server forwards each access unit as QUIC datagrams
  with the 48-bit capture timestamp in the datagram header. The
  ScreenCaptureKit/VideoToolbox details
  (duplicate-frame skipping, constant quality, keyframe intervals, selftest)
  are documented under A/V sync.
- **Decoder selection is capability-driven.** Linux uses `lgx-caps` to match
  Vulkan Video, CUDA/NVDEC or VAAPI to the renderer's DRM node and imports
  dma-buf frames when possible. macOS chooses VideoToolbox (with native Vulkan
  Video first when a driver advertises H.265 decode); Windows chooses Vulkan
  Video, CUDA/NVDEC on NVIDIA, then D3D11VA. Software is always the fallback.
  `--decoder` forces one backend.
- **Zero-copy is Linux-only.** dma-buf export/import is a DRM concept; macOS and
  Windows download decoded frames to CPU NV12 (the native Vulkan decoder uses
  its readback path there). Do not enable `VK_EXT_external_memory_dma_buf`
  import on those platforms.

## Client UI

- One instance per server host: the client takes a non-blocking exclusive lock
  on `lgx-client-<uid>-<hash>.lock` in the runtime directory
  (`$XDG_RUNTIME_DIR` on Linux, the temp directory on macOS/Windows; Windows
  uses `LockFileEx`). A second launch for the same host exits before connecting
  or creating a window; different hosts use different locks.
- The window title is `lgx — <name>` and must not contain live stats or the
  server address; the profile name is enough. The client reconnects with
  exponential backoff after a lost session by restarting itself (exec on Unix,
  spawn + exit on Windows; window/audio are re-created); `--no-reconnect`
  disables it. The reconnect wait uses a child helper with an indeterminate
  progress bar and Cancel -> exit 2: `lgx-reconnect-qt` on Linux,
  `lgx-reconnect-macos` on macOS and `lgx-reconnect.exe` on Windows. The
  SDL/Vulkan client never links Qt.
  `--list`/`--check NAME` inspect profiles without printing tokens. The `<name>` is the profile section selected on the command line.
  `LGX_DEBUG_FPS` still prints per-second diagnostics to stderr.
- Client hotkeys are `Ctrl+Alt+Shift+G` (release/recapture the pointer), `Ctrl+Shift+Alt+F` (fullscreen),
  `Ctrl+Shift+Alt+M` (runtime-only toggle of background audio, not persisted;
  startup value comes from `[audio] mute_unfocused`; the OSD is a luma-style
  top-center text card (40 px, radius 8, 85% theme background, 20% border)
  rendered inside the Vulkan swapchain, not a separate window; audio, pointer
  and fullscreen toggles all select an OSD card; its font is
  resolved from KDE `kdeglobals` via `fc-match`, then `sans-serif`; point
  size/DPI come from kdeglobals/Xft/SDL scale and it is rasterized by FreeType
  with the fontconfig hintstyle; on macOS/Windows a system font (Arial/Segoe
  UI) is rasterized by the pure-Rust `fontdue` crate) and `Ctrl+Alt+Shift+Q`
  (quit). There is no
  manual compositor-shortcut release hotkey. `[input] cursor_grab = true`
  confines the pointer to the window with SDL mouse grab and keeps the
  original absolute motion. It must not change cursor visibility: while
  focused the host cursor is hidden and the guest cursor is composited into
  the video; focus loss shows the host cursor and excludes the guest cursor.
  `Ctrl+Alt+Shift+G` toggles only the confinement, and `cursor_grab = false`
  starts unconfined. Do not use SDL relative mode for this: it changed the
  pointer feel. `Ctrl+Alt+Shift+S` shows a live statistics card (fps, draw
  p50/p99, decoded, overwritten) for five seconds; `LGX_STATS_OSD=1` keeps it
  visible. Its font is resolved once and cached: calling `fc-match`/`xrdb`
  per update stalled the presenter and dropped frames. When the server's
  capture mode changes, a child dialog (`lgx-resize-qt` on Linux,
  `lgx-resize-macos` on macOS, `lgx-resize.exe` on Windows; the client never
  links Qt) asks `Change` / `Change and save` / `Cancel`; "save" writes
  width/height to the profile, "cancel" keeps the window and scales the new
  mode, and the same mode is not asked about twice. `LGX_FAKE_RESIZE=1280x800@60`
  injects one display change for testing. The
  keydown/keyup is swallowed and modifier key-ups clear the guest state.
  F9/F10/F11/F12 are ordinary keys and must reach the guest. The window
  decoration's close button must be handled as
  `WindowEvent::CloseRequested` and set `quit`; SDL does not send
  `Event::Quit` for it, and otherwise the process keeps running without a
  window.
- `[video] present_hz` (or `--present-hz`) caps how often a decoded frame is
  uploaded and presented: `0` (default) presents every frame, `auto` uses the
  display refresh. Skipped frames are dropped, not delayed, so the newest one
  still wins; keep the default for the lowest input latency.
- After a fullscreen toggle the client skips drawing until SDL reports the
  new window size (1.2 s cap). Vulkan acquire uses a 100 ms timeout and
  recreates the swapchain/semaphores on timeout; a UI watchdog exits
  immediately with code 2 (`_exit` on Unix, `ExitProcess` on Windows) if the
  main loop has not advanced for 3 s instead of leaving a frozen window.
- Client profiles: `~/.config/lgx/client.conf` on Linux/macOS and
  `%APPDATA%\lgx\client.conf` on Windows have shared `video`/`audio`/
  `input` sections plus `[archlinux]`, `[client2]` sections with `server`,
  `video_port`, `audio_port`, `pair_port` and `token`. A profile may override
  any shared setting (bare key such as `vsync`, qualified `video.vsync`, or
  the global field name such as `enabled`); CLI flags still win over the
  profile and the profile wins over the global section. There is no discovery;
  the client connects exactly to those ports. `[input] gamepads = false` (or
  `--no-gamepads`) skips the SDL gamepad subsystem and sends no `GAMEPAD`
  packets; keyboard/mouse are unaffected. `clipboard = false` disables sync,
  `clipboard_rich = false` forces plain text, and `clipboard_max_bytes` limits
  text payloads in both directions (0 = unlimited). The file clipboard has a
  fixed 16 MiB limit. `[input] cursor_grab = true` confines the
  pointer to the window; `Ctrl+Alt+Shift+G` toggles the confinement; cursor
  visibility stays remote-style (guest cursor while focused, host cursor when
  unfocused). Launch with
  `lgx-client archlinux`; the section name is the public client ID. There is no
  `[network]`, no `[default]`, no `client_id` field and no config migration.
  The file is mode 0600 on Unix. `[audio] connect` is an optional audio-address
  override. The macOS server settings live in `~/.config/lgx/macos.conf`
  (`network`, `video`); CLI flags override. `[audio] mute_unfocused = true`
  discards received audio and outputs silence while the window is unfocused. On
  Linux the native PipeWire playback stream stays active; on macOS/Windows the
  SDL3 playback stream keeps draining, and the secure audio stream is still
  drained on every platform.
- Pairing is server-initiated and explicit: `lgx-server-macos --pair
  --pair-name macbook` prints a one-time code; the client runs
  `lgx-client macbook --pair HOST:PAIRPORT --pair-code CODE`. The code protects
  the X25519/AES-GCM exchange; the token and the server's current video/audio
  ports arrive encrypted and are written to the profile. Pairing accepts one
  client for three minutes and five failed attempts. There is no LAN discovery,
  list-paired/unpair command or multi-client fan-out. The server has one token
  in `~/.config/lgx/macos.conf`; there is no per-client registry.
- SDL3 gamepads are opened through `GamepadSubsystem`; duplicate
  `ControllerDeviceAdded` events are filtered by device path. The current
  macOS server ignores `GAMEPAD` packets.
- Every SDL mouse motion event is forwarded immediately; do not coalesce
  motion per frame or per event batch. Coalescing cut the record count but
  measurably changed the pointer feel, which matters more than the syscalls.

## Client decoding

- `src/dec_shim.c` is compiled by `build.rs` against the installed FFmpeg
  headers. Do not mirror libavcodec structs in Rust.
- Backends: software (0), VAAPI (1), CUDA/NVDEC (2), Vulkan Video (3),
  VideoToolbox (4), D3D11VA (5). `pick_format` uses `ctx->opaque` to request
  the matching hardware format. macOS and Windows hardware frames are
  transferred to CPU NV12 by the shim; only Linux exports dma-buf.
- Vulkan Video uses FFmpeg's Vulkan hwaccel (`AV_HWDEVICE_TYPE_VULKAN`,
  `AV_PIX_FMT_VULKAN`) and is tried first when the renderer's physical device
  advertises `VK_KHR_video_queue` + `VK_KHR_video_decode_queue` +
  `VK_KHR_video_decode_h265`. Its frames are downloaded to CPU NV12: FFmpeg's
  Vulkan -> DRM_PRIME map exports the memory object but no layer planes
  (`nb_planes = 0`, even with linear tiling or `DISABLE_MULTIPLANE`), so the
  dma-buf import path cannot consume them. It is not an fps cap: the backend
  sustains the full 158-160 fps stream. VAAPI/CUDA/software remain fallbacks.
- The client asks the decoder for dma-buf frames when the Vulkan device
  advertises `VK_KHR_external_memory_fd`, `VK_EXT_external_memory_dma_buf` and
  `VK_EXT_image_drm_format_modifier`; `LGX_NO_DMABUF=1` forces the CPU path.
  The shim reports the DRM fourcc, modifier, per-plane fd/offset/pitch and
  whether the frame is one NV12 layer or two (R8 luma + R8G8 chroma) layers.
  `av_hwframe_map` only produces a DRM descriptor when the destination frame's
  format is `AV_PIX_FMT_DRM_PRIME`; without that it quietly maps to CPU NV12.
  FFmpeg's CUDA hwcontext has no DRM_PRIME export, so NVDEC frames always take
  the CPU path.
- `src/vk.rs` imports those planes with
  `VkImageDrmFormatModifierExplicitCreateInfoEXT` + `VkExternalMemoryImageCreateInfo`
  (DMA_BUF), imports each fd with `VkImportMemoryFdInfoKHR`, and samples R8 /
  R8G8 views of the result. A single NV12 layer becomes one two-plane image
  (views use `VK_IMAGE_ASPECT_PLANE_0/1_BIT`, which requires `MUTABLE_FORMAT`
  and a format list); two decoder layers become two single-plane images. Any
  failure is logged once and that frame — and every later dma-buf frame — is
  downloaded to CPU NV12 instead, so an unsupported modifier cannot black out
  the window.
- Import requires the decoder and the renderer to use the same GPU driver
  (Intel VAAPI + Intel Vulkan, for example). `LGX_VK_DEVICE=<substring>` pins
  the Vulkan physical device by name; without it a discrete GPU is preferred
  and cross-driver modifiers usually fail the import (with a logged reason).
- `src/vk.rs` also owns the Vulkan instance, surface (from SDL), swapchain,
  render pass and pipeline. On the CPU path two textures (R8 for Y, R8G8 for
  UV) are uploaded from staging buffers each frame; a full-range BT.709 shader
  converts to RGB either way.
- Shaders are SPIR-V files committed under `src/shaders/`. Regenerate after
  editing GLSL:
  `glslangValidator -V shaders/video.vert -o shaders/video.vert.spv`.
- Decoder selection happens **after** Vulkan init. On Linux it uses `lgx-caps`:
  Vulkan Video first when the driver advertises the H.265 decode extensions,
  then the backend that matches the renderer's DRM node (CUDA on nvidia-drm,
  VAAPI on the same node otherwise), then any VAAPI device, software last.
  macOS uses Vulkan Video when advertised, then VideoToolbox; Windows uses
  Vulkan Video when advertised, then CUDA/NVDEC on NVIDIA, then D3D11VA. The
  decoder order is logged at startup. `--decoder` forces one backend. Do not go
  back to matching the GPU marketing name on Linux: a hybrid system needs the
  node match to know whether dma-buf import can work.
- The native Vulkan Video decoder does not implement the SPS conformance
  window. NVENC codes 720-line video as 1280x736 plus a 16-line crop, so the
  client detects `SpsInfo::display_*() != coded size` and falls back to
  FFmpeg (which crops correctly) instead of presenting 736 lines. Do not
  remove that check without cropping the DPB views.
- The VDENC low-power encoder ignores `max_b_frames = 0` and emits
  hierarchical B-slices: the live 1920x1080@160 stream has `slice_type = 0`
  (PPS `num_extra_slice_header_bits = 0`). FFmpeg decodes it; a native Vulkan
  decoder must do POC/DPB reordering, never assume IPPP. `LGX_DUMP_BITSTREAM=<path>`
  writes the received Annex-B access units for offline decoder tests.
- `LGX_VULKAN_VIDEO=native` selects the in-tree Vulkan Video H.265 decoder
  (`lgx-vkvideo::decoder::NativeDecoder`) instead of FFmpeg: it owns its
  instance/device/video decode queue, builds the session from the in-band
  VPS/SPS/PPS and returns dma-buf frames. It sustains 157-159 fps at 1080p160.
  It is the default when the device supports Vulkan Video and (on Linux)
  dma-buf import; macOS and Windows enable it when a decode queue exists and
  use its CPU readback. `LGX_VULKAN_VIDEO=ffmpeg` (or `0`), `--decoder` other
  than Vulkan, and any native setup/decode error fall back to FFmpeg
  (Vulkan/VAAPI/VideoToolbox/D3D11VA/software).
  - **The DPB slot is the decoded picture.** `dst_picture_resource` must be
    the same picture resource as `pSetupReferenceSlot`; the code used to
    decode into a separate `out` image and export a DPB slot that the driver
    happened to fill, which is not portable (Mesa validates the VUID).
  - **A slot is never rewritten while the client still shows it.** The
    decoder keeps six slots and each `DmaFrame` carries a hold; the client
    drops the frame only after the next `draw()` has waited for the previous
    submit's fence, and `decode()` waits (2 s cap) for a slot that is neither
    a current reference nor held. Without that hand-off the decoder reused a
    slot two frames later and the renderer sampled memory being overwritten:
    persistent garbage over part or all of the window that only a client
    restart cleared, while the same access units decoded cleanly with FFmpeg.
  - The decoder picks the same class of GPU as the renderer (discrete when
    present, `LGX_VK_DEVICE` pins by name): the exported dma-buf is imported
    there, and a hybrid system must not decode on the iGPU while rendering on
    the dGPU.
  - **dma-buf export is optional.** If the device cannot export the decode
    layout as a DRM-modifier dma-buf (`LGX_NATIVE_CPU=1` forces this), the
    decoder allocates plain DPB images and `readback()` copies each picture
    to CPU NV12, so the native decoder still works on drivers without
    exportable video images (just without zero-copy).
  - A new in-band VPS/SPS/PPS whose parsed fields differ from the configured
    ones reconfigures the session. Encoder rebuilds (rate control, resize) can
    change them, and decoding with a stale PPS misparses every later slice
    header.
  - `src/bin/native_dump.rs` decodes a captured Annex-B stream and writes
    NV12 frames; comparing them against `ffmpeg -f hevc` is how the decoder is
    verified (the client writes the stream with `LGX_DUMP_BITSTREAM`).
- One decode thread owns libavcodec; the window takes only the newest frame
  from a one-slot mailbox.
- Gamepad state snapshots go over the same QUIC control stream. The current
  macOS server ignores `GAMEPAD` packets; the client still sends them.
- The Vulkan window is created with `.vulkan()` after
  `video.vulkan_load_library_default()`; there is no GL context anymore.

## Colour

Full-range BT.709 end to end. The macOS server captures and encodes the full
range, the Vulkan shader converts full-range BT.709 to RGB, and the HEVC VUI
says `yuvj420p`/BT.709. The Linux VPP/GL colour conversion paths were removed
with the Linux server; do not reintroduce VAAPI/VPP-specific colour handling in
the client.

## Input and clipboard

- The macOS server injects input through `lgx-cginput`. The removed Linux
  server's root `lgx-uinput` helper, `/run/lgx-input.sock` and its systemd units
  are gone; do not reintroduce them.
- Gamepads are forwarded as 24-byte `GAMEPAD` state snapshots (slot, buttons
  bitmask, six i16 axes, two hat bytes). Button bit order is shared with
  `crates/lgx-client/src/pad.rs`; do not reorder it. The current macOS server
  ignores `GAMEPAD` packets, but clients still send snapshots when gamepads are
  enabled.
- Client scancodes must be masked with `& 0x1ff`.
- `MODS` is sent before every `KEY` on all clients; the macOS server ignores
  `MODS`/`KEYMAP` and derives modifiers from the `KEY` stream. Keep sending the
  messages so the wire framing stays compatible.
- macOS function keys must be posted with `CGEventPostToPid(frontmost)`
  (`helper/lgx-cginput.c`), not at `kCGHIDEventTap`: macOS consumes F11 there
  as Show Desktop, so the focused app never sees it. This applies only to
  F1-F12; every other key stays on the HID tap so Cmd+Tab and Mission
  Control's Ctrl+Left/Right keep working.
- macOS media keys (mute, volume, play/pause, next/previous, brightness) are
  `NX_SYSDEFINED` events, not keyboard keycodes; `helper/lgx-media.m` builds
  them and `lgx-cginput` maps the Linux evdev consumer codes to
  `NX_KEYTYPE_*`. The client maps SDL media scancodes 262..=272 to those evdev
  codes; mute/volume already come from the HID table. SDL3 exposes no
  brightness scancode, so the helper's brightness mapping waits for a client
  that can produce evdev 224/225.
- macOS synthetic clicks use the last motion point, not the current system
  cursor (a cursor warp can lag), carry a computed
  `kCGMouseEventClickState` for double/triple clicks, and keep at least 30 ms
  between down and up. The client resends its pointer position before a press
  but does not set `SDL_MOUSE_FOCUS_CLICKTHROUGH`: the click that focuses the
  window must only focus it, never activate a guest control under the pointer.
- macOS has no system-wide back/forward for mouse buttons 3/4: the
  WindowServer gives them to the app under the pointer, and Safari/Finder
  ignore them. `lgx-cginput` mirrors Mac Mouse Fix's Universal Back and
  Forward: the app under the pointer picks the method. A synthetic trackpad
  navigation swipe (the undocumented CGEvent fields Mac Mouse Fix and
  SensibleSideButtons use, posted at `kCGSessionEventTap`) is the default for
  Safari, Finder and the other `com.apple.*` apps; Preview, Music, TV, Books,
  App Store, System Settings, Zotero and Warp get Cmd+[ / Cmd+], Notes and
  Freeform get Opt+Cmd+[, Calendar and Acrobat get Cmd+Left/Right; everything
  else gets the raw button 3/4 so Chrome, Firefox and editors keep their own
  handling. The menu-shortcut fallback uses ANSI keycodes; Mac Mouse Fix also
  emulates Apple's key-equivalent localization for non-ABC layouts, which this
  helper does not.
- macOS cursor shape: `helper/lgx-macos-cursor.m` polls
  `NSCursor.currentSystemCursor` (Objective-C; the Swift binding is obsolete),
  crops the alpha bounds and the server forwards `CURSOR_IMAGE` (1x RGBA plus
  hotspot). It polls at 60 Hz; the client checks for a shape every iteration
  and its idle SDL wait is 10 ms, because a static macOS capture produces no
  frames to wake it. The client installs the shape as an SDL color cursor, so
  resize/move/wait shapes show while the pointer itself is still drawn
  locally. There is no idle-based hiding: the local pointer stays visible
  until the server sends CURSOR_HIDDEN. The protocol carries that message for
  a server that can detect a hidden guest cursor; the public macOS APIs no
  longer expose that state. Never composite the cursor into the video: it
  trails the pointer.
- `--display N` input: `lgx-vtenc` reports the ScreenCaptureKit display id,
  the server passes it as `LGX_DISPLAY_ID` to `lgx-cginput`, and motion/clicks
  are mapped against `CGDisplayBounds` of that display, not the main display.
- macOS smooth scrolling is driven by `CVDisplayLink`: one pixel scroll event
  per display frame with `kCGScrollWheelEventScrollPhase`
  began/changed/ended. A background `nanosleep` is coalesced by macOS to
  ~30 Hz and makes the animation stepped even on a 120 Hz panel.
  `take_slice(0)` must return 0, or every vertical event also jitters
  horizontally by a pixel. `LGX_SMOOTH_SCROLL=0` falls back to line events.
- **Rich text and files, platform-native.** The Linux client uses
  `wl-clipboard_rs::watch::Watcher` (event-driven, no polling and no `wl-paste`
  subprocess) plus `copy_multi`; macOS uses the `lgx-pb` NSPasteboard helper,
  and Windows uses the `lgx-pb.exe` Win32 helper. The macOS server uses the same
  `lgx-pb` helper. The helpers speak the big-endian u32 length + kind + payload
  framing (1 text, 2 rich, 3 file, 4 publish-now). The macOS server skips the
  watcher's initial event so an old guest clipboard cannot overwrite the host on
  connect; the client asks the helper to publish its initial clipboard (kind 4).
  If the offer contains `text/html`, it becomes `Clip::Rich { html, text }`;
  otherwise `Clip::Text`. `CLIP_SET_HTML` carries u32 html length + HTML + plain
  and the server broadcasts `CLIP_DATA_HTML`; plain uses `CLIP_SET`/`CLIP_DATA`.
- Rich clipboard is installed with `wl-clipboard-rs::copy_multi` on Linux,
  offering plain text first and `text/html` second. Plain must be first so the
  extra text MIME fallbacks use it; never put HTML first. The macOS and Windows
  helpers set the native HTML and plain formats (`public.html` plus
  `public.utf8-plain-text`, `CF_HTML` plus `CF_UNICODETEXT`).
- On connect the Linux client's watcher sends its current host clipboard and the
  macOS/Windows helpers publish theirs on request; the macOS server ignores its
  helper's initial event, so the host clipboard wins.
- One **light regular file** can be synchronized in each direction (16 MiB
  limit, `lgx_proto::file::MAX_BYTES`). It uses FILE_BEGIN (u32 LE name length,
  UTF-8 name, u64 LE size), FILE_DATA and FILE_END. The receiver writes a temp
  file under the platform cache (`~/.cache/lgx/clipboard` on Linux,
  `~/Library/Caches/lgx/clipboard` on macOS, `%LOCALAPPDATA%\lgx\clipboard` on
  Windows) and offers it as a file URL (`text/uri-list` +
  `x-special/gnome-copied-files` on Linux, an NSURL file pasteboard item on
  macOS, `CF_HDROP` on Windows). Multiple files, directories and oversized files
  are left untouched rather than turned into text; a file offer must never fall
  back to text. Receivers record the file signature to suppress the clipboard
  echo.
- Never add clipboard hotkeys, `CLIP_GET`/`CLIP_ACK` or a paste injection back.
  Normal Ctrl+C/Ctrl+V is the whole UX.
- **Lossless audio is FLAC.** After the float->s16 conversion the server
  encodes every chunk as one self-contained FLAC frame and frames it as
  `LGXF` + u64 LE timestamp + u32 LE length + frame; the client decodes it with
  `claxon` and keeps the same timestamp/ring path as `LGXA`, so A/V sync is
  unchanged. Each frame carries its own block size and stream parameters, so
  there is no stream-level buffering and no added latency. A chunk that cannot
  be framed (too short, odd length) or would not shrink is sent as `LGXA` PCM
  instead. The client opts in with `AUDIO_FLAC` right after `AUDIO_SYNC`; a
  server that predates it keeps sending PCM and an old client never asks.
  Measured: a 512-frame chunk of a tone costs 426 bytes against 2048 bytes of
  PCM, and 512 frames of silence fit in under 120 bytes. Tests:
  `flac_frame_round_trips_and_is_smaller_than_pcm`,
  `silent_chunk_costs_almost_nothing`.
- Audio is on by default (`--no-audio` disables it) and uses the same secure
  handshake/record layer with the token PSK. The macOS server captures the
  system mix in `lgx-macos-audio` (Core Audio process tap, float32 converted
  once to s16le 48 kHz stereo with TPDF dither); the helper also reads the
  default output device's volume/mute and scales the samples. The client plays
  through native PipeWire on Linux (`pipewire-rs`; do not reintroduce
  `parec`/`pacat`, PulseAudio compatibility or helper processes) and through
  SDL3 on macOS/Windows (Core Audio / WASAPI underneath). The SDL3 subsystem
  handles are main-thread bound, so `audio::start` opens the SDL stream on the
  main thread and spawns only the network reader. The ring/prebuffer policy is
  shared in `PlaybackState::fill_output` by the PipeWire and SDL callbacks.
- Linux PipeWire playback properties: `application.name = lgx - <profile>`,
  `media.name = lgx audio (<profile>)`, `application.process.binary =
  lgx-client`, `application.icon_name = lgx`, `node.name` and
  `node.description` set to `lgx - <profile>` (some mixers label by node), plus
  `node.always-process = true`, `node.pause-on-idle = false`,
  `node.suspend-on-idle = false` and `node.latency = 1024/48000`. Set the
  client properties through `connect_rc(Some(properties))` as well as the
  stream properties. The client waits for the playback stream to reach
  `Streaming` before connecting the audio QUIC session so the server cannot
  fill the ring with a startup backlog.
- Client ring/prebuffer policy (shared by PipeWire and SDL): 64 KiB ring and a
  12 KiB target cushion (three server chunks). Prebuffer until the target is
  available, count underruns, rebuild the cushion after an underrun, and trim
  only a runaway backlog above 32 KiB down to 16 KiB. Do not trim to one
  quantum on a normal callback. `mute_unfocused` drains the ring and emits
  silence; the network reader still drains the secure audio stream.
- Timestamped records use the `LGXA` framing described under A/V sync; the
  12 KiB cushion is unchanged by sync.
- The macOS process tap must follow the default output device's volume/mute so
  changing the guest volume changes the stream. When FineTune is running (it
  re-renders apps through its own tap), LGX would capture both the raw app
  stream and FineTune's copy, which is audible doubling: the helper then
  captures only the mixer's output plus the system sound daemon
  (`systemsoundserverd`, which FineTune filters out of its own taps), and a
  second mute-only tap silences everything else locally. Keep that mute tap:
  the capture tap alone leaves audio that is not in the capture audible on the
  Mac. The capture tap mutes the mixer and the sound daemon themselves. Both
  topologies are rebuilt when the mixer or the sound daemon appears or quits.
  `LGX_AUDIO_MIXERS` overrides the comma-separated bundle-ID list and
  `LGX_AUDIO_TAP=global` disables the mixer topology for debugging. FineTune
  also lists the audio helper itself as `server`: it is a Core Audio client
  with the app's bundle ID (`dev.b612s.lgx.server`) but no
  `NSRunningApplication`, so FineTune falls back to the last bundle-ID
  component. It produces no audible output; hide it with FineTune's ignore
  (eye) button instead of changing the helper's signing identifier, which TCC
  relies on.

## A/V sync

- Video access units carry a 48-bit capture timestamp in microseconds in the
  QUIC datagram header's `ts_us` field. `lgx-vtenc` timestamps at the
  ScreenCaptureKit callback, before encoding, and frames it as `u32 BE length,
  u64 BE timestamp, AU`. Zero means unknown.
- The macOS audio helper frames each PCM write as `u64 LE timestamp, u32 LE
  byte count, PCM`. The server forwards `LGXA, u64 LE ts_us, u32 LE length,
  PCM`; the client also accepts raw PCM from an old server and plays it
  without sync. Update client and server together for the macOS path.
- The client tracks the server timestamp at the audio ring's head. The
  video hold is **opt-in** (`LGX_AV_SYNC=1`): holding the newest frame until
  the audio head reaches its capture timestamp made the presenter miss slots
  and drop frames at 60 Hz, while the natural offset is only a few tens of
  milliseconds. With the hold enabled `AV_MAX_HOLD_US` caps it at 30 ms; a
  head that has not advanced for 200 ms disables it. `LGX_DEBUG_AV=1` prints
  head/video/wait, and `LGX_AV_LEAD_US` tunes the target. Do not make the hold
  larger or enable it by default: a deep audio backlog would become video lag.
- Timestamps are written by the same host clock: `mach_absolute_time` on
  macOS for video and `DispatchTime.now()` for the audio helper. Do not mix a
  wall-clock epoch into one side only.
- Video and audio timestamps are both a server monotonic clock; the client
  compares them with `PONG` and the audio timeline, so the two sides must share
  one clock. The Linux server's `CLOCK_MONOTONIC` path was removed with that
  server; do not add a wall-clock epoch on one side only.
- **VideoToolbox constant quality.** `--vt-quality Q` (0..1, `LGX_VT_QUALITY`)
  sets `kVTCompressionPropertyKey_Quality` and drops the bitrate target; `Q=0`
  keeps the CBR/AverageBitRate path. Quality mode is what a desktop wants: a
  static screen costs nothing, an active one spends bits where the picture
  needs them, and the encoder never drops a frame to hit a rate. Measured at
  1920x1200 with an active screen: 200 Mbit/s CBR cost 14.4 MiB/s, 50 Mbit/s
  6.2 MiB/s, quality 0.7 **1.4 MiB/s** and quality 0.5 0.2 MiB/s, all at the
  same ~30-40 encoded fps, and quality mode also made the emit call 5x faster
  (0.1 ms against 0.5-0.8 ms). `--vt-max-delay N` sets VideoToolbox's
  `MaxFrameDelayCount` (0 leaves it unset); it made no measurable difference.
- **ScreenCaptureKit repeats frames.** With `--fps 120` on a 60-78 Hz panel
  SCK delivers each frame twice: the log shows `SCK 77.4 fps (30.0 unique)`.
  Submitting the duplicates made VideoToolbox silently drop the new frames
  (encoded 30 of 77), which is where the "macOS encodes 30 fps" came from.
  `lgx-vtenc` now skips a callback whose presentation timestamp equals the
  previous one, so `encoded` always equals `unique`; the encoder's own
  `--selftest` at 1200p sustains 120 fps (7200 frames in 60 s).
- **Measured on the live desktop (screen in use, 1920x1200):** `lgx-vtenc`
  encoded 34-90 unique fps (81-90 while windows move, SCK delivered ~100
  callbacks/s) and the server wrote **0.1-0.6 MiB/s**, with IDR bursts of
  45-89 KiB/s when a keyframe happened. CPU: `lgx-server-bin` 2-8 %,
  `lgx-vtenc` 0.6-8.8 %, `lgx-macos-audio` 0.1-1.4 %. The earlier
  1.4-1.7 MiB/s figure was a synthetic worst case (a large square moving every
  8 ms), not normal desktop use.
- **Periodic keyframes are tunable.** `--vt-keyframe-interval S`
  (`LGX_VT_KEYFRAME_INTERVAL`, default 10, 0 = VideoToolbox default) sets
  `MaxKeyFrameInterval`; a constant-quality IDR costs 45-90 KiB at 1200p, so a
  2 s interval spent a noticeable share of the traffic on keyframes. The client
  still asks for an IDR explicitly when it needs one. The stats line now reports
  `IDR x/s y KiB/s (n requested)` so the share is visible; `requested` counts
  the keyframes the *client* asked for after it dropped a frame. Measured: with
  a live client the two keyframes in a 5 s window were both requested, so the
  keyframe traffic is client-driven, not a VideoToolbox timer.
  `--no-vt-speed-over-quality` turns off VideoToolbox's speed hint (more
  encoder CPU, usually fewer bits).
- **The client's pre-decode queue is the other half of the pair.** It holds 20
  access units, evicts the oldest when full (newest wins) and then *resyncs to
  the next keyframe*: feeding frames whose references were evicted makes
  libavcodec drop every one of them ("Could not find ref with POC n"), which
  measured 10 fps of a 35 fps stream. The video receiver asks for an IDR
  within 50 ms of an eviction. Measured against the macOS server, 1920x1200: 33-35 fps
  decoded of 40 encoded, `capture->present` p50 11-13 ms, p99 18 ms. A deeper
  queue alone (64) also decodes everything but at p99 ~240 ms, so the
  eviction policy, not the depth, is what keeps latency down.
- **Measured with real motion (a 60 fps test video playing, 1920x1200):**
  42.6 encoded fps at **0.2 MiB/s**, `capture->present` max age 56 ms, IDR
  0.2/s 4.6 KiB/s (none requested), CPU `lgx-server-bin` 3.6 %, `lgx-vtenc`
  1.1 %, `lgx-macos-audio` 1.0 %. Idle desktop: 0.0 MiB/s video and ~17 KiB/s
  of FLAC audio. `lgx-client --no-window --screenshot FILE` writes the decoded
  frame as NV12 PPM (6.2 MB at 1080p); it only fires on a frame the client
  actually decoded, so on a resyncing session with no IDR yet no file appears.
- **Encoder quality without a display.** `lgx-vtenc --selftest --out FILE`
  encodes 120 frames of a deterministic pattern (luma `(col/8 + frame*3) % 200
  + 20`, chroma 128, frame index starting at 1) through the same VideoToolbox
  session, so the quality knob can be checked on a headless Mac: demux the
  `u32 BE length, u64 BE timestamp, AU` records, decode with
  `ffmpeg -f hevc -i FILE -f rawvideo -pix_fmt yuv420p`, and compare against
  the pattern. Measured at 1080x720: quality 0.7 gives 76 742 bytes for 120
  frames at PSNR mean 33.8 dB (max 62.1), quality 0.3 gives 61 832 bytes at
  32.8 dB (max 50.0) — the knob moves quality in the right direction, and the
  transport changes (duplicate frames skipped, longer keyframe interval) never
  alter the encoder's quality setting.
- `lgx-vtenc` logs `SCK x fps (y unique), encoded z fps, encode errors n`
  every 5 s and whether VideoToolbox chose the hardware encoder. `unique`
  counts callbacks with a new presentation timestamp; `encoded` should equal
  it. A gap between the two means VideoToolbox dropped input, and a gap
  between SCK and unique means ScreenCaptureKit repeated frames. The first
  frame of every session is forced to an IDR.

## Pairing and clients

- `lgx-server-macos --pair --pair-name NAME` binds the configured pair port on
  the configured interface, prints a one-time code, accepts one client for three
  minutes, and exits after five failed attempts. It is a local admin action and
  must not become an always-on endpoint.
- The client enters that code with `lgx-client NAME --pair HOST:PAIRPORT
  --pair-code CODE`; the pairing channel is protected by the code as PSK. The
  long-term token and the server's current video/audio ports are sent only
  inside that channel and written to `[NAME]`.
- The server is single-client: one video connection at a time; a new audio
  client replaces the previous audio session (releasing a stale QUIC
  connection after a crash). The client may keep profiles for several
  servers and run one instance per server host.
- The server has one token in `~/.config/lgx/macos.conf` (0600), never in the
  LaunchAgent: startup removes a legacy `--token` pair from
  `ProgramArguments` (launchd caches the plist, so restart the agent once).
  `--rotate` rewrites the config; `--token` on the command line is deprecated
  because it is visible in `ps`. There is no per-client registry, `--list` or
  `--revoke`.
- The client sends its ID in a plaintext frame before `LGX1`. The ID is public;
  the server still reads it before authenticating with the single configured
  token. Never send the token before the handshake.
- The token is both the auth secret and the transport PSK. Keep client profiles
  and `macos.conf` mode 0600.

## Transport

- **QUIC is the only transport.** The video/control port (default 5902), the
  audio port (5903) and the one-shot pairing port (5904) are QUIC/UDP
  listeners; there is no TCP listener and no raw-UDP fallback. Both the control
  and audio connections begin on a QUIC bidirectional stream with a public
  client-ID frame followed by the `LGX1` handshake: ephemeral X25519, two
  random 32-byte nonces, and the auth token mixed as the HKDF-SHA256 IKM. Each
  direction gets an AES-256-GCM key and an independent nonce counter. Never add
  a plaintext fallback.
- `crates/lgx-quic` owns the QUIC endpoints/runtime, the ephemeral self-signed
  server certificate, the blocking `QuicStream` adapter, and the video
  datagram send/receive channel. The client does not pin the certificate;
  identity and authentication stay in the token/code PSK handshake. Do not move
  trust to unpinned TLS or add a certificate-pin profile field without reworking
  pairing and every client profile.
- `crates/lgx-proto/src/secure.rs` owns the handshake and record layer over
  the `Stream` abstraction. Small records are sealed in place in the reusable
  buffer (no per-frame temporary Vec/copy); keep this fast path when touching
  the record layer. Records are split into 32 KiB chunks; the
  length/index/chunk length are included in the AEAD associated data.
  `Secure::close` closes the QUIC connection. `recv_msg_raw` keeps the 12-byte
  header in front of a payload; `recv_msg` is only for small control messages.
  AES-256-GCM is AES-NI accelerated and is negligible at the control/audio
  bitrates.
- **Video is QUIC datagrams, not a stream message.** `crates/lgx-proto/src/video.rs`
  defines the header: magic `LGXQ`, version, flags (bit 0 = keyframe), u32
  frame id, u16 fragment index/count, 48-bit capture timestamp, then the
  access-unit fragment. QUIC encrypts and authenticates datagrams; do not add
  an AES-GCM layer, session key or NACK. The server caps the fragment payload
  at 1200 bytes or the connection's datagram limit, waits for `VIDEO_READY`,
  forces an IDR, and sends only keyframes until the reference chain is synced.
  The client reassembles in frame order; a missing fragment, gap or incomplete
  frame drops state, sends `IDR`, and waits for a complete keyframe. There is no
  TCP fallback and no raw-UDP path.
- The macOS server's `lgx-vtenc` forces the first frame of a session to IDR; the
  server's `video_synced` gate keeps it from sending non-IDR access units until
  the client has a fresh reference chain. Do not remove either.
- `PING` (client) and `PONG` (server, payload = monotonic microseconds) let the
  client estimate the clock offset and print `capture->present` latency; the
  `--bench`/`--no-window` summary reports p50/p99 when the offset is known.
- One QUIC connection per client carries video/control: a bidirectional stream
  with the secure record layer plus datagrams for video. Audio uses a separate
  QUIC connection on the audio port; pairing uses a temporary QUIC listener on
  the pair port and exits after one client. Each connection carries its own
  secure handshake.
- One message is a 12-byte header + optional payload; `a` is the payload length
  for `AUTH`/`KEYMAP`/`CLIP_*`/`FILE_*`/`GAMEPAD`/`CURSOR_IMAGE`/`PONG`; the
  header and payload are inside a secure record.
- First message is `AUTH`; the server then sends `HELLO` (codec, width,
  height) before registering the client. Audio sends its token as a secure
  record after the handshake, then `AUDIO_SYNC`/`AUDIO_FLAC`.
- One writer thread per client; video access units are fragmented and written
  as QUIC datagrams, never copied into a secure stream record.
- Video packets dropped because a client is behind trigger a rate-limited IDR
  request (no more than twice a second).
- The record-layer and end-to-end tests use the test-only in-memory `pipe`
  transport from `lgx-proto` (`test-transport` feature); `tests/quic.rs` uses
  real loopback QUIC endpoints. Production code must not open a TCP socket.

## Build and checks

```bash
cargo build --release -p lgx-client
cargo test --workspace   # includes the `tests/` integration suite
scripts/check.sh          # clippy + build + tests on Linux
scripts/check-container.sh  # the same check inside archlinux:latest
./packaging/build.sh      # Arch Linux client package
./scripts/build-macos-client.sh   # LGX Client.app, on a Mac
./scripts/build-macos-app.sh      # LGX Server.app, on a Mac
./scripts/build-windows-client.sh # MSYS2 or mingw-w64 cross build
```

Packaging layout: `packaging/build.sh` builds only `lgx-client` from the
committed tree and puts the `*.pkg.tar.zst` in the repository root.
`make-source.sh` writes the only source tarball,
`packaging/lgx-<version>.tar.gz`, and refuses a dirty tree. makepkg's work
trees belong in `target/pkgbuild` (git-ignored); never commit or keep
`packaging/*/src`, `packaging/*/pkg` or per-package copies of the tarball.
Bump `pkgrel` in a PKGBUILD for every rebuild; the build script fails when the
result would be older than the installed package. `build.sh` also writes a
temporary PKGBUILD copy with the real `sha256sums` (the tracked one keeps
`SKIP`), so makepkg verifies the source archive instead of trusting it.

The Linux client still needs FFmpeg headers, SDL3, `ash` (Vulkan bindings) and
a Vulkan driver at build/runtime; the Qt reconnect/resize helpers are compiled
by the Arch PKGBUILD or with the two `g++` commands in the README. The macOS
client needs Xcode Command Line Tools, SDL3, FFmpeg, MoltenVK and the Vulkan
loader; its build script compiles the Swift helpers and bundles SDL3/FFmpeg
dylibs. The Windows client needs the `x86_64-pc-windows-gnu` target, mingw-w64,
SDL3 and FFmpeg; its build script compiles the Win32 helpers and copies runtime
DLLs. `cargo check -p lgx-client --target x86_64-pc-windows-gnu` is useful for
type-checking the Windows code when only host FFmpeg headers are available; the
C shim uses the host compiler unless `CC_<target>` is set, so real cross builds
still need a target compiler and Windows headers/libraries. macOS builds need a
Mac toolchain/SDK (the Linux `ring` C dependency cannot compile for Darwin
without one).

The old Linux-server test hooks and examples (portal/PipeWire producer,
`kde_probe`, `LGX_TEST_PW_*`, `LGX_TEST_NO_ENCODER`, VAAPI helpers) were removed
with the Linux server.

## macOS app icon

- `assets/AppIcon.icon` is the Icon Composer source (PNG layers + `icon.json`);
  `assets/make-macos-icon.py` renders it, and
  `scripts/compile-macos-icon.sh` compiles it with `actool` into
  `assets/Assets.car` + `assets/lgx.icns`.
- The app must ship `Assets.car` and `CFBundleIconName=AppIcon`; the `.icns`
  is the pre-macOS 26 fallback. Keep the Liquid Glass groups and the
  light/dark/tinted specializations in the `.icon`; a flat `.icns` loses them.
- The top-level fill covers the full 1024 square; the system applies the
  squircle. Transparent margins make macOS wrap the icon in a white platter.

## Known pitfalls

1. QUIC is the only transport; a TCP-era client or server cannot connect.
   The secure layer is mandatory: an old client without the client-ID preface
   fails the handshake, so update client and server together. The token is the
   PSK and is never transmitted; never send it before the handshake.
2. `av_hwframe_map` maps to CPU memory unless `dst->format` asks for
   `AV_PIX_FMT_DRM_PRIME`; the destination frame must outlive the Vulkan import
   because it owns the descriptor and its fds. Importing an fd transfers it to
   Vulkan, so the client `dup()`s it first. A DRM-modifier image must be
   validated with `vkGetPhysicalDeviceImageFormatProperties2` (chained
   `VkPhysicalDeviceImageDrmFormatModifierInfoEXT`) and its plane count with
   `VkDrmFormatModifierPropertiesListEXT` before `vkCreateImage`, otherwise the
   failure only shows up as
   `VK_ERROR_INVALID_DRM_FORMAT_MODIFIER_PLANE_LAYOUT_EXT`. This path is Linux
   only.
3. The Vulkan swapchain needs `SDL_WINDOW_VULKAN` (`.vulkan()`) and
   `SDL_Vulkan_LoadLibrary` (`vulkan_load_library_default`) before window
   creation. Vulkan NDC y=-1 is the top of the viewport; the fullscreen
   triangle maps UV (0,0) there, so no vertical flip is needed.
4. `VkSurfaceKHR` comes from SDL; the sdl3 crate must be built with its `ash`
   feature so the surface types match the `ash` crate. Do not mix a raw `u64`
   surface with `ash` handles.
5. `vkAcquireNextImageKHR` with `UINT64_MAX` freezes the whole client during a
   fullscreen/resize transition. Never wait forever there. Reset the in-flight
   fence only after a successful acquire, and recreate the frame semaphores when
   the swapchain is recreated.
6. SDL3 needs `WAYLAND_DISPLAY` on Linux; on a systemd user service set it
   explicitly.
7. `wl-copy` over SSH keeps stdout open in its forked daemon; redirect
   stdout/stderr to `/dev/null` in manual tests or the SSH command hangs.
8. HEVC 4:2:0 cannot carry RGB subpixel antialiasing. Guest text rendered with
   `rgba=rgb` (GTK3 `gtk-xft-rgba=rgb`, KDE sub-pixel rendering) shows coloured
   fringes after encoding, especially in screenshots. The fix is grayscale
   antialiasing in the guest, not a colour-matrix change in the Vulkan shader.
   HDR is unsupported end to end.
9. A clamshelled MacBook, or a display that already fell asleep, has no entries
   in `SCShareableContent.displays`; `lgx-vtenc` then fails with "no displays
   available" and the session ends immediately. The launcher declares remote
   user activity (`IOPMAssertionDeclareUserActivity` with
   `kIOPMUserActiveRemote`) when a session starts, because
   `PreventUserIdleDisplaySleep` keeps an awake display on but does not power a
   sleeping one back on. `lgx-vtenc` retries for five seconds so the wake can
   land after the session's first capture attempt. Do not remove either;
   without them the client reconnect loop spins on a sleeping display. If no
   display becomes available at all, the helper gives up after five seconds and
   the session ends.
10. The native Vulkan Video decoder does not implement the SPS conformance
    window; the client falls back to FFmpeg when `SpsInfo::display_*() !=
    coded size`. Do not remove that check without cropping the DPB views.
11. macOS and Windows clients cannot inhibit OS shortcuts such as Cmd+Tab and
    Alt+Tab; only the Linux client installs the Wayland shortcuts inhibitor.
    Do not claim otherwise. Fullscreen and pointer capture still work.
12. The macOS server ignores `MODS`/`KEYMAP` and derives modifiers from the
    `KEY` stream; keyboard layouts follow its physical-key mapping. Do not
    remove `MODS` from the client protocol framing.
13. The macOS/Windows clipboard helpers poll their native clipboard (no change
    notification carries data) and suppress echoes by recording the clipboard
    change count after their own writes; keep that handshake when editing
    `lgx-pb.swift` or `lgx-pb-win.c`. The Linux client stays event-driven with
    `wl-clipboard-rs`.
14. The SDL3 audio subsystem is main-thread bound; open the playback stream on
    the main thread and keep only the network reader on a worker thread. Keep
    the ring/prebuffer policy shared with PipeWire in
    `PlaybackState::fill_output`.
15. Windows helper binaries must not flash consoles: console helpers spawned by
    the client use `CREATE_NO_WINDOW` (`platform::hide_console`), and dialog
    helpers are built with `-municode -mwindows`. Keep the helper names in sync
    with `reconnect_ui.rs`, `resize_ui.rs` and `clip.rs`.
