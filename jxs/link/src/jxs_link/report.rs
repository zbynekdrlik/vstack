//! Issue 1387: the receiver's back-channel report (layout in the parent module doc, "The receiver
//! report"), and the per-second window that fills it on the receive side.

/// Report magic byte (`'R'`).
pub const REPORT_MAGIC: u8 = 0x52;
/// The report format version a receiver sends (2: the link speed and the congestion / FEC
/// fields after the version-1 bytes).
pub const REPORT_VERSION: u8 = 2;
/// A version-2 report is exactly this long. (Version 2 was 48 bytes for a few unreleased commits of
/// issue 1387; nothing of that was ever deployed, the version byte did not move.)
pub const REPORT_LEN: usize = 56;
/// The version-1 report (32 bytes, no link speed): still read, from a receiver not yet upgraded.
pub const REPORT_V1_LEN: usize = 32;
/// `decode_p99_us` when the window decoded no frame.
pub const NO_DECODE_TIME: u32 = u32::MAX;
/// A version-2 unsigned field that was not measured.
pub const NOT_MEASURED: u32 = u32::MAX;
/// A version-2 signed delay that was not measured.
pub const NOT_MEASURED_I32: i32 = i32::MIN;
/// How often the receiver reports.
pub const REPORT_PERIOD_MS: u64 = 1000;

/// One receiver report: what the receiver saw of ONE camera in the last report period.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReceiverReport {
    pub camera_id: u8,
    /// The highest bpp the receiver takes (0 = no limit).
    pub max_bpp: u32,
    /// Increments by one per report (a sender acts on one report once).
    pub seq: u32,
    /// Frames finished in the period (decoded or concealed).
    pub frames: u32,
    pub lost_slices: u32,
    /// Frames decoded later than the receiver's deadline after their timecode.
    pub late_frames: u32,
    /// p99 of last datagram in -> frame decoded, microseconds ([`NO_DECODE_TIME`] = none).
    pub decode_p99_us: u32,
    /// The newest frame timecode the period covers (0 = no frame).
    pub last_timecode_100ns: u64,
    /// Version 2: the speed of the link the slices arrive on, Mb/s (0 = unknown, and always 0
    /// from a version-1 receiver).
    pub link_mbps: u32,
    /// Version 2: the MEAN of (first datagram arrival - frame timecode) over the period's frames,
    /// microseconds on the two boxes' wall clocks (`None` = no frame). The SENDER subtracts its own
    /// first-send delay of the same frames and keeps the base (`crate::jxs_congestion::PathDelay`).
    pub delay_mean_us: Option<i32>,
    /// Version 2: p90 - p10 of those delays (us). DIAGNOSTIC only: no decision reads it since
    /// review round 2 (the bytes stay, the version-2 layout is frozen).
    pub delay_spread_us: Option<u32>,
    /// Version 2: the p50 first -> last datagram arrival span of a whole frame (`None` = none).
    pub span_p50_us: Option<u32>,
    /// Version 2: datagrams the forward error correction rebuilt in the period.
    pub fec_repaired: u32,
    /// Version 2: this receiver reads the sender's state ([`super::sender_state`], vstack#185). A
    /// receiver older than that sent 0 here, and gets none.
    pub reads_state: bool,
}

/// The flag byte's bit of [`ReceiverReport::reads_state`].
const READS_STATE: u8 = 1;

/// Why a datagram is not a report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportError {
    WrongLength(usize),
    BadMagic,
    BadVersion(u8),
    /// `max_bpp` does not fit the byte.
    BadBpp,
}

fn opt_us(v: Option<u32>) -> u32 {
    v.map_or(NOT_MEASURED, |x| x.min(NOT_MEASURED - 1))
}

impl ReceiverReport {
    /// The version-2 datagram ([`REPORT_LEN`] bytes).
    pub fn encode(&self) -> Result<[u8; REPORT_LEN], ReportError> {
        let max_bpp = u8::try_from(self.max_bpp).map_err(|_| ReportError::BadBpp)?;
        let mut b = [0u8; REPORT_LEN];
        b[0] = REPORT_MAGIC;
        b[1] = REPORT_VERSION;
        b[2] = self.camera_id;
        b[3] = max_bpp;
        b[4..8].copy_from_slice(&self.seq.to_le_bytes());
        b[8..12].copy_from_slice(&self.frames.to_le_bytes());
        b[12..16].copy_from_slice(&self.lost_slices.to_le_bytes());
        b[16..20].copy_from_slice(&self.late_frames.to_le_bytes());
        b[20..24].copy_from_slice(&self.decode_p99_us.to_le_bytes());
        b[24..32].copy_from_slice(&self.last_timecode_100ns.to_le_bytes());
        b[32..36].copy_from_slice(&self.link_mbps.to_le_bytes());
        let delay = self
            .delay_mean_us
            .map_or(NOT_MEASURED_I32, |d| d.max(NOT_MEASURED_I32 + 1));
        b[36..40].copy_from_slice(&delay.to_le_bytes());
        b[40..44].copy_from_slice(&opt_us(self.delay_spread_us).to_le_bytes());
        b[44..48].copy_from_slice(&opt_us(self.span_p50_us).to_le_bytes());
        b[48..52].copy_from_slice(&self.fec_repaired.to_le_bytes());
        b[52] = if self.reads_state { READS_STATE } else { 0 };
        Ok(b)
    }

    /// A version-2 report, or a version-1 one (its version-2 fields unknown / not measured).
    pub fn decode(b: &[u8]) -> Result<Self, ReportError> {
        if b.len() != REPORT_LEN && b.len() != REPORT_V1_LEN {
            return Err(ReportError::WrongLength(b.len()));
        }
        if b[0] != REPORT_MAGIC {
            return Err(ReportError::BadMagic);
        }
        let want = if b.len() == REPORT_LEN { 2 } else { 1 };
        if b[1] != want {
            return Err(ReportError::BadVersion(b[1]));
        }
        let u32_at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        let measured = |v: u32| (v != NOT_MEASURED).then_some(v);
        let mut tc = [0u8; 8];
        tc.copy_from_slice(&b[24..32]);
        let mut r = Self {
            camera_id: b[2],
            max_bpp: b[3] as u32,
            seq: u32_at(4),
            frames: u32_at(8),
            lost_slices: u32_at(12),
            late_frames: u32_at(16),
            decode_p99_us: u32_at(20),
            last_timecode_100ns: u64::from_le_bytes(tc),
            ..Self::default()
        };
        if b.len() == REPORT_LEN {
            r.link_mbps = u32_at(32);
            let d = u32_at(36) as i32;
            r.delay_mean_us = (d != NOT_MEASURED_I32).then_some(d);
            r.delay_spread_us = measured(u32_at(40));
            r.span_p50_us = measured(u32_at(44));
            r.fec_repaired = u32_at(48);
            r.reads_state = b[52] & READS_STATE != 0;
        }
        Ok(r)
    }
}

/// The receive side's report window (one camera): fed per finished frame, drained once per
/// [`REPORT_PERIOD_MS`] into a [`ReceiverReport`].
#[derive(Debug, Default)]
pub struct ReportWindow {
    seq: u32,
    frames: u32,
    lost_slices: u32,
    late_frames: u32,
    last_tc: u64,
    decode_us: Vec<u32>,
    fec_repaired: u32,
}

impl ReportWindow {
    /// One finished frame: its lost slices, its timecode, whether it was decoded later than the
    /// receiver's deadline, and its decode time (`None` = not decoded).
    pub fn note_frame(
        &mut self,
        lost: u32,
        timecode_100ns: u64,
        late: bool,
        decode_us: Option<u32>,
    ) {
        self.frames = self.frames.saturating_add(1);
        self.lost_slices = self.lost_slices.saturating_add(lost);
        self.late_frames = self.late_frames.saturating_add(late as u32);
        self.last_tc = self.last_tc.max(timecode_100ns);
        if let Some(us) = decode_us {
            self.decode_us.push(us);
        }
    }

    /// A datagram the FEC rebuilt in this period (issue 1387 item 3).
    pub fn note_fec_repaired(&mut self) {
        self.fec_repaired = self.fec_repaired.saturating_add(1);
    }

    /// The report for the period just ended, then a fresh period (the sequence number moves on).
    pub fn take(&mut self, camera_id: u8, max_bpp: u32) -> ReceiverReport {
        self.decode_us.sort_unstable();
        let p99 = if self.decode_us.is_empty() {
            NO_DECODE_TIME
        } else {
            let n = self.decode_us.len();
            self.decode_us[(((n as f64) * 0.99).ceil() as usize).clamp(1, n) - 1]
        };
        let r = ReceiverReport {
            camera_id,
            max_bpp,
            seq: self.seq,
            frames: self.frames,
            lost_slices: self.lost_slices,
            late_frames: self.late_frames,
            decode_p99_us: p99,
            last_timecode_100ns: self.last_tc,
            fec_repaired: self.fec_repaired,
            reads_state: true,
            ..ReceiverReport::default()
        };
        self.fec_repaired = 0;
        self.seq = self.seq.wrapping_add(1);
        self.frames = 0;
        self.lost_slices = 0;
        self.late_frames = 0;
        self.last_tc = 0;
        self.decode_us.clear();
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> ReceiverReport {
        ReceiverReport {
            camera_id: 5,
            max_bpp: 8,
            seq: 0x0102_0304,
            frames: 30,
            lost_slices: 2,
            late_frames: 1,
            decode_p99_us: 4_321,
            last_timecode_100ns: 17_617_300_123_456_789,
            link_mbps: 2500,
            delay_mean_us: Some(-1_234),
            delay_spread_us: Some(900),
            span_p50_us: Some(18_000),
            fec_repaired: 7,
            reads_state: true,
        }
    }

    #[test]
    fn a_report_round_trips_byte_exactly_little_endian() {
        let r = sample();
        let b = r.encode().unwrap();
        assert_eq!(b.len(), REPORT_LEN);
        assert_eq!(&b[..8], &[0x52, 2, 5, 8, 0x04, 0x03, 0x02, 0x01]);
        assert_eq!(&b[8..12], &30u32.to_le_bytes());
        assert_eq!(&b[24..32], &17_617_300_123_456_789u64.to_le_bytes());
        assert_eq!(&b[32..36], &2500u32.to_le_bytes());
        assert_eq!(&b[36..40], &(-1_234i32).to_le_bytes());
        assert_eq!(&b[40..44], &900u32.to_le_bytes());
        assert_eq!(&b[44..48], &18_000u32.to_le_bytes());
        assert_eq!(&b[48..52], &7u32.to_le_bytes());
        assert_eq!(&b[52..56], &[1, 0, 0, 0], "the flag, then reserved");
        assert_eq!(ReceiverReport::decode(&b), Ok(r));
        // not measured = u32::MAX on the wire
        let n = ReceiverReport {
            delay_mean_us: None,
            delay_spread_us: None,
            span_p50_us: None,
            ..r
        }
        .encode()
        .unwrap();
        assert_eq!(&n[36..40], &i32::MIN.to_le_bytes());
        assert_eq!(&n[40..48], &[0xFF; 8]);
        let back = ReceiverReport::decode(&n).unwrap();
        assert_eq!((back.delay_mean_us, back.delay_spread_us), (None, None));
    }

    /// vstack#185: a receiver older than the sender's state sent four zeros there and asks for
    /// nothing; bits this version does not know are no question of it.
    #[test]
    fn a_receiver_asks_for_the_senders_state_with_one_bit() {
        let quiet = ReceiverReport {
            reads_state: false,
            ..sample()
        };
        let mut b = quiet.encode().unwrap();
        assert_eq!(&b[52..56], &[0; 4], "as every older receiver sent it");
        assert_eq!(ReceiverReport::decode(&b), Ok(quiet));
        b[52] = 0xFE;
        assert_eq!(ReceiverReport::decode(&b), Ok(quiet));
        b[52] = 0xFF;
        assert_eq!(ReceiverReport::decode(&b), Ok(sample()));
        let taken = ReportWindow::default().take(5, 0);
        assert!(taken.reads_state, "this receiver reads it");
    }

    /// A receiver not yet upgraded sends the 32-byte version 1: still read, its version-2 fields
    /// unknown (no link speed = the sender's safe start). The first 32 bytes of a version 2 are
    /// version 1's bytes with the version byte 2.
    #[test]
    fn a_version_1_report_is_still_read_with_no_link_speed() {
        let r = sample();
        let mut v1 = [0u8; REPORT_V1_LEN];
        v1.copy_from_slice(&r.encode().unwrap()[..REPORT_V1_LEN]);
        v1[1] = 1;
        let got = ReceiverReport::decode(&v1).unwrap();
        assert_eq!(
            got,
            ReceiverReport {
                link_mbps: 0,
                delay_mean_us: None,
                delay_spread_us: None,
                span_p50_us: None,
                fec_repaired: 0,
                reads_state: false,
                ..r
            }
        );
        // the length names the version: a 56-byte version 1 or a 32-byte version 2 is refused
        let mut x = r.encode().unwrap();
        x[1] = 1;
        assert_eq!(ReceiverReport::decode(&x), Err(ReportError::BadVersion(1)));
        v1[1] = 2;
        assert_eq!(ReceiverReport::decode(&v1), Err(ReportError::BadVersion(2)));
    }

    #[test]
    fn anything_else_is_refused_never_misread() {
        let b = sample().encode().unwrap();
        assert_eq!(
            ReceiverReport::decode(&b[..31]),
            Err(ReportError::WrongLength(31))
        );
        assert_eq!(
            ReceiverReport::decode(&b[..55]),
            Err(ReportError::WrongLength(55))
        );
        let mut x = b;
        x[0] = 0x4A; // a JPEG XS slice datagram's magic
        assert_eq!(ReceiverReport::decode(&x), Err(ReportError::BadMagic));
        let mut x = b;
        x[1] = 3;
        assert_eq!(ReceiverReport::decode(&x), Err(ReportError::BadVersion(3)));
        let big = ReceiverReport {
            max_bpp: 300,
            ..sample()
        };
        assert_eq!(big.encode(), Err(ReportError::BadBpp));
        // a slice datagram (16-byte header + data) is never a report
        let mut slice = vec![0x4Au8, 1, 5];
        slice.resize(1472, 0);
        assert!(ReceiverReport::decode(&slice).is_err());
    }

    #[test]
    fn the_window_sums_a_period_then_starts_over_with_the_next_sequence_number() {
        let mut w = ReportWindow::default();
        for i in 0..100u32 {
            w.note_frame(
                if i == 7 { 3 } else { 0 },
                1_000 + i as u64,
                i == 50,
                Some(1_000 + i * 10),
            );
        }
        let r = w.take(4, 0);
        assert_eq!(
            (r.camera_id, r.seq, r.frames, r.lost_slices, r.late_frames),
            (4, 0, 100, 3, 1)
        );
        assert_eq!(r.decode_p99_us, 1_980, "nearest-rank p99 of 1000..1990");
        assert_eq!(r.last_timecode_100ns, 1_099);
        let empty = w.take(4, 6);
        assert_eq!(
            (empty.seq, empty.frames, empty.lost_slices, empty.max_bpp),
            (1, 0, 0, 6)
        );
        assert_eq!(empty.decode_p99_us, NO_DECODE_TIME);
        assert_eq!(empty.last_timecode_100ns, 0);
        // the FEC repairs of a period, then none
        w.note_fec_repaired();
        w.note_fec_repaired();
        assert_eq!(w.take(4, 0).fec_repaired, 2);
        assert_eq!(w.take(4, 0).fec_repaired, 0);
        // a frame that was not decoded has no decode time but still counts
        w.note_frame(1, 5, false, None);
        assert_eq!(w.take(4, 0).decode_p99_us, NO_DECODE_TIME);
    }
}
