//! vstack#58: the link's datagram size (camera-box#1543: fewer, bigger datagrams cut the packet
//! rate a receiver NIC takes in its rx bursts).
//!
//! Two sizes exist: [`DatagramSize::DEFAULT`] (1472, a 1500-byte MTU, today's wire) and
//! [`DatagramSize::JUMBO`] (8972, a 9000-byte MTU on every hop). The sender runs jumbo only after a
//! probe of the path passed (`super::jumbo`) and may drop back to 1472 at any frame boundary, so the
//! RECEIVER has no setting: it reads each datagram's size from the datagram ([`DatagramSize::grid_of`]).
//! With only these two sizes the grids never collide: an offset above 0 cannot be a multiple of
//! both 1456 and 8956 below 65536 (their lcm is 3 259 984), and at offset 0 a whole slice of at most
//! 1456 bytes is the same bytes on both. No header field changes, so the 1472 wire stays
//! byte-identical.
//!
//! **Dante shares the links** (owner 8.12.2026): one back-to-back send never carries more wire
//! bytes on jumbo than it does today ([`LINE_RATE_BURST_WIRE`], [`PACED_BURST_WIRE`]), so a Dante
//! packet queued behind a JPEG XS burst never waits behind more bytes than before.

use super::pace::WIRE_OVERHEAD_BYTES;
use super::{DATAGRAM_LEN, GSO_SEGMENTS_PER_SEND, HEADER_LEN, MAX_SLICE_LEN};

/// The jumbo datagram: a 9000-byte MTU minus 20 (IPv4) and 8 (UDP).
pub const DATAGRAM_MAX_LEN: usize = 8972;
/// The largest UDP payload one GSO send carries (65535 - 20 - 8).
pub const GSO_MAX_BYTES: usize = 65_507;
/// The sender's permission to try jumbo (`CAMERA_BOX_JXS_DATAGRAM`): unset or 1472 = 1472 only,
/// 8972 = may run 8972 once the probe passes.
pub const DATAGRAM_ENV: &str = "CAMERA_BOX_JXS_DATAGRAM";
/// Today's line-rate send: 40 datagrams of 1472, on the wire (61 520 bytes). No send is bigger.
pub const LINE_RATE_BURST_WIRE: u64 =
    GSO_SEGMENTS_PER_SEND as u64 * (DATAGRAM_LEN as u64 + WIRE_OVERHEAD_BYTES);
/// Today's paced send: 16 datagrams of 1472, on the wire (24 608 bytes). No paced send is bigger.
pub const PACED_BURST_WIRE: u64 =
    super::pace::PACE_BURST_SEGMENTS as u64 * (DATAGRAM_LEN as u64 + WIRE_OVERHEAD_BYTES);

/// Today's resend send: 4 datagrams of 1472, on the wire (6 152 bytes; vstack#38).
const RESEND_BURST_WIRE: u64 = 4 * (DATAGRAM_LEN as u64 + WIRE_OVERHEAD_BYTES);

// A slice's datagrams fit the assembler's 64-bit mask on either size.
const _: () = assert!(MAX_SLICE_LEN.div_ceil(DATAGRAM_LEN - HEADER_LEN) <= 64);
const _: () = assert!(GSO_SEGMENTS_PER_SEND * DATAGRAM_LEN <= GSO_MAX_BYTES);
// the wire budget, not the GSO payload, bounds a send of either size
const _: () =
    assert!(DatagramSize::DEFAULT.gso_segments() * DatagramSize::DEFAULT.bytes() <= GSO_MAX_BYTES);
const _: () =
    assert!(DatagramSize::JUMBO.gso_segments() * DatagramSize::JUMBO.bytes() <= GSO_MAX_BYTES);

/// A link's datagram size (the UDP payload, header included): 1472 or 8972.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DatagramSize(u16);

/// A datagram size other than 1472 or 8972.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadDatagramSize(pub usize);

impl std::fmt::Display for BadDatagramSize {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "datagram size {} is neither {DATAGRAM_LEN} nor {DATAGRAM_MAX_LEN} bytes",
            self.0
        )
    }
}

impl std::error::Error for BadDatagramSize {}

impl Default for DatagramSize {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl std::fmt::Display for DatagramSize {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl DatagramSize {
    /// Today's size: a 1500-byte MTU.
    pub const DEFAULT: Self = Self(DATAGRAM_LEN as u16);
    /// A 9000-byte (jumbo) MTU.
    pub const JUMBO: Self = Self(DATAGRAM_MAX_LEN as u16);
    /// Both, in the order [`Self::grid_of`] tries them.
    pub const ALL: [Self; 2] = [Self::DEFAULT, Self::JUMBO];

    /// `len` bytes per datagram; `Err` for anything but 1472 and 8972 (never rounded: a size the
    /// receiver cannot read would lose every frame).
    pub fn new(len: usize) -> Result<Self, BadDatagramSize> {
        Self::ALL
            .into_iter()
            .find(|s| s.bytes() == len)
            .ok_or(BadDatagramSize(len))
    }

    /// A C ABI setting (`cbjxs_send_config.datagram_len`): 0 = the default, else [`Self::new`].
    pub fn from_abi(len: u32) -> Result<Self, BadDatagramSize> {
        match len {
            0 => Ok(Self::DEFAULT),
            n => Self::new(n as usize),
        }
    }

    /// Whether this is the jumbo size.
    pub const fn is_jumbo(self) -> bool {
        self.0 as usize == DATAGRAM_MAX_LEN
    }

    /// The datagram's bytes (header + codestream).
    pub const fn bytes(self) -> usize {
        self.0 as usize
    }

    /// Codestream bytes per full datagram.
    pub const fn segment_data(self) -> usize {
        self.0 as usize - HEADER_LEN
    }

    /// One datagram's wire bytes (payload + `pace::WIRE_OVERHEAD_BYTES`).
    pub const fn wire(self) -> u64 {
        self.0 as u64 + WIRE_OVERHEAD_BYTES
    }

    /// Datagrams in one line-rate GSO send: as many as fit today's [`LINE_RATE_BURST_WIRE`] (40 at
    /// 1472, 6 at 8972; both inside the GSO payload, asserted below).
    pub const fn gso_segments(self) -> usize {
        (LINE_RATE_BURST_WIRE / self.wire()) as usize
    }

    /// Datagrams in one paced send: as many as fit today's [`PACED_BURST_WIRE`] (16 at 1472, 2 at
    /// 8972).
    pub const fn paced_segments(self) -> usize {
        (PACED_BURST_WIRE / self.wire()) as usize
    }

    /// Datagrams in one resend send (vstack#38): as many as fit today's 4 x 1472 on the wire, at
    /// least one (4 at 1472, 1 at 8972: one jumbo datagram is still under a paced send's bytes).
    pub const fn resend_segments(self) -> usize {
        let n = (RESEND_BURST_WIRE / self.wire()) as usize;
        if n == 0 {
            1
        } else {
            n
        }
    }

    /// Datagrams per send: [`Self::paced_segments`] while pacing, else [`Self::gso_segments`].
    pub const fn segments_per_send(self, pacing: bool) -> usize {
        if pacing {
            self.paced_segments()
        } else {
            self.gso_segments()
        }
    }

    /// Datagrams of a slice of `slice_len` bytes (an empty slice is one header-only datagram).
    pub const fn datagrams_of(self, slice_len: usize) -> usize {
        let n = slice_len.div_ceil(self.segment_data());
        if n == 0 {
            1
        } else {
            n
        }
    }

    /// The wire bytes of one send of `payload_len` bytes of consecutive datagrams of this size
    /// (every one full but the last).
    pub fn wire_bytes(self, payload_len: usize) -> u64 {
        payload_len as u64 + payload_len.div_ceil(self.bytes()) as u64 * WIRE_OVERHEAD_BYTES
    }

    /// The byte ranges of one buffer of datagrams of this size for successive sends of at most
    /// `segments` datagrams; each range starts on a datagram boundary, so the kernel's GSO cut
    /// lines up with the headers.
    pub fn send_ranges(
        self,
        buf_len: usize,
        segments: usize,
    ) -> impl Iterator<Item = std::ops::Range<usize>> {
        let step = segments.max(1) * self.bytes();
        (0..buf_len)
            .step_by(step)
            .map(move |start| start..(start + step).min(buf_len))
    }

    /// The size a datagram was cut on, read from the datagram itself (module doc): the first size
    /// on whose grid `offset` sits and whose segment `payload_len` fills (a slice's last datagram:
    /// the rest of the slice). `None` = on neither (malformed). An empty slice is one header-only
    /// datagram on the default grid. The same rule reads a FEC parity's grid from its longest
    /// payload.
    pub fn grid_of(offset: usize, payload_len: usize, slice_len: usize) -> Option<Self> {
        if slice_len == 0 {
            return (offset == 0 && payload_len == 0).then_some(Self::DEFAULT);
        }
        if offset >= slice_len {
            return None;
        }
        Self::ALL.into_iter().find(|s| {
            let seg = s.segment_data();
            offset.is_multiple_of(seg) && payload_len == seg.min(slice_len - offset)
        })
    }
}

/// Parse [`DATAGRAM_ENV`], the permission to try jumbo: unset, blank or 1472 = 1472 only; 8972 =
/// may try; anything else is an `Err` naming the setting (the caller refuses to run).
pub fn parse_datagram_size(value: Option<&str>) -> Result<DatagramSize, String> {
    let Some(v) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(DatagramSize::DEFAULT);
    };
    let len = v
        .parse::<usize>()
        .map_err(|_| format!("{DATAGRAM_ENV}='{v}' is not a whole number of bytes"))?;
    DatagramSize::new(len).map_err(|e| format!("{DATAGRAM_ENV}='{v}': {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_is_todays_wire() {
        let d = DatagramSize::default();
        assert_eq!(d, DatagramSize::DEFAULT);
        assert!(!d.is_jumbo());
        assert_eq!(d.bytes(), DATAGRAM_LEN);
        assert_eq!(d.segment_data(), super::super::SEGMENT_DATA_LEN);
        assert_eq!(d.wire(), 1538);
        assert_eq!(d.gso_segments(), GSO_SEGMENTS_PER_SEND);
        assert_eq!(d.paced_segments(), super::super::pace::PACE_BURST_SEGMENTS);
        assert_eq!(d.to_string(), "1472");
        assert_eq!((LINE_RATE_BURST_WIRE, PACED_BURST_WIRE), (61_520, 24_608));
    }

    #[test]
    fn a_jumbo_send_never_carries_more_wire_than_todays() {
        let j = DatagramSize::JUMBO;
        assert!(j.is_jumbo());
        assert_eq!((j.bytes(), j.segment_data(), j.wire()), (8972, 8956, 9038));
        // 7 x 8972 fits the GSO payload, but 7 x 9038 = 63266 wire > today's 61520
        assert_eq!(j.gso_segments(), 6);
        assert!(j.gso_segments() as u64 * j.wire() <= LINE_RATE_BURST_WIRE);
        assert!((j.gso_segments() + 1) as u64 * j.wire() > LINE_RATE_BURST_WIRE);
        assert!(j.gso_segments() * j.bytes() <= GSO_MAX_BYTES);
        // 2 x 9038 = 18076 <= 24608 < 3 x 9038
        assert_eq!(j.paced_segments(), 2);
        assert_eq!(j.segments_per_send(true), 2);
        assert_eq!(j.segments_per_send(false), 6);
        assert_eq!(DatagramSize::DEFAULT.segments_per_send(true), 16);
        assert_eq!(DatagramSize::DEFAULT.segments_per_send(false), 40);
        // a resend send: today's 4, one jumbo datagram (still under a paced send's bytes)
        assert_eq!(DatagramSize::DEFAULT.resend_segments(), 4);
        assert_eq!(j.resend_segments(), 1);
        assert!(j.wire() > RESEND_BURST_WIRE && j.wire() <= PACED_BURST_WIRE);
    }

    #[test]
    fn only_the_two_sizes_exist() {
        assert_eq!(DatagramSize::new(1472), Ok(DatagramSize::DEFAULT));
        assert_eq!(DatagramSize::new(8972), Ok(DatagramSize::JUMBO));
        for bad in [0, 1471, 1473, 4000, 8971, 8973, 9000] {
            assert_eq!(DatagramSize::new(bad), Err(BadDatagramSize(bad)));
        }
        assert_eq!(DatagramSize::from_abi(0), Ok(DatagramSize::DEFAULT));
        assert_eq!(DatagramSize::from_abi(1472), Ok(DatagramSize::DEFAULT));
        assert_eq!(DatagramSize::from_abi(8972), Ok(DatagramSize::JUMBO));
        assert_eq!(DatagramSize::from_abi(65535), Err(BadDatagramSize(65535)));
        assert_eq!(
            BadDatagramSize(9000).to_string(),
            "datagram size 9000 is neither 1472 nor 8972 bytes"
        );
    }

    #[test]
    fn the_permission_parses_its_two_values() {
        assert_eq!(parse_datagram_size(None), Ok(DatagramSize::DEFAULT));
        assert_eq!(parse_datagram_size(Some("  ")), Ok(DatagramSize::DEFAULT));
        assert_eq!(parse_datagram_size(Some("8972")), Ok(DatagramSize::JUMBO));
        assert_eq!(
            parse_datagram_size(Some(" 1472 ")),
            Ok(DatagramSize::DEFAULT)
        );
        for bad in ["1471", "8973", "9000", "4000", "0", "-1", "jumbo", "8972.0"] {
            let e = parse_datagram_size(Some(bad)).unwrap_err();
            assert!(e.contains(DATAGRAM_ENV) && e.contains(bad), "{bad}: {e}");
        }
        assert!(parse_datagram_size(Some("9000"))
            .unwrap_err()
            .contains("neither 1472 nor 8972"));
    }

    #[test]
    fn each_datagram_names_its_own_grid() {
        let (d, j) = (DatagramSize::DEFAULT, DatagramSize::JUMBO);
        let grid = DatagramSize::grid_of;
        // a 20000-byte slice on each grid: every datagram says which
        assert_eq!(grid(0, 8956, 20_000), Some(j));
        assert_eq!(grid(8956, 8956, 20_000), Some(j));
        assert_eq!(grid(2 * 8956, 20_000 - 2 * 8956, 20_000), Some(j));
        assert_eq!(grid(0, 1456, 20_000), Some(d));
        assert_eq!(grid(1456, 1456, 20_000), Some(d));
        assert_eq!(grid(13 * 1456, 20_000 - 13 * 1456, 20_000), Some(d));
        // a whole slice in one datagram: up to 1456 the same bytes on both, above only jumbo
        assert_eq!(grid(0, 1456, 1456), Some(d));
        assert_eq!(grid(0, 100, 100), Some(d));
        assert_eq!(grid(0, 1457, 1457), Some(j));
        assert_eq!(grid(0, 8956, 8956), Some(j));
        assert_eq!(grid(0, 8957, 8957), None, "longer than a jumbo segment");
        // the empty slice is one header-only datagram
        assert_eq!(grid(0, 0, 0), Some(d));
        assert_eq!(grid(0, 1, 0), None);
        assert_eq!(grid(1, 0, 0), None);
        // broken: past the slice, truncated, off both grids, wrong last length
        assert_eq!(grid(100, 0, 100), None);
        assert_eq!(grid(200, 10, 100), None);
        assert_eq!(grid(0, 50, 3000), None);
        assert_eq!(grid(100, 1456, 30_000), None);
        assert_eq!(grid(1456, 100, 1557), None, "the rest is 101");
        assert_eq!(grid(8956, 100, 9057), None, "the rest is 101");
        assert_eq!(grid(8956, 101, 9057), Some(j));
        assert_eq!(grid(1456, 101, 1557), Some(d));
    }

    #[test]
    fn datagram_counts_wire_bytes_and_ranges_follow_the_size() {
        let j = DatagramSize::JUMBO;
        assert_eq!(j.datagrams_of(0), 1);
        assert_eq!(j.datagrams_of(1), 1);
        assert_eq!(j.datagrams_of(8956), 1);
        assert_eq!(j.datagrams_of(8957), 2);
        assert_eq!(DatagramSize::DEFAULT.datagrams_of(1457), 2);
        assert_eq!(j.wire_bytes(0), 0);
        assert_eq!(j.wire_bytes(8972), 9038);
        assert_eq!(j.wire_bytes(8973), 8973 + 2 * 66);
        assert_eq!(j.wire_bytes(3 * 8972), 3 * 9038);
        let len = 9 * 8972 + 5;
        let r: Vec<_> = j.send_ranges(len, j.gso_segments()).collect();
        assert_eq!(r, vec![0..6 * 8972, 6 * 8972..len]);
        let r: Vec<_> = j.send_ranges(len, 0).collect();
        assert_eq!(r.len(), 10, "0 segments still sends one datagram at a time");
        assert_eq!(j.send_ranges(0, 7).count(), 0);
    }
}
