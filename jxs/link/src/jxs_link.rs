//! Issue 1387 -- the camera-box JPEG XS link: the wire format and the pure pieces both ends share.
//!
//! The owner's transport decision (issue comment 6489239017): our own light UDP protocol, no RTP,
//! no retransmission, no jitter buffer. Each JPEG XS slice goes on the wire the moment the encoder
//! produces it, as one `sendmsg` with UDP GSO (`UDP_SEGMENT`), to ONE configured receiver. A lost
//! slice is concealed from the previous frame at the receiver and counted.
//!
//! # The datagram (THE one place the layout is defined)
//!
//! Every UDP datagram is a 16-byte header followed by up to [`SEGMENT_DATA_LEN`] bytes of one
//! packet of the JPEG XS codestream. Little-endian:
//!
//! | bytes | field | meaning |
//! |---|---|---|
//! | 0 | magic | `0x4A` (`'J'`) |
//! | 1 | version | [`VERSION`] (1) |
//! | 2 | camera id | the box's camera number (`CAM<N>` hostname), 0 if unknown |
//! | 3..10 | timecode | the frame's genlock timecode, 100 ns since the Unix epoch, 56 bits (to 2198) |
//! | 10 | slice index | 0 = the picture header packet, 1.. = the slices, in coding order |
//! | 11 | slice count | packets in this frame (header + slices) |
//! | 12..14 | byte offset | where this datagram's bytes sit inside its slice |
//! | 14..16 | slice length | the whole slice's length in bytes |
//!
//! The timecode is the SAME value the emit gate stamps on the NDI frame (the floor-boundary
//! genlock timecode, `docs/genlock-sender-contract.md`), so the receiver can pair a frame with its
//! NDI twin and measure capture-to-decoded latency on the dantesync-disciplined wall clock.
//!
//! A datagram is at most [`DATAGRAM_LEN`] (1472) bytes by default: a 1500-byte Ethernet MTU minus
//! the IPv4 and UDP headers, so no datagram is ever IP-fragmented. A link on a jumbo (9000) MTU
//! path may run 8972 ([`DatagramSize`], vstack#58) once a probe of the path passed (`jumbo`); the
//! receiver reads each datagram's size from its offsets, so it needs no setting. With GSO the kernel (or the NIC) cuts a
//! whole slice into those datagrams, so the sender builds the slice as consecutive
//! `[header][chunk]` pairs and hands it over in one call (see [`build_slice_datagrams`]).
//!
//! Every packet of a frame (header and slices) is a "slice" on the wire; the receiver feeds them
//! to the decoder in index order.
//!
//! **FEC parity datagrams** (issue 1387 item 3) share this header with the magic `0x46` (`'F'`);
//! their layout and rule are in [`fec`]. One follows every 12 datagrams of a slice.
//!
//! **The sender's state** (`0x53`, `'S'`, vstack#185): 20 bytes behind each picture, only for a
//! receiver whose report asks for it; its layout is in [`sender_state`].
//!
//! # The receiver report (the back channel for the automatic bpp, `crate::jxs_auto_bpp`, and the
//! pace, `pace_auto`)
//!
//! Once per second ([`REPORT_PERIOD_MS`]) the receiver sends ONE 56-byte datagram back to the
//! address the slices came from (the sender's connected socket, so nothing else reaches it).
//! Little-endian:
//!
//! | bytes | field | meaning |
//! |---|---|---|
//! | 0 | magic | `0x52` (`'R'`), never a slice datagram's `0x4A` |
//! | 1 | version | [`REPORT_VERSION`] (2) |
//! | 2 | camera id | the camera the report is about |
//! | 3 | max bpp | the highest bpp the receiver takes, 0 = no limit |
//! | 4..8 | seq | +1 per report |
//! | 8..12 | frames | frames finished in the period (decoded or concealed) |
//! | 12..16 | lost slices | slices concealed or missing in the period |
//! | 16..20 | late frames | frames decoded later than the receiver's deadline after their timecode |
//! | 20..24 | decode p99 | last datagram in -> frame decoded, microseconds (`u32::MAX` = none) |
//! | 24..32 | last timecode | the newest frame timecode of the period (100 ns, 0 = no frame) |
//! | 32..36 | link speed | Mb/s of the interface the slices arrive on (`link_speed`), 0 = unknown |
//! | 36..40 | delay mean | i32 us: mean of (first arrival - timecode) over the period, `i32::MIN` = none |
//! | 40..44 | delay spread | u32 us: p90 - p10 of those delays (diagnostic), `u32::MAX` = none |
//! | 44..48 | arrival span p50 | first -> last datagram of a whole frame, us, `u32::MAX` = none |
//! | 48..52 | FEC repaired | datagrams rebuilt by the forward error correction in the period |
//! | 52 | flags | bit 0: this receiver reads the sender's state ([`sender_state`], vstack#185) |
//! | 53..56 | reserved | 0 |
//!
//! The delay fields feed the sender's delay-based congestion control (`crate::jxs_congestion`):
//! the SENDER subtracts its own first-send delay of the same frames (on a cambox that holds the
//! capture's phase in its emit slot) and keeps the "no queue" base itself.
//!
//! Version 1 (issue 1387 slices 1-3) was the first 32 bytes alone, with version byte 1. A sender
//! still reads it (no link speed: its safe start); an OLD sender drops a version-2 report as
//! `BadVersion`, so a new receiver + an old sender holds the auto bpp at its floor until the
//! sender is upgraded (the cutover, `.claude/rules/jxs-link.md`).
//!
//! The last timecode tells the sender WHICH bpp the report describes: a report whose newest frame
//! predates the sender's last bpp change is about the old bpp and steps nothing down.

pub mod assembler;
pub mod congestion_meter;
pub mod datagram;
pub mod fec;
pub mod jumbo;
#[cfg(test)]
mod jumbo_wire_tests;
pub mod link_speed;
pub mod pace;
pub mod pace_auto;
pub mod planar;
pub mod png;
pub mod recv_stats;
pub mod report;
pub mod resend;
pub mod sender_state;

pub use assembler::{FrameAssembler, FrameReport, HoldConfig, HoldCounts, PushOutcome, SliceSink};
pub use datagram::{
    parse_datagram_size, BadDatagramSize, DatagramSize, DATAGRAM_ENV, DATAGRAM_MAX_LEN,
};
pub use jumbo::{DownReason, JumboControl, JumboCounts, JumboEvent, JumboWindow, ProbeAck};
pub use planar::{copy_plane, planar422_to_rgb, psnr, split_interleaved, yuyv_to_planar422};
pub use recv_stats::RecvWindow;
pub use report::{
    ReceiverReport, ReportError, ReportWindow, NOT_MEASURED, NO_DECODE_TIME, REPORT_LEN,
    REPORT_PERIOD_MS, REPORT_V1_LEN, REPORT_VERSION,
};
pub use sender_state::{SenderSays, SenderState};

/// Datagram magic byte (`'J'`).
pub const MAGIC: u8 = 0x4A;
/// Wire format version.
pub const VERSION: u8 = 1;
/// Header length in bytes.
pub const HEADER_LEN: usize = 16;
/// The default datagram: a 1500-byte MTU minus 20 (IPv4) and 8 (UDP). A link may run 8972 on a
/// jumbo path ([`DatagramSize`], vstack#58).
pub const DATAGRAM_LEN: usize = 1472;
/// Codestream bytes per full datagram of the default size.
pub const SEGMENT_DATA_LEN: usize = DATAGRAM_LEN - HEADER_LEN;
/// The timecode field is 56 bits wide.
pub const MAX_TIMECODE_100NS: u64 = (1u64 << 56) - 1;
// 7e9 s after 1970 (the year 2191) still fits.
const _: () = assert!(MAX_TIMECODE_100NS > 7_000_000_000 * 10_000_000);
/// The largest slice the 16-bit length field carries.
pub const MAX_SLICE_LEN: usize = u16::MAX as usize;
/// Datagrams per slice are tracked in a 64-bit mask (a 65535-byte slice needs 46).
pub const MAX_SEGMENTS_PER_SLICE: usize = MAX_SLICE_LEN.div_ceil(SEGMENT_DATA_LEN);
const _: () = assert!(MAX_SEGMENTS_PER_SLICE <= 64);
/// Datagrams handed to the kernel in one GSO send at the default size ([`DatagramSize::gso_segments`]
/// for another). Linux accepts up to 64 segments (`UDP_MAX_SEGMENTS`
/// before 6.9) and a 65507-byte payload; 40 x 1472 = 58880 stays under both.
pub const GSO_SEGMENTS_PER_SEND: usize = 40;
const _: () = assert!(GSO_SEGMENTS_PER_SEND * DATAGRAM_LEN <= 65507);
/// The encoder's slice height in luma lines (the SVT-JPEG-XS default, set explicitly).
pub const SLICE_HEIGHT_LINES: u32 = 16;

/// The JPEG XS link's frame rate: the strih canvas (owner decision 29.10.2026, issue 1387). NDI
/// stays at the emit rate (60).
pub const JXS_FPS: u64 = 30;
/// The emit rate assumed when genlock is off (no emit grid): the cameras' capture rate.
pub const JXS_ASSUMED_EMIT_FPS: u64 = 60;

/// Whether the frame stamped `timecode_100ns` goes over JPEG XS: the frame on the [`JXS_FPS`]
/// grid, i.e. the EVEN slot of the per-second emit grid (`crate::genlock_grid`), the frame the
/// strih N==2 conveyor presents at the production pin. Decided from the genlock timecode alone,
/// never a frame counter: a dropped capture or a second boundary cannot shift the parity.
/// `emit_fps` is the NDI emit rate (0 = genlock off: [`JXS_ASSUMED_EMIT_FPS`]); an emit rate at
/// or below [`JXS_FPS`] sends every frame. The supported emit rates above it are whole multiples
/// of 30 (the rig emits 60): any other rate keeps only the stamps that happen to fall on the
/// 30 fps grid (50 fps: every 5th, 10 fps).
pub fn on_jxs_grid(timecode_100ns: i64, emit_fps: u32) -> bool {
    use crate::genlock_grid::{per_second_floor, UNITS_100NS_PER_SECOND as U};
    if timecode_100ns < 0 {
        return false;
    }
    let emit = match emit_fps as u64 {
        0 => JXS_ASSUMED_EMIT_FPS,
        f => f,
    };
    if emit <= JXS_FPS {
        return true;
    }
    // the emit-grid stamp of this frame, then: is it a point of the 30 fps grid too? An even
    // 60 fps slot 2j is floor(2j * 1 s / 60) = floor(j * 1 s / 30), the same integer; an odd
    // one lies strictly between two 30 fps points.
    let stamp = per_second_floor(timecode_100ns as u64, emit, U);
    per_second_floor(stamp, JXS_FPS, U) == stamp
}

/// The [`JXS_FPS`] slot a frame OFF that grid fills, or `None` (issue 1387, the 1.11.2026 night
/// soak). A free-running camera slower than the grid skips one emit slot at every edge crossing,
/// and the capture loop fills it on NDI with one starvation repeat of the CURRENT frame stamped
/// on the skipped slot; the JPEG XS hand-off sees only the current frame. When the skipped slot
/// is a 30 fps point, the link had no frame for it and strih repeated the previous one. The frame
/// on the emit slot right after the hole fills it, like the NDI repeat. Only when
/// `last_taken_100ns` (the stamp of the last frame the link took, 0 = none) is the 30 fps point
/// right before the hole: one missed point after a taken one. A start, a longer hole (a re-latch,
/// a device hole) or a clock step never fills.
pub fn jxs_fill_slot(timecode_100ns: i64, emit_fps: u32, last_taken_100ns: i64) -> Option<i64> {
    use crate::genlock_grid::{per_second_floor, UNITS_100NS_PER_SECOND as U};
    if timecode_100ns <= 0 || last_taken_100ns <= 0 || on_jxs_grid(timecode_100ns, emit_fps) {
        return None;
    }
    let emit = match emit_fps as u64 {
        0 => JXS_ASSUMED_EMIT_FPS,
        f => f,
    };
    if emit <= JXS_FPS {
        return None;
    }
    let stamp = per_second_floor(timecode_100ns as u64, emit, U);
    let hole = per_second_floor(stamp, JXS_FPS, U);
    // the hole is the emit slot right before this frame's own (always so at 60 fps)
    if hole == 0 || per_second_floor(stamp - 1, emit, U) != hole {
        return None;
    }
    let before = per_second_floor(hole - 1, JXS_FPS, U);
    (per_second_floor(last_taken_100ns as u64, JXS_FPS, U) == before).then_some(hole as i64)
}

/// One datagram's header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacketHeader {
    pub camera_id: u8,
    pub timecode_100ns: u64,
    pub slice_index: u8,
    pub slice_count: u8,
    pub offset: u16,
    pub slice_len: u16,
}

/// Why a datagram was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderError {
    TooShort,
    BadMagic,
    BadVersion(u8),
    /// slice index not below slice count, or a zero count
    BadIndex,
}

impl PacketHeader {
    /// Write the 16 header bytes.
    pub fn encode(&self, out: &mut [u8; HEADER_LEN]) {
        out[0] = MAGIC;
        out[1] = VERSION;
        out[2] = self.camera_id;
        let tc = (self.timecode_100ns & MAX_TIMECODE_100NS).to_le_bytes();
        out[3..10].copy_from_slice(&tc[..7]);
        out[10] = self.slice_index;
        out[11] = self.slice_count;
        out[12..14].copy_from_slice(&self.offset.to_le_bytes());
        out[14..16].copy_from_slice(&self.slice_len.to_le_bytes());
    }

    /// Read the header from the front of a datagram.
    pub fn decode(datagram: &[u8]) -> Result<Self, HeaderError> {
        if datagram.len() < HEADER_LEN {
            return Err(HeaderError::TooShort);
        }
        if datagram[0] != MAGIC {
            return Err(HeaderError::BadMagic);
        }
        if datagram[1] != VERSION {
            return Err(HeaderError::BadVersion(datagram[1]));
        }
        let mut tc = [0u8; 8];
        tc[..7].copy_from_slice(&datagram[3..10]);
        let h = Self {
            camera_id: datagram[2],
            timecode_100ns: u64::from_le_bytes(tc),
            slice_index: datagram[10],
            slice_count: datagram[11],
            offset: u16::from_le_bytes([datagram[12], datagram[13]]),
            slice_len: u16::from_le_bytes([datagram[14], datagram[15]]),
        };
        if h.slice_count == 0 || h.slice_index >= h.slice_count {
            return Err(HeaderError::BadIndex);
        }
        Ok(h)
    }
}

/// Packets per frame for a picture of `height` luma lines: the header plus one per slice.
pub fn packets_per_frame(height: u32) -> u32 {
    1 + height.div_ceil(SLICE_HEIGHT_LINES)
}

/// Packet `index` of `count` as the header's two bytes carry it. `None` = no such packet in the
/// frame, or a frame of more packets than a byte counts.
pub fn wire_place(index: u32, count: u32) -> Option<(u8, u8)> {
    let (i, n) = (u8::try_from(index).ok()?, u8::try_from(count).ok()?);
    (i < n).then_some((i, n))
}

/// Why a slice cannot go on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SliceError {
    /// The slice is longer than the 16-bit length field ([`MAX_SLICE_LEN`]).
    TooLong(usize),
    /// The frame has more packets than the 8-bit count field.
    TooManySlices(u32),
}

/// Build one slice as consecutive datagrams (`[header][chunk]`, every datagram [`DATAGRAM_LEN`]
/// bytes except the last) into `out` (cleared, its capacity reused: no allocation once warm).
/// Returns the number of datagrams. `base` carries the camera id, timecode, index and count; its
/// offset and length are filled per datagram. [`build_slice_datagrams_sized`] at the default size.
pub fn build_slice_datagrams(
    base: PacketHeader,
    slice: &[u8],
    out: &mut Vec<u8>,
) -> Result<usize, SliceError> {
    build_slice_datagrams_sized(DatagramSize::DEFAULT, base, slice, out)
}

/// [`build_slice_datagrams`] for a link of `size` (vstack#58): every datagram `size` bytes except
/// the last.
pub fn build_slice_datagrams_sized(
    size: DatagramSize,
    base: PacketHeader,
    slice: &[u8],
    out: &mut Vec<u8>,
) -> Result<usize, SliceError> {
    if slice.len() > MAX_SLICE_LEN {
        return Err(SliceError::TooLong(slice.len()));
    }
    out.clear();
    let mut hdr = [0u8; HEADER_LEN];
    let mut n = 0;
    let seg = size.segment_data();
    // An empty packet still goes out as one header-only datagram, so the receiver sees the index.
    let chunks = slice.chunks(seg);
    let empty = slice.is_empty();
    let mut push = |offset: usize, chunk: &[u8]| {
        let h = PacketHeader {
            offset: offset as u16,
            slice_len: slice.len() as u16,
            ..base
        };
        h.encode(&mut hdr);
        out.extend_from_slice(&hdr);
        out.extend_from_slice(chunk);
    };
    if empty {
        push(0, &[]);
        n = 1;
    } else {
        for (i, chunk) in chunks.enumerate() {
            push(i * seg, chunk);
            n += 1;
        }
    }
    Ok(n)
}

/// The byte ranges of `buf` (built by [`build_slice_datagrams`]) for successive GSO sends of at
/// most [`GSO_SEGMENTS_PER_SEND`] datagrams each. Each range starts on a datagram boundary, so the
/// kernel's `gso_size` cut lines up with the headers.
/// The line-rate case of [`pace::send_ranges`] (one cut, one implementation); a link of another
/// size uses [`DatagramSize::send_ranges`] with [`DatagramSize::gso_segments`].
pub fn gso_send_ranges(buf_len: usize) -> impl Iterator<Item = std::ops::Range<usize>> {
    pace::send_ranges(buf_len, GSO_SEGMENTS_PER_SEND)
}

/// Split one received buffer into datagrams. With UDP GRO the kernel hands several datagrams of
/// the same flow as one buffer, every one `gso_size` bytes except the last; without it
/// (`gso_size == None`) the buffer is one datagram.
pub fn split_gro(buf: &[u8], gso_size: Option<usize>) -> impl Iterator<Item = &[u8]> {
    let size = match gso_size {
        Some(s) if s > 0 => s,
        _ => buf.len().max(1),
    };
    buf.chunks(size)
}

/// The camera id for the header: the `CAM<N>` number of the hostname, or 0.
pub fn camera_id_from_hostname(hostname: &str) -> u8 {
    crate::camera_number::camera_number_from_hostname(hostname)
        .and_then(|n| u8::try_from(n).ok())
        .unwrap_or(0)
}

/// Parse `CAMERA_BOX_JXS_TARGET`. Unset or blank = the link is OFF (`Ok(None)`): nothing is
/// created, nothing is sent. Otherwise `host:port` with a non-zero port.
pub fn parse_target(value: Option<&str>) -> Result<Option<String>, String> {
    let Some(v) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    let Some((host, port)) = v.rsplit_once(':') else {
        return Err(format!("CAMERA_BOX_JXS_TARGET='{v}' is not host:port"));
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.is_empty() {
        return Err(format!("CAMERA_BOX_JXS_TARGET='{v}' has no host"));
    }
    match port.parse::<u16>() {
        Ok(p) if p != 0 => Ok(Some(v.to_string())),
        _ => Err(format!("CAMERA_BOX_JXS_TARGET='{v}' has no valid port")),
    }
}

/// The sender's per-window counters (reset every status line).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SendWindow {
    pub frames: u64,
    pub slices: u64,
    pub bytes: u64,
    pub dropped_busy: u64,
    pub send_errors: u64,
    /// Frames not encoded or not sent whole (refused geometry, conversion, codec error, a packet
    /// the wire format cannot carry).
    pub encode_errors: u64,
    /// The most frames the encoder held at once in this window, and how many it may hold.
    pub in_flight_max: u64,
    pub in_flight_cap: u64,
    /// YUYV -> planar conversions on the capture thread (the hand-off's own cost).
    pub convert_count: u64,
    pub convert_ms_sum: f64,
    pub convert_ms_max: f64,
    /// Hand-off (the converted frame is ready) -> its first packet sent.
    pub first_slice_ms_sum: f64,
    pub first_slice_ms_max: f64,
    /// Picture handed to the encoder -> its last packet sent.
    pub encode_ms_sum: f64,
    pub encode_ms_max: f64,
    /// The window's length in seconds (the `fps=` divisor) and the encoder's bits per pixel.
    pub window_s: f64,
    pub bpp: u32,
    /// The automatic bpp is on (issue 1387; off = `CAMERA_BOX_JXS_BPP` pins it).
    pub auto: bool,
    /// Why the bpp last changed (`None` = it never changed).
    pub bpp_reason: Option<crate::jxs_auto_bpp::StepReason>,
    /// Seconds since the last receiver report (`None` = never one).
    pub report_age_s: Option<f64>,
    /// Receiver reports read in this window (one a second from a live receiver; issue 1387
    /// slice 3).
    pub reports: u64,
    /// vstack#98: the slices those reports say the receiver lost (concealed or undecodable), and
    /// the receiver's newest bpp cap (`max_bpp`, 0 = none) as the newest report carried it.
    pub rx_slices_lost: u64,
    pub rx_bpp_cap: u32,
    /// vstack#112: the frames those reports say the receiver decoded late.
    pub rx_late_frames: u64,
    /// vstack#97: the codec time of the window's frames, ms. Over the window's length it is the
    /// encoder's load, what the auto bpp reads once a second.
    pub codec_ms_sum: f64,
    /// vstack#121: the longest wait of a frame in the sender's own queue (its submit to the packet
    /// thread taking it) that a report of the window held, ms: each report's newest 2 s by
    /// timecode, what decides a held queue-only overuse (0.0 = no wait in their windows; `None`
    /// = the pace judged no report in the window, `-` on the line). And the frames taken while the
    /// sender was behind its own frames: a wait over one 30 fps interval (`JXS_FPS`, 33.3 ms on
    /// every link) until one under a quarter (sent with no congestion factor,
    /// `PaceControl::on_frame_taken`).
    pub own_backlog_ms_max: Option<f64>,
    pub own_backlogged: u64,
    /// vstack#121: the mean lateness of the window's paced frames, ms: each one's send span beyond
    /// the time of the bytes that left on its pace, unclamped, a frame later than one interval
    /// too (the samples the floor of a cut counts; `None` = no paced frame in the window, e.g. at
    /// line rate).
    pub lateness_ms_avg: Option<f64>,
    /// The frame's genlock timecode -> the wall clock when the capture thread hands it to the
    /// JPEG XS thread ([`HandoffAge`]).
    pub handoff_age: HandoffAge,
    /// The frame's capture instant -> the same hand-off. `handoff_age - capture_age` = where the
    /// capture sits inside its emit slot (the timecode is the slot boundary at or before it).
    pub capture_age: HandoffAge,
    /// The send pacing in Mb/s of wire the window ended at (issue 1387, `pace`), 0 = line rate.
    pub pace_mbps: u32,
    /// Where that pace came from (`pace_auto`).
    pub pace_source: pace_auto::PaceSource,
    /// The receiver's link from its last report and this sender's own link, Mb/s (0 = unknown).
    pub rx_link_mbps: u32,
    pub own_link_mbps: u32,
    /// The path as the congestion control last judged it, its pace factor (percent; 0 = never
    /// set) and the receiver's newest queuing delay (`crate::jxs_congestion`).
    pub path_state: crate::jxs_congestion::PathState,
    pub congestion_pct: u32,
    pub queue_delay_us: Option<u32>,
    /// FEC parity datagrams sent, and the datagrams the receiver's reports say it rebuilt.
    pub fec_sent: u64,
    pub fec_repaired: u64,
    /// Per whole frame: its first send -> its last send returned (the frame's time on the wire,
    /// paced or not; at line rate it follows the encoder's slice span); the average divides by
    /// `wire_frames` (a frame with no send has no wire time).
    pub wire_frames: u64,
    pub wire_ms_sum: f64,
    pub wire_ms_max: f64,
    /// Frames sent on a 30 fps slot the capture skipped ([`jxs_fill_slot`]).
    pub slot_fills: u64,
    /// vstack#35: what the window's slowest frame (the one `encode_ms_max` reads) spent its
    /// time on ([`SlowFrame`]); `None` = no whole frame in the window.
    pub slowest: Option<SlowFrame>,
    /// The encoder's library threads whose CPU clocks are read (`None` = unavailable).
    pub enc_threads: Option<usize>,
    /// What the per-frame readings of vstack#35 themselves cost (the clock reads and the
    /// `getrusage` calls of one frame, on the feeder and the packet thread together).
    pub probe_frames: u64,
    pub probe_ns_sum: u64,
    pub probe_ns_max: u64,
    /// vstack#38: the window's resends (`None` = resends off on this link).
    pub resend: Option<ResendWindow>,
    /// vstack#37: what the pace did with its sends (`None` = no paced send in the window).
    pub pace_stats: Option<pace::PaceStats>,
    /// vstack#58: the link's datagram size and its jumbo probes and switches.
    pub jumbo: JumboWindow,
}

/// One window's resends on the sender (vstack#38).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResendWindow {
    pub requests: u64,
    pub resent: u64,
    /// Asked for but no longer kept (or never sent).
    pub missed: u64,
    /// Refused by the per-frame or per-second cap.
    pub capped: u64,
    /// Resend calls that failed.
    pub send_errors: u64,
}

/// `getrusage` counters of a thread or of the process, or their change over a frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    /// Minor and major page faults, involuntary context switches.
    pub minflt: u64,
    pub majflt: u64,
    pub nivcsw: u64,
}

impl Usage {
    /// The change from `earlier` to `self` (a counter never runs backwards; saturates if it did).
    pub fn since(self, earlier: Usage) -> Usage {
        Usage {
            minflt: self.minflt.saturating_sub(earlier.minflt),
            majflt: self.majflt.saturating_sub(earlier.majflt),
            nivcsw: self.nivcsw.saturating_sub(earlier.nivcsw),
        }
    }

    /// `minflt/majflt/nivcsw`, `-/-/-` when unavailable.
    fn text(u: Option<Usage>) -> String {
        u.map_or("-/-/-".to_string(), |u| {
            format!("{}/{}/{}", u.minflt, u.majflt, u.nivcsw)
        })
    }
}

/// vstack#35: one frame's time split, kept for the slowest frame of a window. Every reading that
/// could not be taken is `None` and reads `-`, never 0.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SlowFrame {
    /// Submit -> last packet sent (the frame's `encode_ms`: the frame `encode_ms_max` reads).
    pub encode_ms: f64,
    /// Hand-off -> submit: the wait for the feeder (the encoder's input queue).
    pub wait_ms: f64,
    /// Submit -> last packet read from the encoder (the frame coded; a paced frame's rest leaves
    /// after it).
    pub coded_ms: f64,
    /// The CPU time of the encoder's whole thread pool over `coded_ms`. With several pictures in
    /// flight the pool also works on the neighbouring frames, so this is the pool's CPU while
    /// the frame was in flight, not CPU owned by that frame. Far below `coded_ms` hints that the
    /// pool's threads did not run (a stall), but a stage waiting on another inside the codec
    /// looks the same: a hint, not a proof.
    pub enc_cpu_ms: Option<f64>,
    /// The packet thread's own counters, from taking the frame to its last packet read.
    pub send: Option<Usage>,
    /// The WHOLE process's counters over `coded_ms`: in OBS that includes the UI, the other
    /// sources and NDI, never the encoder alone.
    pub whole_process: Option<Usage>,
}

/// The age of an instant (a frame's genlock timecode, or its capture instant) at the hand-off to
/// the JPEG XS thread: the wall clock (`CLOCK_REALTIME`, the dantesync-disciplined clock both are
/// on) minus it, in 100 ns. Positive = it lies in the past. A diagnostic of the cambox side of
/// the link, before any JPEG XS work. The timecode is the emit-grid boundary AT OR BEFORE the
/// stamp instant (`genlock_stamp::genlock_emit_timecode_100ns`): the raw capture instant on the
/// raw path, the phase tracker's slot middle while it drives the stamps (`phase_lock=stamp`). So
/// the timecode's age = (raw capture - its stamped slot start: the capture's phase in its slot, a
/// little outside 0..interval near an edge under the tracker's hysteresis) + the RAW capture's
/// age (capture -> hand-off: V4L2 queue residence, the emit gate).
pub fn handoff_age_100ns(timecode_100ns: i64, now_100ns: i64) -> i64 {
    now_100ns.saturating_sub(timecode_100ns)
}

/// avg / min / max of the hand-off ages of one status window (allocation-free).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HandoffAge {
    pub count: u64,
    pub sum_100ns: i64,
    pub min_100ns: i64,
    pub max_100ns: i64,
}

impl HandoffAge {
    pub fn note(&mut self, age_100ns: i64) {
        if self.count == 0 {
            self.min_100ns = age_100ns;
            self.max_100ns = age_100ns;
        } else {
            self.min_100ns = self.min_100ns.min(age_100ns);
            self.max_100ns = self.max_100ns.max(age_100ns);
        }
        self.count += 1;
        self.sum_100ns = self.sum_100ns.saturating_add(age_100ns);
    }

    /// `(avg, min, max)` in ms, `None` with no sample.
    pub fn avg_min_max_ms(&self) -> Option<(f64, f64, f64)> {
        (self.count > 0).then(|| {
            (
                self.sum_100ns as f64 / self.count as f64 / 1e4,
                self.min_100ns as f64 / 1e4,
                self.max_100ns as f64 / 1e4,
            )
        })
    }

    /// The status line value: `avg/min/max` with 2 decimals, `-/-/-` with no sample.
    pub fn text(&self) -> String {
        self.avg_min_max_ms()
            .map_or("-/-/-".to_string(), |(a, lo, hi)| {
                format!("{a:.2}/{lo:.2}/{hi:.2}")
            })
    }
}

fn avg(sum: f64, n: u64) -> f64 {
    if n > 0 {
        sum / n as f64
    } else {
        0.0
    }
}

impl SendWindow {
    pub fn note_frame(&mut self, slices: u64, bytes: u64, first_slice_ms: f64, encode_ms: f64) {
        self.frames += 1;
        self.slices += slices;
        self.bytes += bytes;
        self.first_slice_ms_sum += first_slice_ms;
        self.first_slice_ms_max = self.first_slice_ms_max.max(first_slice_ms);
        self.encode_ms_sum += encode_ms;
        self.encode_ms_max = self.encode_ms_max.max(encode_ms);
    }

    /// [`Self::note_frame`] with the frame's time split (vstack#35): kept when the frame is the
    /// window's slowest so far, the same frame `encode_ms_max` reads.
    pub fn note_frame_split(
        &mut self,
        slices: u64,
        bytes: u64,
        first_slice_ms: f64,
        split: SlowFrame,
    ) {
        self.note_frame(slices, bytes, first_slice_ms, split.encode_ms);
        if self.slowest.is_none_or(|s| split.encode_ms > s.encode_ms) {
            self.slowest = Some(split);
        }
    }

    /// The cost of one frame's vstack#35 readings.
    pub fn note_probe(&mut self, ns: u64) {
        self.probe_frames += 1;
        self.probe_ns_sum += ns;
        self.probe_ns_max = self.probe_ns_max.max(ns);
    }

    /// The vstack#37 fields, appended after the vstack#38 ones (`-` = not paced).
    fn pace_stats_text(&self) -> String {
        match self.pace_stats {
            Some(p) => format!(
                "pace_credit_sends={} pace_restarts={} pace_late_us_max={:.1} pace_train_bytes_max={}",
                p.credit_sends,
                p.restarts,
                p.late_ns_max as f64 / 1000.0,
                p.train_bytes_max
            ),
            None => "pace_credit_sends=- pace_restarts=- pace_late_us_max=- pace_train_bytes_max=-"
                .to_string(),
        }
    }

    /// The vstack#38 fields, appended after the vstack#35 ones (`-` = resends off).
    fn resend_text(&self) -> String {
        match self.resend {
            Some(r) => format!(
                "resend_requests={} resent={} resend_missed={} resend_capped={} resend_fails={}",
                r.requests, r.resent, r.missed, r.capped, r.send_errors
            ),
            None => "resend_requests=- resent=- resend_missed=- resend_capped=- resend_fails=-"
                .to_string(),
        }
    }

    /// The vstack#35 fields, appended to the status line after `slot_fills=`.
    fn split_text(&self) -> String {
        let ms = |v: Option<f64>| v.map_or("-".to_string(), |v| format!("{v:.2}"));
        let s = self.slowest;
        format!(
            "enc_threads={} slow_wait_ms={} slow_coded_ms={} slow_enc_cpu_ms={} slow_send_minflt/majflt/nivcsw={} slow_wholeproc_minflt/majflt/nivcsw={} probe_us_avg/max={}",
            self.enc_threads.map_or("-".to_string(), |n| n.to_string()),
            ms(s.map(|s| s.wait_ms)),
            ms(s.map(|s| s.coded_ms)),
            ms(s.and_then(|s| s.enc_cpu_ms)),
            Usage::text(s.and_then(|s| s.send)),
            Usage::text(s.and_then(|s| s.whole_process)),
            if self.probe_frames > 0 {
                format!(
                    "{:.1}/{:.1}",
                    self.probe_ns_sum as f64 / self.probe_frames as f64 / 1000.0,
                    self.probe_ns_max as f64 / 1000.0
                )
            } else {
                "-/-".to_string()
            },
        )
    }

    /// One whole frame's time on the wire (first send -> last send returned).
    pub fn note_wire(&mut self, wire_ms: f64) {
        self.wire_frames += 1;
        self.wire_ms_sum += wire_ms;
        self.wire_ms_max = self.wire_ms_max.max(wire_ms);
    }

    /// The 5 s status line: `jxs send: fps= bpp= auto= bpp_reason= frames= slices= bytes=
    /// dropped_busy= in_flight=max/cap convert_ms_avg/max= handoff_age_ms_avg/min/max=
    /// capture_age_ms_avg/min/max= first_slice_ms_avg/max=
    /// encode_ms_avg/max= send_errors= encode_errors= report_age_s= reports= pace_mbps=
    /// wire_ms_avg/max= pace_src= rx_link_mbps= tx_link_mbps= path= cong_pct= queue_ms=
    /// fec_sent= fec_repaired= slot_fills= enc_threads= slow_wait_ms= slow_coded_ms= slow_enc_cpu_ms=
    /// slow_send_minflt/majflt/nivcsw= slow_wholeproc_minflt/majflt/nivcsw= probe_us_avg/max=
    /// (issue 1387)`; the fields after `slot_fills=` are vstack#35's [`SlowFrame`] of the slowest
    /// frame, `-` = unavailable. `bytes`
    /// counts the codestream, not the headers; `bpp_reason` / `report_age_s` / the two ages read `-` when
    /// there is none.
    pub fn status_line(&self) -> String {
        format!(
            "jxs send: fps={:.1} bpp={} auto={} bpp_reason={} frames={} slices={} bytes={} dropped_busy={} in_flight={}/{} convert_ms_avg/max={:.2}/{:.2} handoff_age_ms_avg/min/max={} capture_age_ms_avg/min/max={} first_slice_ms_avg/max={:.2}/{:.2} encode_ms_avg/max={:.2}/{:.2} send_errors={} encode_errors={} report_age_s={} reports={} pace_mbps={} wire_ms_avg/max={:.2}/{:.2} pace_src={} rx_link_mbps={} tx_link_mbps={} path={} cong_pct={} queue_ms={} fec_sent={} fec_repaired={} slot_fills={} {} {} {} {} rx_slices_lost={} rx_bpp_cap={} rx_late={} encode_load={:.2} own_backlog_ms_max={} own_backlogged={} lateness_ms_avg={} (issue 1387)",
            if self.window_s > 0.0 {
                self.frames as f64 / self.window_s
            } else {
                0.0
            },
            self.bpp,
            if self.auto { "on" } else { "off" },
            self.bpp_reason.map_or("-".to_string(), |r| r.to_string()),
            self.frames,
            self.slices,
            self.bytes,
            self.dropped_busy,
            self.in_flight_max,
            self.in_flight_cap,
            avg(self.convert_ms_sum, self.convert_count),
            self.convert_ms_max,
            self.handoff_age.text(),
            self.capture_age.text(),
            avg(self.first_slice_ms_sum, self.frames),
            self.first_slice_ms_max,
            avg(self.encode_ms_sum, self.frames),
            self.encode_ms_max,
            self.send_errors,
            self.encode_errors,
            self.report_age_s
                .map_or("-".to_string(), |a| format!("{a:.1}")),
            self.reports,
            self.pace_mbps,
            avg(self.wire_ms_sum, self.wire_frames),
            self.wire_ms_max,
            self.pace_source,
            self.rx_link_mbps,
            self.own_link_mbps,
            self.path_state,
            self.congestion_pct,
            self.queue_delay_us
                .map_or("-".to_string(), |q| format!("{:.1}", q as f64 / 1000.0)),
            self.fec_sent,
            self.fec_repaired,
            self.slot_fills,
            self.split_text(),
            self.resend_text(),
            self.pace_stats_text(),
            self.jumbo.text(),
            self.rx_slices_lost,
            self.rx_bpp_cap,
            self.rx_late_frames,
            if self.window_s > 0.0 {
                self.codec_ms_sum / (self.window_s * 1000.0)
            } else {
                0.0
            },
            self.own_backlog_ms_max
                .map_or("-".to_string(), |b| format!("{b:.1}")),
            self.own_backlogged,
            self.lateness_ms_avg
                .map_or("-".to_string(), |l| format!("{l:.2}")),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hdr() -> PacketHeader {
        PacketHeader {
            camera_id: 5,
            timecode_100ns: 17_618_456_123_456_789,
            slice_index: 3,
            slice_count: 69,
            offset: 2912,
            slice_len: 15_123,
        }
    }

    #[test]
    fn header_round_trips_byte_exactly() {
        let h = hdr();
        let mut b = [0u8; HEADER_LEN];
        h.encode(&mut b);
        assert_eq!(b[0], 0x4A);
        assert_eq!(b[1], 1);
        assert_eq!(b[2], 5);
        assert_eq!(&b[12..14], &2912u16.to_le_bytes());
        assert_eq!(&b[14..16], &15_123u16.to_le_bytes());
        assert_eq!(PacketHeader::decode(&b), Ok(h));
    }

    #[test]
    fn header_carries_every_56_bit_timecode_and_a_2026_one() {
        for tc in [0, 1, 17_618_456_123_456_789, MAX_TIMECODE_100NS] {
            let mut b = [0u8; HEADER_LEN];
            PacketHeader {
                timecode_100ns: tc,
                ..hdr()
            }
            .encode(&mut b);
            assert_eq!(PacketHeader::decode(&b).unwrap().timecode_100ns, tc);
        }
    }

    #[test]
    fn header_refuses_garbage() {
        let mut b = [0u8; HEADER_LEN];
        hdr().encode(&mut b);
        assert_eq!(PacketHeader::decode(&b[..15]), Err(HeaderError::TooShort));
        let mut m = b;
        m[0] = 0x80;
        assert_eq!(PacketHeader::decode(&m), Err(HeaderError::BadMagic));
        let mut v = b;
        v[1] = 2;
        assert_eq!(PacketHeader::decode(&v), Err(HeaderError::BadVersion(2)));
        let mut i = b;
        i[10] = 69;
        assert_eq!(PacketHeader::decode(&i), Err(HeaderError::BadIndex));
        let mut z = b;
        z[11] = 0;
        z[10] = 0;
        assert_eq!(PacketHeader::decode(&z), Err(HeaderError::BadIndex));
    }

    #[test]
    fn a_1080p_frame_is_a_header_plus_68_slices() {
        assert_eq!(packets_per_frame(1080), 69);
        assert_eq!(packets_per_frame(64), 5);
        assert_eq!(packets_per_frame(1), 2);
        assert_eq!(wire_place(0, 69), Some((0, 69)));
        assert_eq!(wire_place(68, 69), Some((68, 69)));
        assert_eq!(wire_place(69, 69), None, "past the frame's end");
        assert_eq!(wire_place(254, 255), Some((254, 255)));
        assert_eq!(wire_place(0, 256), None, "more packets than a byte counts");
        assert_eq!(wire_place(256, 69), None);
    }

    #[test]
    fn a_slice_becomes_full_datagrams_and_a_short_tail() {
        let slice: Vec<u8> = (0..3000u32).map(|i| (i % 251) as u8).collect();
        let mut out = Vec::new();
        let base = PacketHeader {
            offset: 0,
            slice_len: 0,
            ..hdr()
        };
        let n = build_slice_datagrams(base, &slice, &mut out).unwrap();
        assert_eq!(n, 3);
        assert_eq!(out.len(), 3 * HEADER_LEN + 3000);
        let dgrams: Vec<&[u8]> = split_gro(&out, Some(DATAGRAM_LEN)).collect();
        assert_eq!(dgrams.len(), 3);
        let mut rebuilt = vec![0u8; 3000];
        for d in &dgrams {
            let h = PacketHeader::decode(d).unwrap();
            assert_eq!(h.slice_len, 3000);
            assert_eq!(h.slice_index, 3);
            let o = h.offset as usize;
            rebuilt[o..o + d.len() - HEADER_LEN].copy_from_slice(&d[HEADER_LEN..]);
        }
        assert_eq!(rebuilt, slice);
        // the capacity is reused for the next slice
        let cap = out.capacity();
        build_slice_datagrams(base, &slice[..100], &mut out).unwrap();
        assert_eq!(out.capacity(), cap);
        assert_eq!(out.len(), HEADER_LEN + 100);
    }

    #[test]
    fn an_empty_packet_is_one_header_only_datagram_and_an_oversized_slice_is_refused() {
        let mut out = Vec::new();
        assert_eq!(build_slice_datagrams(hdr(), &[], &mut out), Ok(1));
        assert_eq!(out.len(), HEADER_LEN);
        let big = vec![0u8; MAX_SLICE_LEN + 1];
        assert_eq!(
            build_slice_datagrams(hdr(), &big, &mut out),
            Err(SliceError::TooLong(MAX_SLICE_LEN + 1))
        );
    }

    #[test]
    fn gso_sends_start_on_datagram_boundaries_and_cover_the_buffer() {
        let len = 100 * DATAGRAM_LEN + 77;
        let ranges: Vec<_> = gso_send_ranges(len).collect();
        assert_eq!(ranges.len(), 3);
        assert_eq!(ranges[0], 0..40 * DATAGRAM_LEN);
        assert_eq!(ranges[2].end, len);
        for r in &ranges {
            assert_eq!(r.start % DATAGRAM_LEN, 0);
        }
        assert_eq!(gso_send_ranges(0).count(), 0);
    }

    #[test]
    fn a_buffer_without_gro_is_one_datagram() {
        let b = [1u8; 300];
        assert_eq!(split_gro(&b, None).count(), 1);
        assert_eq!(split_gro(&b, Some(0)).count(), 1);
        assert_eq!(split_gro(&b, Some(100)).count(), 3);
    }

    #[test]
    fn the_target_is_off_unless_set() {
        assert_eq!(parse_target(None), Ok(None));
        assert_eq!(parse_target(Some("")), Ok(None));
        assert_eq!(parse_target(Some("   ")), Ok(None));
        assert_eq!(
            parse_target(Some("strih.lan:7000")),
            Ok(Some("strih.lan:7000".to_string()))
        );
        assert_eq!(
            parse_target(Some(" 10.77.9.202:7001 ")),
            Ok(Some("10.77.9.202:7001".to_string()))
        );
        assert!(parse_target(Some("strih.lan")).is_err());
        assert!(parse_target(Some("strih.lan:0")).is_err());
        assert!(parse_target(Some(":7000")).is_err());
        assert!(parse_target(Some("h:70000")).is_err());
    }

    #[test]
    fn the_camera_id_comes_from_the_hostname() {
        assert_eq!(camera_id_from_hostname("CAM5"), 5);
        assert_eq!(camera_id_from_hostname("dev1"), 0);
    }

    /// A 60 fps emit stamp on the per-second grid (`floor_boundary_100ns`), slot `k` of second
    /// `sec`.
    fn stamp60(sec: i64, k: i64) -> i64 {
        sec * 10_000_000 + k * 10_000_000 / 60
    }

    #[test]
    fn jpeg_xs_takes_the_even_slots_of_the_per_second_grid() {
        let sec = 1_761_730_000; // 29.10.2026
        let picked: Vec<i64> = (0..60)
            .filter(|&k| on_jxs_grid(stamp60(sec, k), 60))
            .collect();
        assert_eq!(
            picked,
            (0..60).step_by(2).collect::<Vec<_>>(),
            "the even slots, 30 a second"
        );
        // the strih 30 fps grid points ARE the even 60 fps stamps
        for j in 0..30 {
            assert_eq!(stamp60(sec, 2 * j), sec * 10_000_000 + j * 10_000_000 / 30);
        }
    }

    /// Issue 1387, the 1.11.2026 night soak: the odd-slot frame after a skipped even slot fills
    /// it, only right after a taken frame, across a second boundary too.
    #[test]
    fn an_odd_frame_fills_the_even_slot_skipped_right_after_a_taken_one() {
        let sec = 1_761_730_000;
        let s = |k| stamp60(sec, k);
        assert_eq!(jxs_fill_slot(s(5), 60, s(2)), Some(s(4)), "slot 4 skipped");
        assert_eq!(jxs_fill_slot(s(5), 60, s(4)), None, "slot 4 went");
        assert_eq!(jxs_fill_slot(s(5), 60, 0), None, "nothing taken yet");
        assert_eq!(jxs_fill_slot(s(7), 60, s(2)), None, "two points missed");
        assert_eq!(jxs_fill_slot(s(4), 60, s(2)), None, "on the grid: no fill");
        assert_eq!(jxs_fill_slot(s(5), 60, s(6)), None, "a clock step back");
        // across the second boundary: 58 taken, 0 skipped, 1 fills it
        assert_eq!(
            jxs_fill_slot(stamp60(sec + 1, 1), 60, s(58)),
            Some(stamp60(sec + 1, 0))
        );
        // a stamp a little past its slot boundary floors to it first
        assert_eq!(jxs_fill_slot(s(5) + 1234, 60, s(2)), Some(s(4)));
        // at or below 30 fps every frame goes: there is never a hole to fill
        assert_eq!(jxs_fill_slot(s(5), 30, s(2)), None);
        assert_eq!(jxs_fill_slot(-s(5), 60, s(2)), None);
        // genlock off (emit 0) floors on the assumed 60 fps grid
        assert_eq!(jxs_fill_slot(s(5), 0, s(2)), Some(s(4)));
        // at 120 fps only the slot RIGHT after the hole fills it (slots 4j+1), never 4j+2/4j+3
        let s120 = |k: i64| sec * 10_000_000 + k * 10_000_000 / 120;
        assert_eq!(jxs_fill_slot(s120(9), 120, s120(4)), Some(s120(8)));
        assert_eq!(jxs_fill_slot(s120(10), 120, s120(4)), None);
        assert_eq!(jxs_fill_slot(s120(11), 120, s120(4)), None);
    }

    #[test]
    fn the_parity_holds_across_a_second_boundary_and_a_dropped_capture() {
        let sec = 1_761_730_000;
        // slots 56..59 of one second, 0..3 of the next: 56, 58, 0, 2 go (never two in a row,
        // never a gap of 4 at the boundary)
        let run: Vec<(i64, i64)> = (56..60)
            .map(|k| (sec, k))
            .chain((0..4).map(|k| (sec + 1, k)))
            .collect();
        let picked: Vec<(i64, i64)> = run
            .iter()
            .copied()
            .filter(|&(s, k)| on_jxs_grid(stamp60(s, k), 60))
            .collect();
        assert_eq!(picked, [(sec, 56), (sec, 58), (sec + 1, 0), (sec + 1, 2)]);
        // a dropped capture (slot 58 never emitted) costs that one JPEG XS frame only: the next
        // picked frame is still slot 0 of the next second, not the odd slot 59
        let without_58: Vec<(i64, i64)> = run
            .iter()
            .copied()
            .filter(|&(s, k)| !(s == sec && k == 58))
            .filter(|&(s, k)| on_jxs_grid(stamp60(s, k), 60))
            .collect();
        assert_eq!(without_58, [(sec, 56), (sec + 1, 0), (sec + 1, 2)]);
        // and an odd stamp never goes, whatever came before it
        assert!(!on_jxs_grid(stamp60(sec, 59), 60));
    }

    #[test]
    fn a_50_fps_emit_keeps_only_its_stamps_on_the_30_fps_grid() {
        let sec: i64 = 1_761_730_000;
        let kept = (0..50)
            .filter(|&k| on_jxs_grid(sec * 10_000_000 + k * 10_000_000 / 50, 50))
            .count();
        assert_eq!(
            kept, 10,
            "a rate that is no multiple of 30 runs the link at 10 fps"
        );
        // a 120 fps emit keeps every 4th stamp: 30 a second
        let kept = (0..120)
            .filter(|&k| on_jxs_grid(sec * 10_000_000 + k * 10_000_000 / 120, 120))
            .count();
        assert_eq!(kept, 30);
    }

    #[test]
    fn a_30_fps_emit_or_genlock_off_follows_the_emit_rate() {
        let sec = 1_761_730_000;
        // a 30 fps emit: every frame is on the 30 fps grid
        assert!((0..30).all(|j| on_jxs_grid(sec * 10_000_000 + j * 10_000_000 / 30, 30)));
        // genlock off (emit 0): a raw capture instant is floored on the assumed 60 fps grid
        assert!(on_jxs_grid(stamp60(sec, 4) + 1234, 0));
        assert!(!on_jxs_grid(stamp60(sec, 5) + 1234, 0));
        assert!(!on_jxs_grid(-1, 60), "a negative timecode is never sent");
    }

    #[test]
    fn the_status_line_names_every_counter() {
        let mut w = SendWindow::default();
        w.note_frame(69, 1_000_000, 0.4, 14.0);
        w.note_frame(69, 1_000_000, 0.6, 16.0);
        w.dropped_busy = 3;
        w.in_flight_max = 2;
        w.in_flight_cap = 2;
        w.convert_count = 4;
        w.convert_ms_sum = 2.0;
        w.convert_ms_max = 0.75;
        w.window_s = 0.5;
        w.bpp = 6;
        w.auto = true;
        w.bpp_reason = Some(crate::jxs_auto_bpp::StepReason::Clean { needed_s: 10 });
        w.report_age_s = Some(0.43);
        w.reports = 5;
        w.handoff_age.note(210_000);
        w.handoff_age.note(290_000);
        w.pace_mbps = 900;
        w.pace_source = pace_auto::PaceSource::ReceiverLink;
        w.rx_link_mbps = 1000;
        w.own_link_mbps = 10_000;
        w.path_state = crate::jxs_congestion::PathState::Clean;
        w.congestion_pct = 100;
        w.queue_delay_us = Some(460);
        w.fec_sent = 300;
        w.fec_repaired = 2;
        w.rx_slices_lost = 3;
        w.rx_bpp_cap = 6;
        w.rx_late_frames = 2;
        w.codec_ms_sum = 26.0;
        w.own_backlog_ms_max = Some(41.27);
        w.own_backlogged = 3;
        w.lateness_ms_avg = Some(-0.374);
        w.slot_fills = 1;
        w.note_wire(19.5);
        w.note_wire(20.1);
        assert_eq!(
            w.status_line(),
            "jxs send: fps=4.0 bpp=6 auto=on bpp_reason=clean-10s frames=2 slices=138 bytes=2000000 dropped_busy=3 in_flight=2/2 convert_ms_avg/max=0.50/0.75 handoff_age_ms_avg/min/max=25.00/21.00/29.00 capture_age_ms_avg/min/max=-/-/- first_slice_ms_avg/max=0.50/0.60 encode_ms_avg/max=15.00/16.00 send_errors=0 encode_errors=0 report_age_s=0.4 reports=5 pace_mbps=900 wire_ms_avg/max=19.80/20.10 pace_src=receiver-link rx_link_mbps=1000 tx_link_mbps=10000 path=clean cong_pct=100 queue_ms=0.5 fec_sent=300 fec_repaired=2 slot_fills=1 enc_threads=- slow_wait_ms=- slow_coded_ms=- slow_enc_cpu_ms=- slow_send_minflt/majflt/nivcsw=-/-/- slow_wholeproc_minflt/majflt/nivcsw=-/-/- probe_us_avg/max=-/- resend_requests=- resent=- resend_missed=- resend_capped=- resend_fails=- pace_credit_sends=- pace_restarts=- pace_late_us_max=- pace_train_bytes_max=- datagram=1472 jumbo=off jumbo_ups=0 jumbo_downs=0 jumbo_down=- probes=0/0 rx_slices_lost=3 rx_bpp_cap=6 rx_late=2 encode_load=0.05 own_backlog_ms_max=41.3 own_backlogged=3 lateness_ms_avg=-0.37 (issue 1387)"
        );
        let empty = SendWindow::default().status_line();
        assert!(empty.contains("convert_ms_avg/max=0.00/0.00"), "{empty}");
        assert!(
            empty.contains("first_slice_ms_avg/max=0.00/0.00"),
            "{empty}"
        );
        // no key contains another: a grep for one never matches another
        assert!(empty.contains("fps=0.0 bpp=0 "), "{empty}");
        let keys = [
            "fps=",
            "bpp=",
            "frames=",
            "slices=",
            "bytes=",
            "dropped_busy=",
            "in_flight=",
            "convert_ms_avg/max=",
            "first_slice_ms_avg/max=",
            "encode_ms_avg/max=",
            "send_errors=",
            "encode_errors=",
            "auto=",
            "bpp_reason=",
            "report_age_s=",
            "reports=",
            "handoff_age_ms_avg/min/max=",
            "capture_age_ms_avg/min/max=",
            "pace_mbps=",
            "wire_ms_avg/max=",
            "pace_src=",
            "rx_link_mbps=",
            "tx_link_mbps=",
            "path=",
            "cong_pct=",
            "queue_ms=",
            "fec_sent=",
            "fec_repaired=",
            "slot_fills=",
            "enc_threads=",
            "slow_wait_ms=",
            "slow_coded_ms=",
            "slow_enc_cpu_ms=",
            "slow_send_minflt/majflt/nivcsw=",
            "slow_wholeproc_minflt/majflt/nivcsw=",
            "probe_us_avg/max=",
            "resend_requests=",
            "resent=",
            "resend_missed=",
            "resend_capped=",
            "resend_fails=",
            "pace_credit_sends=",
            "pace_restarts=",
            "pace_late_us_max=",
            "pace_train_bytes_max=",
            "datagram=",
            "jumbo=",
            "jumbo_ups=",
            "jumbo_downs=",
            "jumbo_down=",
            "probes=",
            "rx_slices_lost=",
            "rx_bpp_cap=",
            "rx_late=",
            "encode_load=",
            "own_backlog_ms_max=",
            "own_backlogged=",
            "lateness_ms_avg=",
        ];
        assert!(
            empty.contains(
                " pace_mbps=0 wire_ms_avg/max=0.00/0.00 pace_src=line-rate rx_link_mbps=0 tx_link_mbps=0 path=unknown cong_pct=0 queue_ms=- fec_sent=0 fec_repaired=0 slot_fills=0 "
            ),
            "line rate reads 0: {empty}"
        );
        assert!(
            empty.contains(" auto=off bpp_reason=- ")
                && empty.contains(" report_age_s=- ")
                && empty.contains(" handoff_age_ms_avg/min/max=-/-/- "),
            "{empty}"
        );
        for a in keys {
            assert_eq!(empty.matches(a).count(), 1, "{a}");
            for b in keys {
                assert!(a == b || !b.contains(a), "{a} in {b}");
            }
        }
    }

    #[test]
    fn the_handoff_age_is_wall_clock_minus_timecode_with_avg_min_max() {
        let tc = 17_617_300_000_000_000i64;
        assert_eq!(handoff_age_100ns(tc, tc + 214_000), 214_000, "21.4 ms old");
        assert_eq!(
            handoff_age_100ns(tc, tc - 5_000),
            -5_000,
            "a stamp ahead reads negative"
        );
        assert_eq!(handoff_age_100ns(i64::MIN, i64::MAX), i64::MAX, "saturates");
        let mut a = HandoffAge::default();
        assert_eq!(a.avg_min_max_ms(), None);
        assert_eq!(a.text(), "-/-/-");
        // the cam5 sawtooth: 21 ms climbing to 39 ms, then a reset
        for age in [210_000, 245_000, 280_000, 390_000, 215_000] {
            a.note(age);
        }
        assert_eq!(a.count, 5);
        assert_eq!(a.avg_min_max_ms(), Some((26.8, 21.0, 39.0)));
        assert_eq!(a.text(), "26.80/21.00/39.00");
        // a single (negative) sample is its own min and max
        let mut b = HandoffAge::default();
        b.note(-10_000);
        assert_eq!(b.avg_min_max_ms(), Some((-1.0, -1.0, -1.0)));
    }

    /// vstack#35: the slowest frame's split is the frame `encode_ms_max` reads, every value
    /// that could not be read stays `-`, and the old line is untouched before the new fields.
    #[test]
    fn the_slowest_frames_split_is_appended_and_unavailable_reads_a_dash() {
        let mut w = SendWindow::default();
        let frame = |encode_ms: f64, cpu: Option<f64>| SlowFrame {
            encode_ms,
            wait_ms: encode_ms / 10.0,
            coded_ms: encode_ms - 1.0,
            enc_cpu_ms: cpu,
            send: Some(Usage {
                minflt: 1,
                majflt: 0,
                nivcsw: 2,
            }),
            whole_process: None,
        };
        w.note_frame_split(69, 1000, 0.5, frame(30.0, Some(55.5)));
        w.note_frame_split(69, 1000, 0.5, frame(103.0, Some(12.25)));
        w.note_frame_split(69, 1000, 0.5, frame(103.0, Some(99.0)));
        w.note_frame_split(69, 1000, 0.5, frame(40.0, None));
        w.enc_threads = Some(7);
        w.note_probe(3_000);
        w.note_probe(5_000);
        assert_eq!(w.encode_ms_max, 103.0);
        assert_eq!(w.slowest.map(|s| s.encode_ms), Some(w.encode_ms_max));
        assert_eq!(w.frames, 4);
        let line = w.status_line();
        assert!(
            line.ends_with(
                " slot_fills=0 enc_threads=7 slow_wait_ms=10.30 slow_coded_ms=102.00 slow_enc_cpu_ms=12.25 slow_send_minflt/majflt/nivcsw=1/0/2 slow_wholeproc_minflt/majflt/nivcsw=-/-/- probe_us_avg/max=4.0/5.0 resend_requests=- resent=- resend_missed=- resend_capped=- resend_fails=- pace_credit_sends=- pace_restarts=- pace_late_us_max=- pace_train_bytes_max=- datagram=1472 jumbo=off jumbo_ups=0 jumbo_downs=0 jumbo_down=- probes=0/0 rx_slices_lost=0 rx_bpp_cap=0 rx_late=0 encode_load=0.00 own_backlog_ms_max=- own_backlogged=0 lateness_ms_avg=- (issue 1387)"
            ),
            "the first frame at the max is kept: {line}"
        );
        // an unreadable pool clock is a dash, never a 0
        let mut w = SendWindow::default();
        w.note_frame_split(69, 1000, 0.5, frame(20.0, None));
        let line = w.status_line();
        assert!(line.contains(" slow_enc_cpu_ms=- "), "{line}");
        assert!(line.contains(" enc_threads=- "), "{line}");
        // vstack#38: a link with resends on counts them
        w.resend = Some(ResendWindow {
            requests: 3,
            resent: 17,
            missed: 1,
            capped: 2,
            send_errors: 4,
        });
        assert!(
            w.status_line().ends_with(
                " resend_requests=3 resent=17 resend_missed=1 resend_capped=2 resend_fails=4 pace_credit_sends=- pace_restarts=- pace_late_us_max=- pace_train_bytes_max=- datagram=1472 jumbo=off jumbo_ups=0 jumbo_downs=0 jumbo_down=- probes=0/0 rx_slices_lost=0 rx_bpp_cap=0 rx_late=0 encode_load=0.00 own_backlog_ms_max=- own_backlogged=0 lateness_ms_avg=- (issue 1387)"
            ),
            "{}",
            w.status_line()
        );
        assert_eq!(
            Usage {
                minflt: 9,
                majflt: 4,
                nivcsw: 5
            }
            .since(Usage {
                minflt: 2,
                majflt: 5,
                nivcsw: 5
            }),
            Usage {
                minflt: 7,
                majflt: 0,
                nivcsw: 0
            }
        );
    }
}
