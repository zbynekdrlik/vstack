//! vstack#38: the resend request, receiver -> sender, on a link whose receiver holds a frame for
//! a fixed reserve before decoding (owner 30.11.2026: a link with an approved latency reserve
//! resends a lost datagram instead of concealing it).
//!
//! # The datagram
//!
//! ```text
//! 0      'N' (0x4E)
//! 1      version (1)
//! 2      camera id
//! 3      entries n (1..=MAX_ENTRIES)
//! 4..12  frame timecode, 100 ns, little endian
//! then n x 10 bytes:
//!   0    slice index
//!   1    flags: bit 0 = the whole slice (its length is unknown to the receiver)
//!   2..10 datagram bitmask of the slice, little endian (bit k = the datagram at offset
//!        k x SEGMENT_DATA_LEN); 0 with the whole-slice flag
//! ```
//!
//! An old sender cannot decode it as a report and drops it, as it drops every other datagram it
//! does not know (`JxsSocket::take_report`).

/// The request's magic byte (`'N'`), never a slice's `0x4A`, a report's `0x52` or FEC's `0x46`.
pub const RESEND_MAGIC: u8 = 0x4E;
/// The request's layout version.
pub const RESEND_VERSION: u8 = 1;
/// Slices one request names at most (a 1080p frame has 69).
pub const MAX_ENTRIES: usize = 64;
const HEAD: usize = 12;
const ENTRY: usize = 10;
/// The longest request in bytes.
pub const MAX_RESEND_LEN: usize = HEAD + MAX_ENTRIES * ENTRY;

/// What one request asks for in one slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Want {
    pub slice_index: u8,
    /// The whole slice: none of it arrived, so its datagram count is unknown.
    pub whole: bool,
    /// The datagrams wanted (bit k = offset k x SEGMENT_DATA_LEN); 0 when `whole`.
    pub mask: u64,
}

/// One resend request: the slices of one frame of one camera.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResendRequest {
    pub camera_id: u8,
    pub timecode_100ns: u64,
    pub wants: Vec<Want>,
}

/// Why a datagram is no request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResendError {
    NotARequest,
    Version,
    Length,
}

impl ResendRequest {
    /// The request's bytes into `out` (cleared first). `wants` past [`MAX_ENTRIES`] are left out:
    /// the caller sends the rest in another request.
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.clear();
        let n = self.wants.len().min(MAX_ENTRIES);
        out.extend_from_slice(&[RESEND_MAGIC, RESEND_VERSION, self.camera_id, n as u8]);
        out.extend_from_slice(&self.timecode_100ns.to_le_bytes());
        for w in &self.wants[..n] {
            out.push(w.slice_index);
            out.push(u8::from(w.whole));
            out.extend_from_slice(&(if w.whole { 0 } else { w.mask }).to_le_bytes());
        }
    }

    pub fn decode(b: &[u8]) -> Result<Self, ResendError> {
        if b.first() != Some(&RESEND_MAGIC) {
            return Err(ResendError::NotARequest);
        }
        if b.len() < HEAD {
            return Err(ResendError::Length);
        }
        if b[1] != RESEND_VERSION {
            return Err(ResendError::Version);
        }
        let n = b[3] as usize;
        if n == 0 || n > MAX_ENTRIES || b.len() != HEAD + n * ENTRY {
            return Err(ResendError::Length);
        }
        let timecode_100ns = u64::from_le_bytes(b[4..12].try_into().expect("8 bytes"));
        let wants = b[HEAD..]
            .as_chunks::<ENTRY>()
            .0
            .iter()
            .map(|e| Want {
                slice_index: e[0],
                whole: e[1] & 1 != 0,
                mask: u64::from_le_bytes(e[2..10].try_into().expect("8 bytes")),
            })
            .collect();
        Ok(Self {
            camera_id: b[2],
            timecode_100ns,
            wants,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(n: usize) -> ResendRequest {
        ResendRequest {
            camera_id: 3,
            timecode_100ns: 17_618_456_123_456_789,
            wants: (0..n)
                .map(|i| Want {
                    slice_index: i as u8,
                    whole: i % 3 == 2,
                    mask: if i % 3 == 2 {
                        0
                    } else {
                        0x8000_0000_0000_0001 | i as u64
                    },
                })
                .collect(),
        }
    }

    #[test]
    fn a_request_round_trips_and_is_no_other_datagram() {
        let mut b = Vec::new();
        for n in [1, 5, MAX_ENTRIES] {
            let r = req(n);
            r.encode(&mut b);
            assert_eq!(b.len(), 12 + 10 * n);
            assert_eq!(ResendRequest::decode(&b), Ok(r));
        }
        assert_eq!(b.len(), MAX_RESEND_LEN);
        assert_eq!(&b[..4], &[0x4E, 1, 3, 64]);
        assert_eq!(&b[4..12], &17_618_456_123_456_789u64.to_le_bytes());
        // the receiver's other datagrams are no request
        for magic in [
            super::super::MAGIC,
            super::super::report::REPORT_MAGIC,
            0x46,
        ] {
            assert_ne!(magic, RESEND_MAGIC);
        }
        // and a request is no report: an old sender drops it
        assert!(super::super::ReceiverReport::decode(&b).is_err());
    }

    #[test]
    fn past_max_entries_the_rest_is_left_for_another_request() {
        let r = req(MAX_ENTRIES + 5);
        let mut b = Vec::new();
        r.encode(&mut b);
        let d = ResendRequest::decode(&b).expect("decodes");
        assert_eq!(d.wants.len(), MAX_ENTRIES);
        assert_eq!(d.wants[..], r.wants[..MAX_ENTRIES]);
    }

    #[test]
    fn a_whole_slice_sends_no_mask() {
        let r = ResendRequest {
            camera_id: 1,
            timecode_100ns: 9,
            wants: vec![Want {
                slice_index: 7,
                whole: true,
                mask: 0xFF,
            }],
        };
        let mut b = Vec::new();
        r.encode(&mut b);
        let d = ResendRequest::decode(&b).unwrap();
        assert_eq!(
            d.wants,
            vec![Want {
                slice_index: 7,
                whole: true,
                mask: 0
            }]
        );
    }

    #[test]
    fn a_broken_request_is_refused() {
        let mut b = Vec::new();
        req(2).encode(&mut b);
        assert_eq!(
            ResendRequest::decode(&b[..11]),
            Err(ResendError::Length),
            "short"
        );
        assert_eq!(
            ResendRequest::decode(&b[..b.len() - 1]),
            Err(ResendError::Length),
            "a cut entry"
        );
        let mut v = b.clone();
        v[1] = 2;
        assert_eq!(ResendRequest::decode(&v), Err(ResendError::Version));
        let mut z = b.clone();
        z[3] = 0;
        z.truncate(12);
        assert_eq!(
            ResendRequest::decode(&z),
            Err(ResendError::Length),
            "no entry"
        );
        let mut m = b.clone();
        m[3] = 65;
        assert_eq!(
            ResendRequest::decode(&m),
            Err(ResendError::Length),
            "too many"
        );
        let mut x = b.clone();
        x[0] = 0x52;
        assert_eq!(ResendRequest::decode(&x), Err(ResendError::NotARequest));
        assert_eq!(ResendRequest::decode(&[]), Err(ResendError::NotARequest));
        // shorter than the head: refused, never read past its end
        for n in 1..12 {
            assert_eq!(
                ResendRequest::decode(&b[..n]),
                Err(ResendError::Length),
                "{n} bytes"
            );
        }
    }
}
