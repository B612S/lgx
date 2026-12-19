//! HEVC access units over QUIC datagrams.
//!
//! Video travels as unreliable QUIC application datagrams on the control
//! connection. QUIC already encrypts and authenticates them, so unlike the
//! removed raw-UDP path there is no per-datagram AES-GCM layer, no session key
//! and no NACK repair. A lost fragment drops that access unit; the client
//! detects the gap and asks for a keyframe over the QUIC control stream.
//!
//! Datagram layout (little endian):
//!
//! ```text
//! 0   4  magic "LGXQ"
//! 4   1  version
//! 5   1  flags (bit 0: access unit is a keyframe)
//! 6   4  frame id, increments per access unit
//! 10  2  fragment index
//! 12  2  fragment count
//! 14  6  capture timestamp (microseconds, 48-bit)
//! 20  n  access-unit fragment
//! ```

/// The header magic intentionally differs from the removed raw-UDP "LGXU".
pub const MAGIC: [u8; 4] = *b"LGXQ";
pub const VERSION: u8 = 1;
pub const HEADER_LEN: usize = 20;
pub const FLAG_KEYFRAME: u8 = 1;

/// Preferred payload per datagram. QUIC may advertise a smaller datagram
/// limit; the sender uses the smaller of this and the connection's limit.
pub const MAX_PAYLOAD: usize = 1200;
/// Bound a single access unit and fragment count, so a buggy or hostile peer
/// cannot make the reassembler allocate without bound.
pub const MAX_FRAGMENTS: usize = 4096;
pub const MAX_ACCESS_UNIT: usize = MAX_FRAGMENTS * MAX_PAYLOAD;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub flags: u8,
    pub frame_id: u32,
    pub frag_idx: u16,
    pub frag_count: u16,
    pub ts_us: u64,
}

impl Header {
    pub fn is_keyframe(&self) -> bool {
        self.flags & FLAG_KEYFRAME != 0
    }

    pub fn encode(&self) -> [u8; HEADER_LEN] {
        let mut out = [0u8; HEADER_LEN];
        out[0..4].copy_from_slice(&MAGIC);
        out[4] = VERSION;
        out[5] = self.flags;
        out[6..10].copy_from_slice(&self.frame_id.to_le_bytes());
        out[10..12].copy_from_slice(&self.frag_idx.to_le_bytes());
        out[12..14].copy_from_slice(&self.frag_count.to_le_bytes());
        out[14..20].copy_from_slice(&(self.ts_us & 0x0000_ffff_ffff_ffff).to_le_bytes()[..6]);
        out
    }

    /// Parse a datagram header; `None` for anything that is not ours or is
    /// inconsistent.
    pub fn decode(buf: &[u8]) -> Option<Header> {
        if buf.len() < HEADER_LEN || buf[0..4] != MAGIC || buf[4] != VERSION {
            return None;
        }
        let frame_id = u32::from_le_bytes(buf[6..10].try_into().ok()?);
        let frag_idx = u16::from_le_bytes(buf[10..12].try_into().ok()?);
        let frag_count = u16::from_le_bytes(buf[12..14].try_into().ok()?);
        if frag_count == 0 || frag_count as usize > MAX_FRAGMENTS || frag_idx >= frag_count {
            return None;
        }
        let mut ts = [0u8; 8];
        ts[..6].copy_from_slice(&buf[14..20]);
        Some(Header {
            flags: buf[5],
            frame_id,
            frag_idx,
            frag_count,
            ts_us: u64::from_le_bytes(ts),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_roundtrip() {
        let header = Header {
            flags: FLAG_KEYFRAME,
            frame_id: u32::MAX,
            frag_idx: 4095,
            frag_count: 4096,
            ts_us: u64::MAX,
        };
        let encoded = header.encode();
        let mut expected = header;
        expected.ts_us &= 0x0000_ffff_ffff_ffff;
        assert_eq!(Header::decode(&encoded).unwrap(), expected);
        assert!(Header::decode(&encoded).unwrap().is_keyframe());
    }

    #[test]
    fn rejects_foreign_and_impossible_headers() {
        let header = Header { flags: 0, frame_id: 1, frag_idx: 0, frag_count: 1, ts_us: 0 };
        let mut bad = header.encode();
        bad[0] = b'X';
        assert!(Header::decode(&bad).is_none());

        let mut bad = header.encode();
        bad[4] = VERSION + 1;
        assert!(Header::decode(&bad).is_none());

        let mut bad = header.encode();
        bad[12..14].copy_from_slice(&0u16.to_le_bytes());
        assert!(Header::decode(&bad).is_none());

        let mut bad = header.encode();
        bad[10..12].copy_from_slice(&1u16.to_le_bytes());
        assert!(Header::decode(&bad).is_none());
    }
}
