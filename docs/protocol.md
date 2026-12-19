# lgx protocol

QUIC is the only transport. Each client establishes one QUIC connection on the
video/control port (5902 by default) for control and video, and a second QUIC
connection on the audio port (5903) for audio. Pairing uses a temporary QUIC
connection on the pair port (5904).

Every connection carries a bidirectional QUIC stream with the authenticated
`LGX1` record layer. On the control connection, HEVC access units are sent as
unreliable QUIC application datagrams; they are not messages on the control
stream. There is no TCP transport and no raw-UDP fallback.

QUIC TLS uses an ephemeral self-signed server certificate that the client does
not pin. Identity and message authentication come from the token (or the
one-time pairing code) as the PSK of the existing X25519/AES-256-GCM handshake
on the stream. QUIC TLS provides confidentiality and the stream/datagram
transport.

The only server in this tree is `lgx-server-macos`; the protocol itself is
platform-neutral and the Linux/macOS/Windows clients speak the same messages.

## Message (12 bytes)

| offset | size | field | meaning |
|---|---|---|---|
| 0 | 1 | `type` | message type |
| 1 | 1 | `flags` | message-specific |
| 2 | 2 | `code` | evdev code / codec / modifier bits / refresh rate |
| 4 | 4 | `a` | first argument or payload length |
| 8 | 4 | `b` | second argument |

For `AUTH`, `KEYMAP`, `CLIP_SET`, `CLIP_SET_HTML`, `CLIP_DATA`,
`CLIP_DATA_HTML`, `FILE_BEGIN`, `FILE_DATA`, `GAMEPAD`, `CURSOR_IMAGE` and
`PONG` the payload follows the header and its length is in `a`. Messages are
carried inside the secure record layer on the QUIC stream.

## Types

| type | name | fields | payload |
|---|---|---|---|
| 1 | AUTH | `a` = token length | token |
| 2 | HELLO | `code` = codec (1 = HEVC), `a` = width, `b` = height | — |
| 4 | KEY | `code` = evdev, `a` = 0/1 | — |
| 5 | BTN | `code` = evdev, `a` = 0/1 | — |
| 6 | MOTION | `a` = x, `b` = y (0..65535) | — |
| 7 | WHEEL | `code` = axis, `a` = steps | — |
| 8 | MODS | `a` = depressed, `b` = latched, `code` = locked, `flags` = group | — |
| 9 | KEYMAP | `a` = length | xkb keymap (Linux clients) |
| 10 | CLIP_SET | `a` = length | UTF-8 text |
| 12 | CLIP_DATA | `a` = length | UTF-8 text |
| 13 | CURSOR | `code` = 1 overlay the guest pointer, 0 draw locally | — |
| 14 | PING | — | — |
| 15 | FILE_BEGIN | `a` = length | u32 LE name length, UTF-8 name, u64 LE size |
| 16 | FILE_DATA | `a` = length | file bytes |
| 17 | FILE_END | — | — |
| 18 | GAMEPAD | `a` = 24 | one gamepad snapshot |
| 20 | CLIP_SET_HTML | `a` = length | rich text |
| 21 | CLIP_DATA_HTML | `a` = length | rich text |
| 22 | CURSOR_LOCAL | `a` = 1 when the server does not composite the pointer | — |
| 23 | IDR | — | client asks for an immediate keyframe |
| 24 | CURSOR_IMAGE | `a` = length | u32 LE width, height, i32 LE hotspot_x/y, then RGBA8 pixels |
| 25 | CURSOR_SHAPE | — | client asks for cursor shapes |
| 26 | AUDIO_SYNC | — | client audio port opts into timestamped `LGXA` records |
| 27 | CURSOR_HIDDEN | — | the guest cursor is hidden; hide the local pointer |
| 28 | RESIZE | `code` = refresh Hz, `a` = width, `b` = height | — |
| 30 | VIDEO_READY | — | client decoder is open; start QUIC video datagrams |
| 31 | PONG | `a` = 8 | server monotonic microseconds (u64 LE) |
| 33 | AUDIO_FLAC | — | client audio port opts into `LGXF` FLAC records |

Types 3 (`VIDEO` over the stream), 29 (`VIDEO_UDP`) and 32 (`NACK`) were
removed with the TCP and raw-UDP video transports.

`CURSOR_IMAGE` is used by servers that ask the client to draw the pointer
locally (`CURSOR_LOCAL`). The payload is top-down, straight-alpha RGBA: the
client installs it as its local cursor, so a resize/move/wait cursor is visible
without compositing the pointer into the video. A client opts in with
`CURSOR_SHAPE`; the server replies with the current shape and then sends a new
`CURSOR_IMAGE` whenever it changes.

`FILE_BEGIN` payload: u32 LE name length, UTF-8 name, u64 LE size. File
transfers are one regular file at a time with a 16 MiB limit; names are
reduced to their final path component and the receiver rejects a transfer
whose size does not match the declared length.

## Handshake

1. The client opens a QUIC connection to the server's video/control port, then
   opens its bidirectional stream. QUIC TLS uses the server's ephemeral
   self-signed certificate; it is not pinned.
2. Over that stream the client sends its public client ID as a raw u32 LE
   length + ASCII bytes (1..128 bytes), then performs the `LGX1` handshake.
   The token is the PSK; the handshake is ephemeral X25519, two random 32-byte
   nonces and HKDF-SHA256 keyed by that token. Each direction then uses
   AES-256-GCM with its own nonce counter.
3. Client sends `AUTH` with the token (the PSK) and `KEYMAP` (the keymap may be
   empty on non-Linux clients).
4. Server verifies the token and sends `HELLO` (codec, width, height).
5. Client may send `CURSOR_SHAPE` and `CURSOR`. Once its decoder is open it
   sends `VIDEO_READY`.
6. The server then sends HEVC access units as QUIC datagrams (see below). A
   newly registered client receives only access units containing an HEVC IDR
   (NAL 19/20) until the first one has been sent.

The macOS server uses one configured token, not a per-client registry. An
unknown token fails the handshake.

## Video

Video is sent as unreliable QUIC application datagrams on the control
connection. There is no `VIDEO` stream message and no fallback transport.

Each access unit is fragmented into one or more datagrams. The sender chooses
the fragment payload from the connection's QUIC datagram limit and caps it at
1200 bytes. Header layout (little endian):

```text
0   4  magic "LGXQ"
4   1  version (1)
5   1  flags (bit 0: access unit is a keyframe)
6   4  frame id, increments per access unit
10  2  fragment index
12  2  fragment count
14  6  capture timestamp (microseconds, 48-bit)
20  n  access-unit fragment
```

QUIC encrypts and authenticates application datagrams; there is no additional
AES-GCM layer, session key or NACK. QUIC datagrams may be lost or reordered.
The client reassembles fragments, emits complete access units in frame order,
and drops a frame whose fragments are missing. A gap or an incomplete frame
makes the client request an IDR over the control stream and wait for the next
complete keyframe; the server sends keyframes (rather than P-frames) until the
new reference chain is established. This replaces NACK repair.

The 48-bit capture timestamp in the datagram header is the server monotonic
clock in microseconds; zero means the server does not timestamp video. The
clock is `mach_absolute_time` on macOS, and `PONG` carries the same clock so
the client can measure capture-to-present latency.

The macOS server captures with ScreenCaptureKit and encodes with VideoToolbox
HEVC; the capture is change-driven, so an idle desktop produces no frames.
Some encoders return several access units for one submitted frame; each is
sent as its own access unit. The first access unit after `VIDEO_READY` and
after a resync is an IDR.

## Clipboard

Rich text and one regular file are synchronized; directories and multi-file
offers are not.

- Plain text uses `CLIP_SET`/`CLIP_DATA` with UTF-8 bytes.
- Rich text uses `CLIP_SET_HTML`/`CLIP_DATA_HTML`. The payload is
  `u32 html_len` (LE), HTML bytes, then plain text. The receiver installs both
  `text/html` and plain text so formatting survives in rich editors and
  terminals still get plain text.
- A file uses `FILE_BEGIN`, one or more `FILE_DATA` chunks and `FILE_END`.

The Linux client uses `wl-clipboard-rs` (event-driven watcher and `copy_multi`
with plain text first). macOS uses the `lgx-pb` NSPasteboard helper and Windows
uses `lgx-pb.exe`; both helpers use the same framing as the macOS server's
helper: a big-endian u32 length, a one-byte kind (1 text, 2 rich, 3 file,
4 publish-now) and the payload. The helpers suppress echoes by recording the
clipboard change count after their own writes. `last_remote`/`last_sent`
signatures on both ends prevent echo loops. There are no clipboard hotkeys or
automatic pastes.

## Pairing

`lgx-server-macos --pair` opens a temporary QUIC listener on the configured
pair port and prints a 32-hex one-time code. The client connects with a QUIC
connection and opens its bidirectional stream; it runs the same `LGX1`
handshake, using the code instead of the long-term token as the PSK. After the
handshake the server sends `id`, `token`, `video_port` and `audio_port` as
lines of one secure record; the client stores them mode 0600 and answers
`ok`. The pairing listener accepts one client, expires after three minutes and
stops after five failed attempts.

The server has one long-term token in `~/.config/lgx/macos.conf`. `--rotate`
replaces it. There is no per-client registry, `--list` or `--revoke`.

## Audio

A separate QUIC connection on the audio port. The client opens its
bidirectional stream, sends its public client ID and runs the `LGX1`
handshake with the same token. It then sends the token again as a secure
record; the server verifies it. The client sends `AUDIO_SYNC` to opt into
timestamped records and optionally `AUDIO_FLAC` to opt into lossless FLAC.

- `LGXA` + u64 LE timestamp (µs) + u32 LE length + s16le 48 kHz stereo PCM.
- `LGXF` + u64 LE timestamp (µs) + u32 LE length + one self-contained FLAC
  frame.

A server that predates the opt-in messages keeps sending raw PCM; the client
accepts that too and plays it without A/V sync. Each connection is
authenticated with the same token as the video connection.
