# TODO

Open work after the switch to a macOS-only server, a Linux/macOS/Windows
client and QUIC-only transport. The Linux server (wlroots/portal capture,
VAAPI/NVENC helpers, uinput and the per-client registry) was removed; do not
resurrect it.

Legend: `[ ]` open, `[~]` in progress, `[x]` done. A `Done when` line is the
acceptance check for that item.

## Client platforms

- [ ] **macOS client on real hardware.** The code builds and type-checks on
      Linux (the Windows target is checked too), but the macOS-specific pieces
      have not been compiled with a real Apple SDK or run: SDL3 Vulkan surface
      on MoltenVK, VideoToolbox decode through `dec_shim.c`, the `lgx-pb`
      clipboard helper, `fontdue` OSD rendering and the AppKit dialogs.
      *Done when:* `scripts/build-macos-client.sh` produces a signed app that
      connects to `lgx-server-macos`, decodes VideoToolbox frames and survives
      a reconnect, clipboard round-trip and resize prompt.
- [ ] **Windows client on real hardware.** `cargo check --target
      x86_64-pc-windows-gnu` passes and the three Win32 helpers cross-compile,
      but SDL3/FFmpeg for Windows are not available in this tree's test
      environment, and D3D11VA/CUDA decode plus the `lgx-pb.exe` clipboard
      helper and `lgx-resize.exe`/`lgx-reconnect.exe` dialogs have not run.
      *Done when:* `scripts/build-windows-client.sh` builds on MSYS2, the zip
      connects to `lgx-server-macos`, D3D11VA/CUDA frames render, and the
      helpers behave like their Linux/macOS counterparts.
- [ ] **Windows video zero-copy.** Decoded frames are read back to CPU NV12 on
      Windows and macOS. A shared-handle/ExternalMemoryWin32 path (D3D11VA or
      native Vulkan Video) would avoid the copy. *Done when:* the Windows
      renderer imports a decoder surface without a CPU copy and the CPU path
      remains the fallback.
- [ ] **Add platform CI.** `.github/workflows/ci.yml` only runs the Linux
      client check. Add Windows (MSYS2/mingw) and macOS jobs for the client and
      helpers, and a macOS job for the server. *Done when:* a pull request shows
      all three client builds and the Linux test suite green.

## Protocol and input gaps

- [ ] **Keyboard layouts.** The macOS server ignores `MODS`/`KEYMAP` and maps
      physical evdev codes; the Linux client's xkb layout therefore does not
      reach the server. Define what the server should accept (guest layout or
      translated keys) before changing the client. *Done when:* a non-US layout
      on any client produces the expected text in a guest editor and modifier
      state stays consistent.
- [ ] **Gamepads on macOS.** The client sends `GAMEPAD` snapshots but
      `lgx-server-macos` ignores them. Implement CGEvent/IOHID virtual gamepad
      injection or hide the option when the server does not support it.
      *Done when:* an SDL gamepad on a client controls a guest gamepad.
- [ ] **QUIC video on a lossy LAN.** Video is now fragmented QUIC datagrams
      with no NACK; a lost fragment drops the access unit and the client
      recovers through an IDR request. Measure loss recovery, the 15 ms
      reassembly window and keyframe rates on a lossy link, and tune them if
      needed. *Done when:* packet loss produces a documented, measured recovery
      path with no TCP fallback.
- [ ] **Shortcut inhibition outside Linux.** macOS and Windows clients cannot
      suppress Cmd+Tab/Alt+Tab. Investigate a supported mechanism (or document
      the limitation prominently) without breaking normal application
      switching. *Done when:* the limitation is either fixed or clearly stated
      in the UI/docs.

## Cleanups

- [ ] **Native dialogs for the Linux client.** Linux still uses the Qt
      reconnect/resize helpers; macOS and Windows now have native helpers.
      Consider matching native helpers or keeping Qt as the tested path.
      *Done when:* the Linux client no longer needs Qt at runtime, or the
      dependency is documented as intentional.
- [ ] **macOS client Vulkan runtime.** The app bundles SDL3/FFmpeg dylibs but
      MoltenVK and the Vulkan loader remain system dependencies. Decide whether
      to bundle them plus an ICD and set the loader environment from the app.
      *Done when:* the app launches on a clean Mac with only the bundled files.
- [ ] **Extend helper tests.** Add unit tests for the clipboard helper framing
      (framing can be exercised through a small parser) and for the non-Linux
      modifier state machine; a real NSPasteboard/Win32 clipboard test needs the
      corresponding platform.
