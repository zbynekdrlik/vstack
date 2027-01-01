//! Issue 1387 slice 2 -- the ONE JPEG XS receive loop: socket -> [`FrameAssembler`] ->
//! [`DecodeSink`] -> decoded frames, the per-window statistics and the receiver report back to
//! the sender (the automatic bpp's back channel).
//!
//! `jxs-recv-probe` and the strih OBS source (through `jxs/recv-ffi`, a C ABI over this type)
//! both run exactly this code, so the probe's measurements describe what OBS receives.
//!
//! vstack#97: the receive side runs on a thread of its own from the first [`JxsReceiver::poll`]:
//! the socket, the assembler and its hold (the deadlines and the resend requests), the FEC, the
//! probe answers, the report and the window. It never decodes and never waits for the caller, so
//! a caller busy elsewhere (OBS handing a frame on) or a slow decode can no longer push a held
//! frame past its deadline before its loss was asked for. The reassembled packets go to the
//! caller through a short feed; [`JxsReceiver::poll`] decodes them on the caller's thread and
//! returns the next decoded frame, borrowed until the next call. Frames decoded faster than the
//! caller polls queue up to [`MAX_READY_FRAMES`]; reassembled frames not yet decoded up to
//! [`MAX_FEED_FRAMES`], and with a hold also longer, as long as a part of their reserve is left
//! (vstack#225); past either the OLDEST is dropped and counted (`dropped_unread`), so a slow caller
//! always gets the newest pictures. A frame the decoder gave up on never reaches the
//! caller: it is counted (`undecodable_frames`) and reported to the sender as a loss, exactly as
//! the probe always did.

use std::collections::VecDeque;
use std::net::{Ipv4Addr, SocketAddr};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::{realtime_100ns, DecodeSink, FrameOut, JxsRecvSocket};
use crate::jxs_link::congestion_meter::{CongestionMeter, WallSteps};
use crate::jxs_link::fec::{FecRepair, FEC_MAGIC};
use crate::jxs_link::{
    self, FrameAssembler, FrameReport, PacketHeader, PushOutcome, RecvWindow, ReportWindow,
    SliceSink,
};
use svt_jpegxs_sys::{ChromaFormat, DecodeSize, Finished, YuvPlanes};

/// Decoded frames held for a caller that has not polled yet; older ones are dropped.
pub const MAX_READY_FRAMES: usize = 3;
/// The longest single blocking receive inside [`JxsReceiver::poll`] (the report and the window
/// roll are looked at between two receives).
const RECV_SLICE: Duration = Duration::from_millis(50);

/// What a receiver listens for and what it reports back.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReceiverConfig {
    pub listen: SocketAddr,
    /// Take only this camera id (`CAM<N>`); `None` = the first one heard.
    pub camera: Option<u8>,
    /// The highest bpp this receiver takes (0 = no limit), sent in every report.
    pub max_bpp: u8,
    /// A frame decoded more than this long after its timecode counts as late in the report.
    pub late_ms: f64,
    /// Send the receiver report (off = the sender's automatic bpp holds).
    pub send_reports: bool,
    /// The statistics window ([`JxsReceiver::take_window_line`]).
    pub window: Duration,
    /// vstack#38: the reserve in ms a frame is held for resends before it is decoded (0 = off,
    /// the default: today's path). Fixed for the receiver's life.
    pub hold_ms: u32,
    /// vstack#47: take datagrams only from this source address (any port); `None` = from anyone
    /// (today's behaviour). Others are dropped before the assembler and counted as
    /// `foreign_sender`, so no report or resend request ever goes to them.
    pub sender: Option<Ipv4Addr>,
}

impl ReceiverConfig {
    /// The defaults the probe and the OBS source share: any camera, no bpp cap, late after
    /// 100 ms, reports on, a 5 s window.
    pub fn new(listen: SocketAddr) -> Self {
        Self {
            listen,
            camera: None,
            max_bpp: 0,
            late_ms: 100.0,
            send_reports: true,
            window: Duration::from_secs(5),
            hold_ms: 0,
            sender: None,
        }
    }
}

/// vstack#47: whether a datagram from `from` is taken when the receiver expects `expected`. A
/// datagram with no source address the kernel gave is never the expected one.
pub(crate) fn from_expected(expected: Option<Ipv4Addr>, from: Option<SocketAddr>) -> bool {
    match expected {
        None => true,
        Some(ip) => from.is_some_and(|a| a.ip() == std::net::IpAddr::V4(ip)),
    }
}

/// The late bound of an input whose genlock FIFO holds `latency_ms` (live 31.10.2026: a strih
/// program input on stream-snv holds 1087 ms and read every frame over 100 ms as late, stepping the
/// program link down): a frame is late only past what the input holds, never under 100 ms.
pub fn late_ms_for_latency(latency_ms: u32) -> f64 {
    f64::from(latency_ms).max(100.0)
}

/// One decoded frame, borrowed from the receiver until the next [`JxsReceiver::poll`].
#[derive(Debug)]
pub struct DecodedFrame {
    pub camera_id: u8,
    /// The sender's genlock timecode, 100 ns since the Unix epoch.
    pub timecode_100ns: u64,
    /// Slices concealed from the previous frame.
    pub lost_slices: u32,
    /// Kernel receive time of the first / last datagram, and the decode time (100 ns, epoch).
    pub first_arrival_100ns: i64,
    pub last_arrival_100ns: i64,
    pub decoded_at_100ns: i64,
    /// Decoded to half the width and height ([`JxsReceiver::set_small`]). A frame decoded before a
    /// change can come out after it.
    pub small: bool,
    pub planes: YuvPlanes,
}

/// Cumulative counters since the receiver opened (the current window included).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ReceiverTotals {
    /// Frames decoded (concealed ones included).
    pub frames: u64,
    pub concealed_frames: u64,
    pub lost_slices: u64,
    pub undecodable_frames: u64,
    pub datagrams: u64,
    /// Payload bytes of the taken camera (headers excluded).
    pub bytes: u64,
    pub duplicate: u64,
    pub stale: u64,
    pub malformed: u64,
    pub resyncs: u64,
    pub foreign: u64,
    /// vstack#58: datagrams longer than 1472 (the sender runs jumbo), and jumbo probes answered.
    pub jumbo_dgrams: u64,
    pub probes: u64,
    pub reports_sent: u64,
    pub report_errors: u64,
    /// Picture header changes (sender bpp changes; a header seen before reuses its decoder,
    /// vstack #20).
    pub header_changes: u64,
    /// Decoders opened from a whole frame (the first frame, a bpp not seen recently, a recovery).
    pub decoder_opens: u64,
    /// Frames dropped because the caller did not poll in time.
    pub dropped_unread: u64,
    /// Datagrams the FEC rebuilt (issue 1387 item 3).
    pub fec_repaired: u64,
    /// vstack#47: datagrams from another source than the declared sender, dropped.
    pub foreign_sender: u64,
}

impl ReceiverTotals {
    fn add_window(&mut self, w: &RecvWindow) {
        self.frames += w.frames;
        self.concealed_frames += w.concealed_frames;
        self.lost_slices += w.lost_slices;
        self.undecodable_frames += w.undecodable_frames;
        self.datagrams += w.datagrams;
        self.bytes += w.bytes;
        self.duplicate += w.duplicate;
        self.stale += w.stale;
        self.malformed += w.malformed;
        self.resyncs += w.resyncs;
        self.foreign += w.foreign;
        self.reports_sent += w.reports_sent;
        self.fec_repaired += w.fec_repaired;
        self.foreign_sender += w.foreign_sender;
        self.jumbo_dgrams += w.jumbo_dgrams;
        self.probes += w.probes;
    }
}

/// Filled by the decoder callback on the caller's thread; its events are drained by the receiver
/// thread (the report and the window), its frames by the caller.
#[derive(Default)]
struct Outbox {
    /// Every finished frame: its report, when it was decoded, whether it decoded, whether it
    /// came through a decoder open from the whole frame (vstack #21), and its sender epoch
    /// (vstack#97, [`Feed::epoch`]).
    events: Vec<(FrameReport, i64, bool, bool, u64)>,
    ready: VecDeque<DecodedFrame>,
    /// Plane buffers to reuse.
    pool: Vec<YuvPlanes>,
    dropped_unread: u64,
}

/// Plane buffers kept for reuse: all that one size can have on the way, for both sizes (vstack#175).
/// What a geometry that is gone left behind goes first.
const MAX_POOL: usize = 2 * (MAX_READY_FRAMES + 2);

impl Outbox {
    fn spare(&mut self, w: u32, h: u32, chroma: ChromaFormat) -> Option<YuvPlanes> {
        let i = self.pool.iter().rposition(|p| p.is_like(w, h, chroma))?;
        Some(self.pool.remove(i))
    }

    fn reuse(&mut self, planes: YuvPlanes) {
        if self.pool.len() == MAX_POOL {
            self.pool.remove(0);
        }
        self.pool.push(planes);
    }

    fn decoded(&mut self, r: &FrameReport, at: i64, small: bool, planes: YuvPlanes) {
        self.ready.push_back(DecodedFrame {
            camera_id: r.camera_id,
            timecode_100ns: r.timecode,
            lost_slices: r.lost_slices,
            first_arrival_100ns: r.first_arrival,
            last_arrival_100ns: r.last_arrival,
            decoded_at_100ns: at,
            small,
            planes,
        });
        while self.ready.len() > MAX_READY_FRAMES {
            if let Some(old) = self.ready.pop_front() {
                self.reuse(old.planes);
                self.dropped_unread += 1;
            }
        }
    }
}

/// The decoder's way into the [`Outbox`]: the picture itself goes there, and the decoder goes on in
/// a buffer of the pool (vstack#175).
struct ToOutbox {
    out: Arc<Mutex<Outbox>>,
    /// The sender epoch of the frame being decoded.
    epoch: Arc<AtomicU64>,
}

impl FrameOut for ToOutbox {
    fn frame(&mut self, report: &FrameReport, picture: Option<Finished<'_>>, opened: bool) {
        let at = realtime_100ns();
        let epoch = self.epoch.load(Ordering::Relaxed);
        let mut o = lock(&self.out);
        o.events
            .push((*report, at, picture.is_some(), opened, epoch));
        if let Some(p) = picture {
            let spare = o.spare(p.width(), p.height(), p.chroma());
            let small = p.size() == DecodeSize::Half;
            o.decoded(report, at, small, p.take(spare));
        }
    }
}

/// A frame that tells the sender nothing of its codec time or lateness: one decoded through a
/// decoder open (vstack #21), or the joined one (vstack#52: it waited for a newer frame to close
/// it, and its time is the receiver's start, not the path's).
pub(crate) fn no_codec_sample(opened: bool, joined: bool) -> bool {
    opened || joined
}

/// Whether a decoded frame counts as late in the receiver report (`ReceiverReport::late_frames`,
/// which steps the sender's bpp down). A frame decoded through a decoder open from the whole frame
/// is late by the receiver's own init, not by the path: it never counts (vstack #21, camera-box
/// #1536: the open after a bpp step up made that frame late, and the sender stepped straight back).
pub(crate) fn reports_late(latency_ms: f64, late_ms: f64, opened: bool) -> bool {
    !opened && latency_ms > late_ms
}

/// A decoded frame's decode time for the receiver report's p99 (us, from its last datagram to the
/// decoded picture; both 100 ns). A frame decoded through a decoder open is the library init plus a
/// whole-frame decode, not the steady decode the p99 describes: none (vstack #21).
pub(crate) fn report_decode_us(
    decoded_at_100ns: i64,
    last_arrival_100ns: i64,
    opened: bool,
) -> Option<u32> {
    (!opened).then(|| ((decoded_at_100ns - last_arrival_100ns).max(0) / 10) as u32)
}

/// Reassembled frames waiting for the caller's decode (vstack#97). Past this many whole frames
/// not yet begun, the oldest is dropped and counted (`dropped_unread`): a caller that stops
/// polling never makes the receiver thread hold more than a few frames.
///
/// With a hold it goes only when its time is up (vstack#225): when only [`FEED_DECODE`] is left of the
/// reserve it came with, and not before [`FEED_LEAST`]. All the whole frames behind one with a gap
/// come at once, at its deadline, and the k-th of them has k frame intervals left: who decodes one in
/// 28 ms or less loses none. A caller that stops polling makes the receiver hold as many frames as
/// come in the reserve. With a long reserve, one that is too slow for good runs behind by that, not by
/// three frames: its frames are ready as long after their deadline as its decode is longer than
/// [`FEED_DECODE`].
pub const MAX_FEED_FRAMES: usize = 3;
/// How long every frame may wait for the caller, also when nothing is left of its reserve: as long as
/// [`MAX_FEED_FRAMES`] take to arrive. It is not added to the reserve: a frame that is decoded after
/// it counts as late in the report, and the sender would lower the quality because a caller was busy.
const FEED_LEAST: Duration =
    Duration::from_millis(MAX_FEED_FRAMES as u64 * 1_000 / jxs_link::JXS_FPS);
/// What is left of its reserve for the decode of a frame that is taken at the last moment: half a
/// frame interval. More would take a frame from a caller that is only a little faster than the stream.
const FEED_DECODE: Duration = Duration::from_millis(500 / jxs_link::JXS_FPS);
/// Packet buffers kept for reuse between the receiver thread and the caller.
const MAX_SPARE_PACKETS: usize = 1024;
/// The pause after a failed receive before the receiver thread tries again (a socket error
/// repeats at once; the caller sees each one through [`JxsReceiver::poll`]).
const ERROR_PAUSE: Duration = Duration::from_millis(10);

/// One packet in the feed: index, packet count, the bytes (`None` = lost, conceal it).
type FeedPacket = (u8, u8, Option<Vec<u8>>);
/// A frame's end in the feed: its report and the sender epoch it belongs to.
type FeedDone = (FrameReport, u64);
/// What one take from the feed hands the decoder: the frame's timecode and its end, if it came.
type Taken = (u64, Option<FeedDone>);

/// One reassembled frame on its way from the receiver thread to the caller's decoder.
struct FeedFrame {
    timecode: u64,
    /// Packets in index order.
    packets: VecDeque<FeedPacket>,
    /// The frame's end, once the assembler finished it.
    done: Option<FeedDone>,
    /// The caller has fed some of its packets to the decoder: it is never dropped any more.
    begun: bool,
    /// Until when it is never dropped, with a hold.
    keep_until: Option<Instant>,
}

impl FeedFrame {
    fn new(timecode: u64) -> Self {
        Self {
            timecode,
            packets: VecDeque::new(),
            done: None,
            begun: false,
            keep_until: None,
        }
    }

    /// The assembler has finished it.
    fn end(&mut self, report: &FrameReport, epoch: u64, now: Instant) {
        self.done = Some((*report, epoch));
        self.keep_until = report.reserve_left_ns.map(|left| {
            let left = Duration::from_nanos(left).saturating_sub(FEED_DECODE);
            now + left.max(FEED_LEAST)
        });
    }
}

/// What the receiver thread hands to the caller (vstack#97).
#[derive(Default)]
struct Feed {
    frames: VecDeque<FeedFrame>,
    spare: Vec<Vec<u8>>,
    /// Whole frames dropped because the caller did not poll in time.
    dropped: u64,
    /// Their ends: the path facts (loss, spread, missing datagrams) still reach the window, the
    /// report and the meter on the receiver thread, only the decode is skipped.
    dropped_ends: Vec<FeedDone>,
    /// Bumped when [`JxsReceiver::set_sender`] refuses the host the frames came from: a frame
    /// of an older epoch still counts in the window, never in the report or the meter.
    epoch: u64,
    /// The newest receive error, handed out once by the next poll.
    error: Option<std::io::Error>,
    /// The receiver thread panicked: the receiver is dead.
    panicked: bool,
}

impl Feed {
    /// Drop the oldest whole frames no decode has begun while more than [`MAX_FEED_FRAMES`]
    /// wait and the oldest's time is up; their buffers are kept for reuse.
    fn drop_excess(&mut self, now: Instant) {
        let waiting = |f: &FeedFrame| f.done.is_some() && !f.begun;
        while self.frames.iter().filter(|f| waiting(f)).count() > MAX_FEED_FRAMES {
            let Some(i) = self.frames.iter().position(waiting) else {
                return;
            };
            if self.frames[i].keep_until.is_some_and(|until| now < until) {
                return;
            }
            if let Some(f) = self.frames.remove(i) {
                self.dropped_ends.extend(f.done);
                self.keep_spare(f.packets.into_iter().filter_map(|(_, _, b)| b));
            }
            self.dropped += 1;
        }
    }

    /// One packet of frame `timecode`: onto the newest frame if it is that one and still open,
    /// else onto a new one.
    fn push_packet(&mut self, timecode: u64, packet: FeedPacket) {
        let open = self
            .frames
            .back()
            .is_some_and(|fr| fr.timecode == timecode && fr.done.is_none());
        if !open {
            self.frames.push_back(FeedFrame::new(timecode));
        }
        if let Some(fr) = self.frames.back_mut() {
            fr.packets.push_back(packet);
        }
    }

    fn keep_spare(&mut self, bufs: impl IntoIterator<Item = Vec<u8>>) {
        for b in bufs {
            if self.spare.len() >= MAX_SPARE_PACKETS {
                return;
            }
            self.spare.push(b);
        }
    }
}

struct FeedShared {
    feed: Mutex<Feed>,
    /// Signalled after every receive step and on an error or a panic.
    ready: Condvar,
}

fn lock_feed(f: &FeedShared) -> std::sync::MutexGuard<'_, Feed> {
    // A panic while holding the lock leaves plain buffers and counters: keep using them.
    f.feed.lock().unwrap_or_else(|e| e.into_inner())
}

/// The receiver thread's [`SliceSink`]: copies each packet into the feed for the caller's
/// decoder (vstack#97: the decode never runs on the thread that keeps the hold on time).
struct ForwardSink {
    shared: Arc<FeedShared>,
}

impl SliceSink for ForwardSink {
    fn packet(&mut self, timecode: u64, index: u8, count: u8, bytes: Option<&[u8]>) {
        let mut f = lock_feed(&self.shared);
        let copy = bytes.map(|b| {
            let mut v = f.spare.pop().unwrap_or_default();
            v.clear();
            v.extend_from_slice(b);
            v
        });
        f.push_packet(timecode, (index, count, copy));
    }

    /// vstack#98: the slice's own buffer goes into the feed, no copy; a spare goes back to the
    /// assembler (none yet: it grows a new one).
    fn packet_owned(&mut self, timecode: u64, index: u8, count: u8, bytes: Vec<u8>) -> Vec<u8> {
        let mut f = lock_feed(&self.shared);
        let spare = f.spare.pop().unwrap_or_default();
        f.push_packet(timecode, (index, count, Some(bytes)));
        spare
    }

    fn frame_done(&mut self, report: &FrameReport) {
        let mut f = lock_feed(&self.shared);
        let (epoch, now) = (f.epoch, Instant::now());
        match f.frames.back_mut() {
            Some(fr) if fr.timecode == report.timecode && fr.done.is_none() => {
                fr.end(report, epoch, now);
            }
            _ => {
                let mut fr = FeedFrame::new(report.timecode);
                fr.end(report, epoch, now);
                f.frames.push_back(fr);
            }
        }
        f.drop_excess(now);
    }
}

/// One camera's JPEG XS receiver (see the module doc).
pub struct JxsReceiver {
    core: Arc<Mutex<RecvCore>>,
    feed: Arc<FeedShared>,
    out: Arc<Mutex<Outbox>>,
    /// The decoder, run by the caller's [`Self::poll`].
    sink: DecodeSink<ToOutbox>,
    /// The sender epoch of the frame being decoded (the decoder callback tags its event).
    decoding_epoch: Arc<AtomicU64>,
    current: Option<DecodedFrame>,
    /// The packets taken from the feed, reused.
    taken: Vec<FeedPacket>,
    thread: Option<RecvThread>,
}

struct RecvThread {
    stop: Arc<AtomicBool>,
    /// Written on drop so the thread's wait ends at once (dropped after the join).
    wake: std::os::fd::OwnedFd,
    handle: std::thread::JoinHandle<()>,
}

/// The wake fd's flags: closed on exec, never blocking its writer.
const WAKE_FLAGS: libc::c_int = libc::EFD_CLOEXEC | libc::EFD_NONBLOCK;

/// The receiver thread's wake: an eventfd with [`WAKE_FLAGS`].
fn wake_fd() -> std::io::Result<std::os::fd::OwnedFd> {
    // SAFETY: plain syscall; its descriptor is owned at once.
    owned(unsafe { libc::eventfd(0, WAKE_FLAGS) })
}

/// A syscall's new descriptor, owned (`fd < 0` = its failure).
fn owned(fd: libc::c_int) -> std::io::Result<std::os::fd::OwnedFd> {
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: a fresh descriptor nothing else owns (the caller's syscall just made it).
    Ok(unsafe { <std::os::fd::OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(fd) })
}

/// Wait up to `timeout` for a datagram (or a socket error) on `sock` or a write to `wake`,
/// receiving nothing. `Ok(true)` = the socket has something to read.
fn wait_readable(
    sock: std::os::fd::RawFd,
    wake: std::os::fd::RawFd,
    timeout: Duration,
) -> std::io::Result<bool> {
    let mut fds = [
        libc::pollfd {
            fd: sock,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: wake,
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let ms = timeout.as_millis().min(i32::MAX as u128) as libc::c_int;
    // SAFETY: two valid pollfds for the call.
    let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, ms) };
    let err = (n < 0).then(std::io::Error::last_os_error);
    readiness(err, fds[0].revents)
}

/// What one `poll(2)` of the socket says: `err` its failure, `revents` the socket's events.
fn readiness(err: Option<std::io::Error>, revents: libc::c_short) -> std::io::Result<bool> {
    if let Some(e) = err {
        // a signal ended the wait early: nothing to read yet
        return match e.raw_os_error() {
            Some(libc::EINTR) => Ok(false),
            _ => Err(e),
        };
    }
    let hung = revents & libc::POLLNVAL != 0 || revents & libc::POLLHUP != 0;
    if hung && revents & libc::POLLIN == 0 {
        // would wake the thread at once forever: an error, which pauses
        return Err(std::io::Error::other(format!(
            "the receive socket cannot be waited on (revents {revents:#x})"
        )));
    }
    Ok(revents & libc::POLLIN != 0 || revents & libc::POLLERR != 0)
}

/// The receive side (vstack#97): the socket, the assembler and its hold, the FEC, the probe
/// answers, the report and the statistics window. It runs on the receiver thread from the
/// first [`JxsReceiver::poll`]; the caller's calls lock it briefly, never across a wait.
struct RecvCore {
    cfg: ReceiverConfig,
    sock: JxsRecvSocket,
    assembler: FrameAssembler,
    sink: ForwardSink,
    out: Arc<Mutex<Outbox>>,
    camera: Option<u8>,
    sender: Option<SocketAddr>,
    report: ReportWindow,
    last_report: Instant,
    window: RecvWindow,
    window_start: Instant,
    window_line: Option<String>,
    totals: ReceiverTotals,
    /// The newest failed report send, handed out once by [`JxsReceiver::take_last_error`].
    report_error: Option<String>,
    /// The interface the slices arrive on (its index and name) and its speed, read once per
    /// report (issue 1387: the report carries it, the sender paces to it).
    link_iface: Option<(u32, String)>,
    link_mbps: Option<u32>,
    /// The early congestion signal of each report period (issue 1387 item 2), on the wall clock
    /// minus its steps.
    meter: CongestionMeter,
    wall_steps: WallSteps,
    /// The FEC repair state and its rebuilt-datagram buffer (issue 1387 item 3).
    fec: FecRepair,
    rebuilt: Vec<u8>,
    /// vstack#58: jumbo probes received in this batch, answered after it (the socket is busy
    /// receiving while the batch is read).
    acks: Vec<(SocketAddr, jxs_link::ProbeAck)>,
    /// vstack#38 hold: the monotonic origin of the assembler's clock, the requests due, their
    /// bytes, the counts at the window's start and the requests sent in it.
    origin: Instant,
    requests: Vec<jxs_link::resend::ResendRequest>,
    request_bytes: Vec<u8>,
    hold_start: jxs_link::HoldCounts,
    requests_sent: u64,
    /// Requests sent and the most datagrams one frame missed since the last
    /// [`JxsReceiver::take_hold_stats`] (vstack#38).
    requests_total: u64,
    max_missing_take: u32,
    /// The assembler's skipped frames at the window's start, and the sender's word on them.
    skipped_start: u64,
    says_start: jxs_link::SenderSays,
    /// A datagram was received: the hold can no longer change ([`JxsReceiver::set_hold_ms`]).
    started: bool,
    /// The sender epoch the report and the meter take frames of (see [`Feed::epoch`]).
    epoch: u64,
}

/// What a receiver's hold did (vstack#38), for a caller without a log of its own.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HoldStats {
    /// The reserve in ms (0 = no hold).
    pub hold_ms: u32,
    /// Since the receiver opened.
    pub counts: jxs_link::HoldCounts,
    pub requests_sent: u64,
    /// The most datagrams one frame missed since the last take (also without a hold).
    pub max_missing_dgrams: u32,
    /// Frames of which no datagram came, since the receiver opened: left out by the sender or lost
    /// whole on the way. [`Self::sender`] tells them apart.
    pub frames_skipped: u64,
    /// vstack#185: which of them the sender left out itself, and whether its camera has a signal.
    /// `None` = the sender does not say it: a version before 2.5.0, a receiver that sends no
    /// reports, the first second or so after the start, a new [`JxsReceiver::set_sender`] or a
    /// sender's clock set back, or 3 s of frames without a word of it. A gap is told a moment
    /// after it is counted in [`Self::frames_skipped`], with the sender's word behind that frame, and
    /// one that such a start cuts off never is: what is counted there and not here is not known
    /// (yet), never a loss for sure.
    pub sender: Option<jxs_link::SenderSays>,
}

// The strih OBS source opens the receiver on one thread and polls it on another (jxs/recv-ffi's
// threading contract): it must stay `Send`.
const _: fn() = || {
    fn is_send<T: Send>() {}
    is_send::<JxsReceiver>();
};

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    // A panic while holding the lock leaves plain counters and buffers: keep using them.
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Hand one datagram (received or rebuilt by the FEC) to the assembler and count its outcome.
fn push_one(
    assembler: &mut FrameAssembler,
    sink: &mut ForwardSink,
    window: &mut RecvWindow,
    h: &PacketHeader,
    datagram: &[u8],
    arrival: i64,
    now_ns: u64,
) {
    match assembler.push_at(h, &datagram[jxs_link::HEADER_LEN..], arrival, now_ns, sink) {
        PushOutcome::Accepted => {}
        PushOutcome::Duplicate => window.duplicate += 1,
        PushOutcome::Stale => window.stale += 1,
        PushOutcome::Malformed => window.malformed += 1,
        PushOutcome::Resync => window.resyncs += 1,
    }
}

/// The assembler of `cfg`: its hold.
fn assembler_for(cfg: &ReceiverConfig) -> FrameAssembler {
    FrameAssembler::with_hold(jxs_link::HoldConfig::new(
        cfg.hold_ms,
        jxs_link::JXS_FPS as u32,
    ))
}

/// The receiver thread (vstack#97): wait for a datagram or the hold's next timer with no lock
/// held, then take the batch and run the hold, the report and the window under the core's lock.
fn run_receiver(
    core: &Mutex<RecvCore>,
    feed: &FeedShared,
    stop: &AtomicBool,
    wake: std::os::fd::RawFd,
) {
    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        while !stop.load(Ordering::Relaxed) {
            let (fd, wait) = {
                let c = lock(core);
                (c.sock.as_raw_fd(), c.wait_slice())
            };
            let stepped =
                wait_readable(fd, wake, wait).and_then(|readable| lock(core).step(readable));
            if let Err(e) = stepped {
                lock_feed(feed).error = Some(e);
                feed.ready.notify_all();
                std::thread::sleep(ERROR_PAUSE);
            }
        }
    }));
    if ran.is_err() {
        lock_feed(feed).panicked = true;
        feed.ready.notify_all();
    }
}

impl RecvCore {
    /// How long the receiver thread waits for a datagram: until a held frame's deadline, quiet
    /// timer or retry (whole ms up), at most [`RECV_SLICE`] so the report and the window roll
    /// stay on time.
    fn wait_slice(&self) -> Duration {
        let hold_wake = self.assembler.next_wake_ns().map(|w| {
            let ns = w.saturating_sub(self.origin.elapsed().as_nanos() as u64);
            Duration::from_millis(ns.div_ceil(1_000_000))
        });
        hold_wake
            .unwrap_or(RECV_SLICE)
            .min(RECV_SLICE)
            .max(Duration::from_millis(1))
    }

    /// One receiver step: the batch the socket holds (when `readable`), then the frame
    /// bookkeeping, the report and the window roll.
    fn step(&mut self, readable: bool) -> std::io::Result<()> {
        if readable {
            self.receive_batch()?;
            // the caller decodes the new packets while this step goes on
            self.sink.shared.ready.notify_all();
        }
        self.answer_probes();
        self.hold_step();
        if self.assembler.hold().is_some() {
            // the hold may have finished frames
            self.sink.shared.ready.notify_all();
        }
        self.note_frames();
        self.maybe_report();
        self.maybe_roll_window();
        Ok(())
    }

    /// One `recvmmsg` batch into the assembler.
    fn receive_batch(&mut self) -> std::io::Result<()> {
        let Self {
            sock,
            assembler,
            sink,
            camera,
            sender,
            window,
            fec,
            rebuilt,
            report,
            origin,
            acks,
            ..
        } = self;
        let origin = *origin;
        let expected = self.cfg.sender;
        let started = &mut self.started;
        sock.recv_batch_from(|d, arrival, from| {
            // vstack#47: another host's datagram never reaches the stream, its counters or the hold
            if !from_expected(expected, from) {
                window.foreign_sender += 1;
                return;
            }
            if d.first() == Some(&jxs_link::jumbo::PROBE_MAGIC) {
                // vstack#58: a jumbo probe of the taken camera (or any before one is taken) is
                // answered to where it came from; it is no slice datagram
                if let (Some((cam, seq)), Some(to)) = (jxs_link::jumbo::decode_probe(d), from) {
                    if camera.is_none_or(|k| k == cam) {
                        let len = d.len() as u16;
                        acks.push((
                            to,
                            jxs_link::ProbeAck {
                                camera_id: cam,
                                seq,
                                len,
                            },
                        ));
                        return;
                    }
                }
                window.malformed += 1;
                return;
            }
            if d.first() == Some(&jxs_link::sender_state::STATE_MAGIC) {
                // vstack#185: the sender's word about its own pictures; it is no slice datagram.
                // Before the first picture there is no camera taken it could be about.
                match (jxs_link::SenderState::decode(d), *camera) {
                    (Some(s), Some(k)) if s.camera_id == k => assembler.on_sender_state(s),
                    (Some(_), Some(_)) => window.foreign += 1,
                    (Some(_), None) => {}
                    (None, _) => window.malformed += 1,
                }
                return;
            }
            *started = true;
            let now_ns = origin.elapsed().as_nanos() as u64;
            window.datagrams += 1;
            if d.len() > jxs_link::DATAGRAM_LEN {
                window.jumbo_dgrams += 1;
            }
            if d.first() == Some(&FEC_MAGIC) {
                // a parity datagram of the taken camera: it may rebuild one lost datagram
                if d.get(2).is_some_and(|c| camera.is_some_and(|k| k != *c)) {
                    window.foreign += 1;
                    return;
                }
                match fec.on_parity(d, rebuilt) {
                    Err(_) => window.fec_malformed += 1,
                    Ok(false) => {}
                    Ok(true) => {
                        if let Ok(h) = PacketHeader::decode(rebuilt) {
                            window.fec_repaired += 1;
                            report.note_fec_repaired();
                            push_one(assembler, sink, window, &h, rebuilt, arrival, now_ns);
                        }
                    }
                }
                return;
            }
            let Ok(h) = PacketHeader::decode(d) else {
                window.malformed += 1;
                return;
            };
            match *camera {
                None => *camera = Some(h.camera_id),
                Some(c) if c != h.camera_id => {
                    window.foreign += 1;
                    return;
                }
                Some(_) => {}
            }
            if from.is_some() {
                *sender = from;
            }
            window.bytes += (d.len() - jxs_link::HEADER_LEN) as u64;
            push_one(assembler, sink, window, &h, d, arrival, now_ns);
            // the parity may already be in: this datagram may complete a repair
            if fec.on_data(&h, &d[jxs_link::HEADER_LEN..], rebuilt) {
                if let Ok(rh) = PacketHeader::decode(rebuilt) {
                    window.fec_repaired += 1;
                    report.note_fec_repaired();
                    push_one(assembler, sink, window, &rh, rebuilt, arrival, now_ns);
                }
            }
        })?;
        Ok(())
    }

    /// The report the receiver has gathered since its last one, taken now (tests).
    #[cfg(test)]
    fn take_report(&mut self) -> jxs_link::ReceiverReport {
        self.report
            .take(self.camera.unwrap_or(0), self.cfg.max_bpp as u32)
    }

    /// The late bound of the report: the configured one plus what a hold may add (a held frame
    /// is late only past the pin camera-box sets to include the reserve, vstack#38).
    fn late_bound_ms(&self) -> f64 {
        self.cfg.late_ms
            + self
                .assembler
                .hold()
                .map_or(0.0, |h| (h.span_ns + h.reserve_ns) as f64 / 1e6)
    }

    /// vstack#58: answer the jumbo probes of the last batch over the back channel.
    fn answer_probes(&mut self) {
        // no back channel, no jumbo: a sender without reports could never see loss on jumbo and
        // fall back, so it gets no answer and stays at 1472
        if !self.cfg.send_reports {
            self.acks.clear();
            return;
        }
        for (to, ack) in self.acks.drain(..) {
            match self.sock.send_datagram(to, &ack.encode()) {
                Ok(()) => self.window.probes += 1,
                Err(e) => {
                    self.totals.report_errors += 1;
                    self.report_error = Some(format!("jumbo probe answer to {to}: {e}"));
                }
            }
        }
    }

    /// vstack#38: finish the held frames past their deadline and send the requests due.
    fn hold_step(&mut self) {
        if self.assembler.hold().is_none() {
            return;
        }
        let now_ns = self.origin.elapsed().as_nanos() as u64;
        self.assembler.tick(now_ns, &mut self.sink);
        self.assembler.requests(now_ns, &mut self.requests);
        for r in self.requests.drain(..) {
            let Some(to) = self.sender else { continue };
            r.encode(&mut self.request_bytes);
            match self.sock.send_datagram(to, &self.request_bytes) {
                Ok(()) => {
                    self.requests_sent += 1;
                    self.requests_total += 1;
                }
                Err(e) => {
                    self.totals.report_errors += 1;
                    self.report_error = Some(format!("resend request to {to}: {e}"));
                }
            }
        }
    }

    /// Count the frames the caller decoded since the last step (their events come back through
    /// the outbox) in the window, and those of the current sender epoch in the report and the
    /// congestion meter.
    fn note_frames(&mut self) {
        let events = std::mem::take(&mut lock(&self.out).events);
        let ms = |t: i64| t as f64 / 10_000.0;
        let steps = self.wall_steps.steps_100ns();
        for (r, decoded_at, ok, opened, epoch) in &events {
            let tc = r.timecode as i64;
            // a frame of a host set_sender refused since: the window keeps it, the declared
            // sender's report and meter never see it
            let current = *epoch == self.epoch;
            // A frame joined mid-way (the first after open or a resync) says nothing of the path:
            // its missing slices went by before the receiver listened (vstack#52), and its
            // arrival and span are cut short. It is no loss and never reaches the congestion
            // meter; the window still shows it as one frame with its own first arrival, latency
            // and span (what this receiver saw of it).
            let lost = if r.joined { 0 } else { r.lost_slices };
            if !r.joined {
                self.window.max_missing_dgrams =
                    self.window.max_missing_dgrams.max(r.missing_dgrams);
                self.max_missing_take = self.max_missing_take.max(r.missing_dgrams);
                if current {
                    self.note_meter(r, steps);
                }
            }
            if *ok {
                let no_codec = no_codec_sample(*opened, r.joined);
                let latency_ms = ms(decoded_at - tc);
                self.window.note_frame(
                    latency_ms,
                    ms(r.first_arrival - tc),
                    ms(r.last_arrival - r.first_arrival),
                    lost,
                );
                // a held frame's decode time includes its wait for a resend: no codec sample
                let decode_us =
                    report_decode_us(*decoded_at, r.last_arrival, no_codec).filter(|_| !r.held);
                if current {
                    self.report.note_frame(
                        lost,
                        r.timecode,
                        reports_late(latency_ms, self.late_bound_ms(), no_codec),
                        decode_us,
                    );
                }
            } else {
                self.window.undecodable_frames += 1;
                self.window.lost_slices += lost as u64;
                // a frame the decoder gave up on reached the screen as nothing: a loss, unless it
                // is the joined one, which never was whole on this receiver
                let loss = if r.joined { 0 } else { r.lost_slices.max(1) };
                if current {
                    self.report.note_frame(loss, r.timecode, false, None);
                }
            }
        }
        // hand the (now empty) buffer back so the callback never reallocates it
        let mut events = events;
        events.clear();
        {
            let mut o = lock(&self.out);
            if o.events.is_empty() {
                o.events = events;
            }
        }
        let dropped = std::mem::take(&mut lock_feed(&self.sink.shared).dropped_ends);
        for (r, epoch) in &dropped {
            self.note_dropped(r, *epoch == self.epoch);
        }
    }

    /// A frame dropped before its decode (the caller did not poll in time): what the path did
    /// to it still counts (its loss in the window and, for the current sender, in the report and
    /// the meter); it has no decode time and is never late.
    fn note_dropped(&mut self, r: &FrameReport, current: bool) {
        if r.joined {
            return;
        }
        self.window.max_missing_dgrams = self.window.max_missing_dgrams.max(r.missing_dgrams);
        self.max_missing_take = self.max_missing_take.max(r.missing_dgrams);
        self.window.lost_slices += r.lost_slices as u64;
        if current {
            self.note_meter(r, self.wall_steps.steps_100ns());
            self.report
                .note_frame(r.lost_slices, r.timecode, false, None);
        }
    }

    /// A frame's arrivals and loss in the congestion meter, on the wall clock minus its `steps`.
    fn note_meter(&mut self, r: &FrameReport, steps: i64) {
        self.meter.note_frame(
            r.timecode,
            r.first_arrival - steps,
            r.last_arrival - steps,
            r.lost_slices,
        );
    }

    fn maybe_report(&mut self) {
        if self.last_report.elapsed() < Duration::from_millis(jxs_link::REPORT_PERIOD_MS) {
            return;
        }
        self.last_report = Instant::now();
        self.refresh_link();
        let mut r = self
            .report
            .take(self.camera.unwrap_or(0), self.cfg.max_bpp as u32);
        r.link_mbps = self.link_mbps.unwrap_or(0);
        let c = self.meter.take();
        r.delay_mean_us = c.delay_mean_us;
        r.delay_spread_us = c.delay_spread_us;
        r.span_p50_us = c.span_p50_us;
        if let (true, Some(to), Some(_)) = (self.cfg.send_reports, self.sender, self.camera) {
            match self.sock.send_report(to, &r) {
                Ok(()) => self.window.reports_sent += 1,
                Err(e) => {
                    self.totals.report_errors += 1;
                    self.report_error = Some(format!("report to {to}: {e}"));
                }
            }
        }
    }

    /// Re-read the receiving interface's speed (its name is looked up again only when the slices
    /// start arriving on another interface).
    fn refresh_link(&mut self) {
        let Some(idx) = self.sock.last_ifindex() else {
            return;
        };
        if self.link_iface.as_ref().map(|(i, _)| *i) != Some(idx) {
            self.link_iface = jxs_link::link_speed::iface_name(idx).map(|n| (idx, n));
        }
        self.link_mbps = self
            .link_iface
            .as_ref()
            .and_then(|(_, n)| jxs_link::link_speed::link_speed_mbps(n));
    }

    fn maybe_roll_window(&mut self) {
        let el = self.window_start.elapsed();
        if el < self.cfg.window {
            return;
        }
        let skipped = self.assembler.frames_skipped();
        self.window.frames_skipped = skipped - std::mem::replace(&mut self.skipped_start, skipped);
        self.window.sender = self.assembler.sender_says().map(|s| {
            let from = std::mem::replace(&mut self.says_start, s);
            jxs_link::SenderSays {
                left_out: s.left_out - from.left_out,
                lost: s.lost - from.lost,
                signal: s.signal,
            }
        });
        if self.assembler.hold().is_some() {
            let now = self.assembler.hold_counts();
            self.window.hold = Some(jxs_link::recv_stats::HoldWindow::between(
                self.hold_start,
                now,
                std::mem::take(&mut self.requests_sent),
            ));
            self.hold_start = now;
        }
        self.window_line = Some(self.window.status_line(el.as_secs_f64()));
        self.totals.add_window(&self.window);
        self.window.reset();
        self.window_start = Instant::now();
    }
}

/// Take the packets of the front frame that are there (and its end, if it came) into `taken`:
/// `None` = nothing to take yet.
fn take_front(f: &mut Feed, taken: &mut Vec<FeedPacket>) -> Option<Taken> {
    // a frame that will never end (another began behind it) is dropped from the front; if the
    // decoder had begun it, the next frame's first packet starts the decoder over (it fails the
    // unfinished frame and reopens), which needs a whole frame reordered on the path
    while f.frames.len() > 1
        && f.frames
            .front()
            .is_some_and(|fr| fr.packets.is_empty() && fr.done.is_none())
    {
        f.frames.pop_front();
    }
    let fr = f.frames.front_mut()?;
    if fr.packets.is_empty() && fr.done.is_none() {
        return None;
    }
    fr.begun = true;
    let tc = fr.timecode;
    taken.extend(fr.packets.drain(..));
    let done = fr.done.take();
    if done.is_some() {
        f.frames.pop_front();
    }
    Some((tc, done))
}

impl JxsReceiver {
    /// Bind the listening socket. Nothing is received until the first [`Self::poll`], which
    /// starts the receiver thread.
    pub fn bind(mut cfg: ReceiverConfig) -> std::io::Result<Self> {
        cfg.hold_ms = cfg.hold_ms.min(jxs_link::assembler::MAX_HOLD_MS);
        let sock = JxsRecvSocket::bind(cfg.listen)?;
        // the thread receives only once poll(2) says a datagram is there: the timeout is a
        // bound for a wake with nothing to read, never a wait
        sock.set_timeout(Some(Duration::from_millis(1)))?;
        let out = Arc::new(Mutex::new(Outbox::default()));
        let decoding_epoch = Arc::new(AtomicU64::new(0));
        let to_outbox = ToOutbox {
            out: Arc::clone(&out),
            epoch: Arc::clone(&decoding_epoch),
        };
        let feed = Arc::new(FeedShared {
            feed: Mutex::new(Feed::default()),
            ready: Condvar::new(),
        });
        let now = Instant::now();
        let core = RecvCore {
            cfg,
            sock,
            assembler: assembler_for(&cfg),
            sink: ForwardSink {
                shared: Arc::clone(&feed),
            },
            out: Arc::clone(&out),
            camera: cfg.camera,
            sender: None,
            report: ReportWindow::default(),
            last_report: now,
            window: RecvWindow::default(),
            window_start: now,
            window_line: None,
            totals: ReceiverTotals::default(),
            report_error: None,
            link_iface: None,
            link_mbps: None,
            meter: CongestionMeter::default(),
            wall_steps: WallSteps::default(),
            fec: FecRepair::default(),
            rebuilt: Vec::with_capacity(jxs_link::DATAGRAM_MAX_LEN),
            acks: Vec::new(),
            origin: now,
            requests: Vec::new(),
            request_bytes: Vec::with_capacity(jxs_link::resend::MAX_RESEND_LEN),
            hold_start: jxs_link::HoldCounts::default(),
            requests_sent: 0,
            requests_total: 0,
            max_missing_take: 0,
            skipped_start: 0,
            says_start: jxs_link::SenderSays::default(),
            started: false,
            epoch: 0,
        };
        Ok(Self {
            core: Arc::new(Mutex::new(core)),
            feed,
            out,
            sink: DecodeSink::with_out(to_outbox),
            decoding_epoch,
            current: None,
            taken: Vec::new(),
            thread: None,
        })
    }

    fn core(&self) -> std::sync::MutexGuard<'_, RecvCore> {
        lock(&self.core)
    }

    /// The report the receiver has gathered since its last one, taken now (tests).
    #[cfg(test)]
    pub(crate) fn take_report(&mut self) -> jxs_link::ReceiverReport {
        self.core().take_report()
    }

    /// vstack#38: set the reserve (ms, 0 = off, clamped to `MAX_HOLD_MS`). Only before the first
    /// datagram: the reserve never changes while frames flow (`Err` then, nothing changed).
    pub fn set_hold_ms(&mut self, hold_ms: u32) -> Result<(), &'static str> {
        let mut c = self.core();
        if c.started {
            return Err("the reserve is fixed once the first datagram has come");
        }
        c.cfg.hold_ms = hold_ms.min(jxs_link::assembler::MAX_HOLD_MS);
        c.assembler = assembler_for(&c.cfg);
        Ok(())
    }

    /// vstack#38: the hold's counters, and the most datagrams one frame missed since the last
    /// take (taking restarts that maximum).
    pub fn take_hold_stats(&mut self) -> HoldStats {
        let mut c = self.core();
        HoldStats {
            hold_ms: c.assembler.hold().map_or(0, |_| c.cfg.hold_ms),
            counts: c.assembler.hold_counts(),
            requests_sent: c.requests_total,
            max_missing_dgrams: std::mem::take(&mut c.max_missing_take),
            frames_skipped: c.assembler.frames_skipped(),
            sender: c.assembler.sender_says(),
        }
    }

    /// vstack#38: what the hold did since the receiver opened (`None` = no hold).
    pub fn hold_counts(&self) -> Option<jxs_link::HoldCounts> {
        let c = self.core();
        c.assembler.hold().map(|_| c.assembler.hold_counts())
    }

    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.core().sock.local_addr()
    }

    /// The probe's start line: where it listens, whether UDP GRO and kernel receive timestamps
    /// were accepted, and the effective receive buffer.
    pub fn listen_line(&self) -> std::io::Result<String> {
        let c = self.core();
        let (gro, ts) = c.sock.features();
        let on = |b: bool| if b { "on" } else { "OFF" };
        Ok(format!(
            "jxs recv: listening on {} (GRO {}, kernel timestamps {}, receive buffer {} bytes) (issue 1387)",
            c.sock.local_addr()?,
            on(gro),
            on(ts),
            c.sock.recv_buffer()
        ))
    }

    /// The socket's effective receive buffer (bytes, as the kernel reports it).
    pub fn recv_buffer(&self) -> i64 {
        self.core().sock.recv_buffer()
    }

    pub fn config(&self) -> ReceiverConfig {
        self.core().cfg
    }

    /// Change the highest bpp this receiver takes (0 = no limit): the next report carries it. The
    /// socket, the decoder and the report sequence stay as they are, so the sender's auto bpp
    /// steps at once (a receiver cap) without a reopen.
    pub fn set_max_bpp(&mut self, max_bpp: u8) {
        self.core().cfg.max_bpp = max_bpp;
    }

    /// Change the bound past which a decoded frame counts as late in the report (ms after its
    /// timecode); the next report carries the new count.
    pub fn set_late_ms(&mut self, late_ms: f64) {
        self.core().cfg.late_ms = late_ms;
    }

    /// Decode to half the width and height (`true`), at about half of the cost, for a camera that is
    /// seen only in a small field; `false` = in full, the default (vstack#175). It counts from the
    /// next frame on that is not begun yet, and no frame is lost by it: [`DecodedFrame::small`] says
    /// which size came. The first frame of a size opens a decoder, like the first one of a new bpp;
    /// after that a change at the same bpp costs nothing, since both are kept. A stream that cannot be
    /// decoded in half goes on in full size, and [`Self::take_last_error`] says why; `false` and then
    /// `true` tries it again.
    pub fn set_small(&mut self, small: bool) {
        self.sink.half = small;
    }

    /// The cores the decoder's library threads run on from the next decoder open (empty = the
    /// polling thread's own). A decoder already open keeps its threads where they are (vstack#30:
    /// on strih-snv the decoders shared every core with the program encoder at OBS start).
    pub fn set_decoder_cores(&mut self, cores: Vec<usize>) {
        self.sink.cores = cores;
    }

    /// The cores the next decoder open runs on (empty = the polling thread's own).
    pub fn decoder_cores(&self) -> &[usize] {
        &self.sink.cores
    }

    /// The speed of the link the slices arrive on (Mb/s), as the last report carried it (`None` =
    /// unknown: no datagram yet, or a device with no speed and no lower device that has one).
    pub fn link_mbps(&self) -> Option<u32> {
        self.core().link_mbps
    }

    /// The name of the interface the slices arrive on (`None` = none yet).
    pub fn link_iface(&self) -> Option<String> {
        self.core().link_iface.as_ref().map(|(_, n)| n.clone())
    }

    /// vstack#47: take datagrams only from `sender` (any port; `None` = from anyone). Takes effect
    /// with the next datagram. What was learnt from a source the new setting refuses is
    /// forgotten: the report target (no report goes there any more) and, when no camera was
    /// configured, the camera id it locked, so the declared sender's own camera is taken next.
    /// The refused host's open frames are finished (their missing slices as lost in the window
    /// and, with a hold, as `too_late`) and its FEC groups dropped: an open slot of another
    /// camera would refuse every datagram of the declared one as malformed. What it put into the
    /// next report and the congestion meter is dropped too, so the declared sender never reacts
    /// to another host's losses or delays (its frames still on their way to the decoder count
    /// in the window only).
    pub fn set_sender(&mut self, sender: Option<Ipv4Addr>) {
        let mut guard = self.core();
        guard.cfg.sender = sender;
        if !from_expected(sender, guard.sender) {
            let c = &mut *guard;
            c.sender = None;
            c.camera = c.cfg.camera;
            c.assembler.flush(&mut c.sink);
            c.fec.forget();
            // the flushed frames carry the refused host's epoch: the report never takes them
            let mut f = lock_feed(&self.feed);
            // and nobody wants their pictures: no more are decoded than without a hold (vstack#225)
            f.frames.iter_mut().for_each(|fr| fr.keep_until = None);
            f.drop_excess(Instant::now());
            f.epoch += 1;
            c.epoch = f.epoch;
            drop(f);
            // the report's seq moves on: the sender only skips a seq it has seen already
            let _ = c.report.take(0, 0);
            let _ = c.meter.take();
            drop(guard);
            // the refused host's frames count in the window now, as they always did
            self.drain_feed();
        }
    }

    /// The camera id being taken (`None` until the first datagram when none was configured).
    pub fn camera(&self) -> Option<u8> {
        self.core().camera
    }

    /// The address the taken camera's slices come from (the report goes there).
    pub fn sender(&self) -> Option<SocketAddr> {
        self.core().sender
    }

    /// The counters since the receiver opened, the current window included.
    pub fn totals(&self) -> ReceiverTotals {
        let mut t = {
            let mut c = self.core();
            // a picture that ended while the thread was in a step waits for the next one, and the
            // caller may have it already
            c.note_frames();
            let mut t = c.totals;
            t.add_window(&c.window);
            t
        };
        t.header_changes = self.sink.header_changes;
        t.decoder_opens = self.sink.opens;
        t.dropped_unread = lock(&self.out).dropped_unread + lock_feed(&self.feed).dropped;
        t
    }

    /// The newest decoder error and the newest failed report send, each once.
    pub fn take_last_error(&mut self) -> Option<String> {
        let decoder = self.sink.last_error.take().map(|e| format!("decoder: {e}"));
        let report = self.core().report_error.take();
        match (decoder, report) {
            (Some(d), Some(r)) => Some(format!("{d}; {r}")),
            (d, r) => d.or(r),
        }
    }

    /// The status line of the last finished window (`jxs recv: fps= ...`), once.
    pub fn take_window_line(&mut self) -> Option<String> {
        self.core().window_line.take()
    }

    /// Start the receiver thread (once).
    fn start(&mut self) -> std::io::Result<()> {
        if self.thread.is_some() {
            return Ok(());
        }
        let wake = wake_fd()?;
        let fd = wake.as_raw_fd();
        let stop = Arc::new(AtomicBool::new(false));
        let (core, feed, halt) = (
            Arc::clone(&self.core),
            Arc::clone(&self.feed),
            Arc::clone(&stop),
        );
        let handle = std::thread::Builder::new()
            .name("jxs-recv".into())
            .spawn(move || run_receiver(&core, &feed, &halt, fd))?;
        self.thread = Some(RecvThread { stop, wake, handle });
        Ok(())
    }

    /// Wait until `deadline` for packets of the front frame (and its end): `Ok(None)` = none in
    /// time. Takes them into `self.taken`; the frame's report comes back when it ended.
    fn take_feed(&mut self, deadline: Instant) -> std::io::Result<Option<Taken>> {
        let mut f = lock_feed(&self.feed);
        loop {
            if f.panicked {
                drop(f);
                panic!("the JPEG XS receiver thread panicked");
            }
            if let Some(e) = f.error.take() {
                return Err(e);
            }
            // after a caller's stall, also when nothing comes any more that would drop them
            f.drop_excess(Instant::now());
            if let Some(got) = take_front(&mut f, &mut self.taken) {
                return Ok(Some(got));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            f = self
                .feed
                .ready
                .wait_timeout(f, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Decode every frame the feed holds now, without waiting (a receive error stays for the
    /// next poll).
    fn drain_feed(&mut self) {
        // each take ends a frame or empties the front one: one more take than frames is enough
        let frames = lock_feed(&self.feed).frames.len();
        for _ in 0..=frames {
            let got = take_front(&mut lock_feed(&self.feed), &mut self.taken);
            match got {
                Some((tc, done)) => self.decode_taken(tc, done),
                None => break,
            }
        }
        self.core().note_frames();
    }

    /// Feed the taken packets to the decoder, then the frame's end when it came.
    fn decode_taken(&mut self, tc: u64, done: Option<FeedDone>) {
        let mut spare = Vec::with_capacity(self.taken.len());
        for (index, count, bytes) in self.taken.drain(..) {
            self.sink.packet(tc, index, count, bytes.as_deref());
            spare.extend(bytes);
        }
        lock_feed(&self.feed).keep_spare(spare);
        if let Some((report, epoch)) = done {
            self.decoding_epoch.store(epoch, Ordering::Relaxed);
            self.sink.frame_done(&report);
            // the frame counts in the window and the report at once when the thread is not in a
            // step; else the thread's next step takes it, at most one wait (50 ms) later (the
            // picture never waits for a step)
            match self.core.try_lock() {
                Ok(mut c) => c.note_frames(),
                Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner().note_frames(),
                Err(std::sync::TryLockError::WouldBlock) => {}
            }
        }
    }

    /// Decode until a frame is ready or `timeout` has passed. `Ok(None)` = none in time. The
    /// frame is borrowed until the next call. The receiver thread (started by the first call)
    /// receives, holds and reports whether the caller polls or not (vstack#97).
    pub fn poll(&mut self, timeout: Duration) -> std::io::Result<Option<&DecodedFrame>> {
        if let Some(done) = self.current.take() {
            lock(&self.out).reuse(done.planes);
        }
        self.start()?;
        let deadline = Instant::now() + timeout;
        loop {
            let next = lock(&self.out).ready.pop_front();
            if let Some(f) = next {
                self.current = Some(f);
                return Ok(self.current.as_ref());
            }
            match self.take_feed(deadline)? {
                Some((tc, done)) => self.decode_taken(tc, done),
                None => return Ok(None),
            }
            // packets that keep coming never hold the caller past its timeout
            if Instant::now() >= deadline && lock(&self.out).ready.is_empty() {
                return Ok(None);
            }
        }
    }
}

impl Drop for JxsReceiver {
    fn drop(&mut self) {
        if let Some(t) = self.thread.take() {
            t.stop.store(true, Ordering::Relaxed);
            let one = 1u64.to_ne_bytes();
            // SAFETY: 8 bytes to the eventfd the thread waits on; a failed write leaves the wait
            // to end within RECV_SLICE
            let _ = unsafe { libc::write(t.wake.as_raw_fd(), one.as_ptr().cast(), one.len()) };
            // a panicked thread is already gone
            let _ = t.handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // vstack#97: the feed between the receiver thread and the caller's decoder.

    fn feed_sink() -> (ForwardSink, Arc<FeedShared>) {
        let shared = Arc::new(FeedShared {
            feed: Mutex::new(Feed::default()),
            ready: Condvar::new(),
        });
        (
            ForwardSink {
                shared: Arc::clone(&shared),
            },
            shared,
        )
    }

    fn whole_frame(sink: &mut ForwardSink, tc: u64) {
        sink.packet(tc, 0, 2, Some(&[tc as u8; 4]));
        sink.packet(tc, 1, 2, None);
        sink.frame_done(&report(tc));
    }

    #[test]
    fn the_feed_drops_the_oldest_whole_frame_and_keeps_its_end() {
        let (mut sink, shared) = feed_sink();
        for tc in 1..=MAX_FEED_FRAMES as u64 {
            whole_frame(&mut sink, tc);
        }
        assert_eq!(
            lock_feed(&shared).dropped,
            0,
            "{MAX_FEED_FRAMES} frames may wait"
        );
        whole_frame(&mut sink, 9);
        let f = lock_feed(&shared);
        assert_eq!(f.dropped, 1);
        let tcs: Vec<u64> = f.frames.iter().map(|fr| fr.timecode).collect();
        assert_eq!(tcs, [2, 3, 9], "the oldest goes");
        let ends: Vec<u64> = f.dropped_ends.iter().map(|(r, _)| r.timecode).collect();
        assert_eq!(ends, [1], "its end is kept for the path's counters");
        assert_eq!(f.spare.len(), 1, "its one packet buffer is reused");
    }

    /// vstack#225: a whole frame is kept for the rest of its reserve but the time of its decode, or for the
    /// three slots that every caller has when that is longer. Without a hold there is no such time.
    #[test]
    fn a_frame_is_kept_for_the_rest_of_its_reserve() {
        let now = Instant::now();
        let kept_ms = |left_ms: Option<u64>| {
            let mut ended = report(1);
            ended.reserve_left_ns = left_ms.map(|ms| ms * 1_000_000);
            let mut f = FeedFrame::new(1);
            f.end(&ended, 7, now);
            assert_eq!(f.done, Some((ended, 7)));
            f.keep_until.map(|until| (until - now).as_millis())
        };
        assert_eq!(kept_ms(Some(833)), Some(817));
        assert_eq!(kept_ms(Some(117)), Some(101));
        assert_eq!(kept_ms(Some(40)), Some(100));
        assert_eq!(kept_ms(Some(0)), Some(100));
        assert_eq!(kept_ms(None), None);
    }

    /// Only time makes the excess go: not one before its own, all but the newest three after it.
    #[test]
    fn the_excess_goes_when_its_time_is_up() {
        let (now, ms) = (Instant::now(), Duration::from_millis);
        let mut feed = Feed::default();
        for tc in 1..=6 {
            let mut ended = report(tc);
            ended.reserve_left_ns = Some((116 + 33 * tc) * 1_000_000);
            let mut f = FeedFrame::new(tc);
            f.end(&ended, 0, now);
            feed.frames.push_back(f);
        }
        let mut left_at = |at: Instant| {
            feed.drop_excess(at);
            let left: Vec<u64> = feed.frames.iter().map(|f| f.timecode).collect();
            (left, feed.dropped)
        };
        assert_eq!(left_at(now + ms(132)), (vec![1, 2, 3, 4, 5, 6], 0));
        assert_eq!(left_at(now + ms(133)), (vec![2, 3, 4, 5, 6], 1));
        assert_eq!(left_at(now + ms(500)), (vec![4, 5, 6], 3));
    }

    /// The whole frames behind a gap, all at once: who decodes one in 28 ms loses none of them.
    #[test]
    fn a_caller_a_little_faster_than_the_stream_loses_none_behind_a_gap() {
        let now = Instant::now();
        let mut feed = Feed::default();
        for tc in 1..=24 {
            let mut ended = report(tc);
            ended.reserve_left_ns = Some(tc * 33_333_333);
            let mut f = FeedFrame::new(tc);
            f.end(&ended, 0, now);
            feed.frames.push_back(f);
        }
        for tc in 1..=24 {
            feed.drop_excess(now + Duration::from_millis(28 * tc));
            assert_eq!(feed.frames.pop_front().map(|f| f.timecode), Some(tc));
        }
        assert_eq!(feed.dropped, 0);
    }

    #[test]
    fn a_frame_the_decoder_has_begun_is_never_dropped() {
        let (mut sink, shared) = feed_sink();
        let mut taken = Vec::new();
        sink.packet(1, 0, 2, Some(&[1; 4]));
        assert_eq!(
            take_front(&mut lock_feed(&shared), &mut taken),
            Some((1, None))
        );
        sink.packet(1, 1, 2, Some(&[1; 4]));
        sink.frame_done(&report(1));
        for tc in 2..=5 {
            whole_frame(&mut sink, tc);
        }
        let f = lock_feed(&shared);
        let tcs: Vec<u64> = f.frames.iter().map(|fr| fr.timecode).collect();
        assert_eq!(
            tcs,
            [1, 3, 4, 5],
            "the begun frame stays, the oldest waiting one goes"
        );
        assert_eq!(f.dropped, 1);
    }

    #[test]
    fn a_frame_taken_in_two_parts_comes_whole_and_in_order_with_one_end() {
        let (mut sink, shared) = feed_sink();
        let mut taken = Vec::new();
        sink.packet(7, 0, 3, Some(&[0; 2]));
        sink.packet(7, 1, 3, None);
        assert_eq!(
            take_front(&mut lock_feed(&shared), &mut taken),
            Some((7, None))
        );
        sink.packet(7, 2, 3, Some(&[2; 2]));
        sink.frame_done(&report(7));
        let got = take_front(&mut lock_feed(&shared), &mut taken);
        assert_eq!(
            got.map(|(tc, d)| (tc, d.map(|(r, e)| (r.timecode, e)))),
            Some((7, Some((7, 0))))
        );
        let order: Vec<u8> = taken.iter().map(|(i, _, _)| *i).collect();
        assert_eq!(order, [0, 1, 2]);
        assert!(taken[1].2.is_none(), "a lost packet stays lost");
        assert_eq!(
            take_front(&mut lock_feed(&shared), &mut taken),
            None,
            "nothing more"
        );
        assert!(lock_feed(&shared).frames.is_empty());
    }

    #[test]
    fn a_frame_that_never_ends_gives_way_to_the_next() {
        let (mut sink, shared) = feed_sink();
        let mut taken = Vec::new();
        sink.packet(1, 0, 2, Some(&[1; 2]));
        assert_eq!(
            take_front(&mut lock_feed(&shared), &mut taken),
            Some((1, None))
        );
        assert_eq!(
            take_front(&mut lock_feed(&shared), &mut taken),
            None,
            "it may still end: wait"
        );
        assert_eq!(lock_feed(&shared).frames.len(), 1, "and it stays");
        sink.packet(2, 0, 2, Some(&[2; 2]));
        assert_eq!(
            take_front(&mut lock_feed(&shared), &mut taken),
            Some((2, None))
        );
    }

    #[test]
    fn a_frames_end_never_lands_on_another_frame() {
        let (mut sink, shared) = feed_sink();
        // the end of a frame of which no packet came, after a finished one
        whole_frame(&mut sink, 1);
        sink.frame_done(&report(2));
        // the end of a newer frame while an older one is still open
        sink.packet(3, 0, 2, Some(&[3; 2]));
        sink.frame_done(&report(4));
        let f = lock_feed(&shared);
        let got: Vec<(u64, Option<u64>)> = f
            .frames
            .iter()
            .map(|fr| (fr.timecode, fr.done.map(|(r, _)| r.timecode)))
            .collect();
        assert_eq!(got, [(1, Some(1)), (2, Some(2)), (3, None), (4, Some(4))]);
    }

    /// The receiver thread's wait: a datagram, a hung socket, a signal, an error.
    #[test]
    fn the_wait_says_when_to_receive() {
        assert!(!readiness(None, 0).unwrap(), "nothing came");
        assert!(readiness(None, libc::POLLIN).unwrap());
        assert!(readiness(None, libc::POLLERR).unwrap(), "receive the error");
        assert!(
            readiness(None, libc::POLLHUP | libc::POLLIN).unwrap(),
            "data first"
        );
        for hung in [libc::POLLHUP, libc::POLLNVAL] {
            assert!(readiness(None, hung).is_err(), "{hung:#x} would spin");
        }
        let eintr = std::io::Error::from_raw_os_error(libc::EINTR);
        assert!(!readiness(Some(eintr), 0).unwrap(), "a signal: wait again");
        let ebadf = std::io::Error::from_raw_os_error(libc::EBADF);
        assert!(readiness(Some(ebadf), 0).is_err());
    }

    /// The wake fd never leaks into a child and never blocks its writer.
    #[test]
    fn the_wake_fd_is_closed_on_exec_and_never_blocks() {
        let wake = wake_fd().unwrap();
        let fd = wake.as_raw_fd();
        let fdflags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        let flflags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        assert_ne!(fdflags & libc::FD_CLOEXEC, 0, "closed on exec");
        assert_ne!(flflags & libc::O_NONBLOCK, 0, "never blocks");
        // a failed syscall is its error; descriptor 0 is a descriptor
        assert!(owned(-1).is_err());
        std::mem::forget(owned(0).expect("0 is valid"));
    }

    /// A write to the wake fd ends the wait at once; with nothing to read it says so.
    #[test]
    fn the_wait_ends_on_a_wake_or_a_datagram() {
        // the receiver's own socket: its fd is the one the thread waits on
        let rx = JxsRecvSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let wake = wake_fd().unwrap();
        let start = Instant::now();
        assert!(
            !wait_readable(rx.as_raw_fd(), wake.as_raw_fd(), Duration::from_millis(20)).unwrap()
        );
        assert!(start.elapsed() >= Duration::from_millis(15), "it waited");
        let one = 1u64.to_ne_bytes();
        assert_eq!(
            unsafe { libc::write(wake.as_raw_fd(), one.as_ptr().cast(), 8) },
            8
        );
        let start = Instant::now();
        assert!(!wait_readable(rx.as_raw_fd(), wake.as_raw_fd(), Duration::from_secs(5)).unwrap());
        assert!(start.elapsed() < Duration::from_secs(1), "woken at once");
        // take the wake back: the datagram alone must end the next wait
        let mut got = [0u8; 8];
        assert_eq!(
            unsafe { libc::read(wake.as_raw_fd(), got.as_mut_ptr().cast(), 8) },
            8
        );
        let tx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        tx.send_to(b"x", rx.local_addr().unwrap()).unwrap();
        assert!(wait_readable(rx.as_raw_fd(), wake.as_raw_fd(), Duration::from_secs(5)).unwrap());
    }

    #[test]
    fn the_oldest_frame_is_taken_first_whatever_follows() {
        let (mut sink, shared) = feed_sink();
        let mut taken = Vec::new();
        // a frame not yet taken, with a newer one behind it
        sink.packet(1, 0, 2, Some(&[1; 2]));
        sink.packet(2, 0, 2, Some(&[2; 2]));
        assert_eq!(
            take_front(&mut lock_feed(&shared), &mut taken),
            Some((1, None))
        );
        // an end with no packet, with a newer frame behind it
        let (mut sink, shared) = feed_sink();
        sink.frame_done(&report(5));
        sink.packet(6, 0, 2, Some(&[6; 2]));
        let got = take_front(&mut lock_feed(&shared), &mut taken);
        assert_eq!(got.map(|(tc, d)| (tc, d.is_some())), Some((5, true)));
    }

    /// vstack#98: a received packet's own buffer goes into the feed (no copy), and a spare goes
    /// back to the assembler, an empty one while there is none.
    #[test]
    fn an_owned_packet_moves_into_the_feed_and_a_spare_goes_back() {
        let (mut sink, shared) = feed_sink();
        let bytes = vec![7u8; 100];
        let at = bytes.as_ptr();
        let back = sink.packet_owned(9, 0, 2, bytes);
        assert!(back.is_empty(), "no spare yet");
        lock_feed(&shared).keep_spare([vec![1u8; 30]]);
        let back = sink.packet_owned(9, 1, 2, vec![8u8; 50]);
        assert_eq!(back, vec![1u8; 30], "the spare goes back");
        let mut taken = Vec::new();
        assert_eq!(
            take_front(&mut lock_feed(&shared), &mut taken),
            Some((9, None))
        );
        let first = taken[0].2.as_ref().expect("bytes");
        assert_eq!(
            (first.as_ptr(), first.len()),
            (at, 100),
            "the same buffer, not a copy"
        );
        assert_eq!(taken[1].2.as_deref(), Some(&[8u8; 50][..]));
    }

    #[test]
    fn the_spare_buffers_are_capped() {
        let mut f = Feed::default();
        f.keep_spare((0..MAX_SPARE_PACKETS + 10).map(|_| Vec::new()));
        assert_eq!(f.spare.len(), MAX_SPARE_PACKETS);
    }

    /// A frame dropped before its decode still tells the window and the declared sender what the
    /// path did to it; one of a refused host only the window.
    #[test]
    fn a_dropped_frames_loss_still_counts() {
        let mut rx =
            JxsReceiver::bind(ReceiverConfig::new("127.0.0.1:0".parse().unwrap())).unwrap();
        let mut lossy = report(50);
        lossy.lost_slices = 2;
        lossy.missing_dgrams = 43;
        // its first datagram 2 ms after its timecode
        lossy.first_arrival = 20_050;
        lossy.last_arrival = 30_050;
        let mut joined = report(60);
        joined.lost_slices = 1;
        joined.joined = true;
        let mut refused = report(70);
        refused.lost_slices = 4;
        refused.first_arrival = 90_070;
        {
            let mut f = lock_feed(&rx.feed);
            f.dropped_ends.push((lossy, 0));
            f.dropped_ends.push((joined, 0));
            f.dropped_ends.push((refused, 1));
        }
        rx.core().epoch = 0;
        rx.core().note_frames();
        assert_eq!(
            rx.totals().lost_slices,
            6,
            "the window: both hosts, not the joined frame"
        );
        assert_eq!(rx.take_hold_stats().max_missing_dgrams, 43);
        let r = rx.core().take_report();
        assert_eq!((r.lost_slices, r.last_timecode_100ns), (2, 50), "{r:?}");
        let m = rx.core().meter.take();
        // 2 ms, give or take the wall clock's read jitter (its steps are taken out)
        let delay = m.delay_mean_us.expect("the declared sender's frame");
        assert!(
            (1_990..=2_010).contains(&delay),
            "the meter: the declared sender's frame only: {delay}"
        );
        assert!(
            lock_feed(&rx.feed).dropped_ends.is_empty(),
            "each counted once"
        );
    }

    #[test]
    fn the_totals_count_both_kinds_of_dropped_frames() {
        let rx = JxsReceiver::bind(ReceiverConfig::new("127.0.0.1:0".parse().unwrap())).unwrap();
        lock(&rx.out).dropped_unread = 2;
        lock_feed(&rx.feed).dropped = 3;
        assert_eq!(rx.totals().dropped_unread, 5, "decoded and not decoded");
    }

    /// A picture that ends while the receiver thread is in a step is counted at the thread's next
    /// one. Who asks before that has the picture already.
    #[test]
    fn the_totals_have_every_picture_that_was_handed_out() {
        let rx = JxsReceiver::bind(ReceiverConfig::new("127.0.0.1:0".parse().unwrap())).unwrap();
        let mut lossy = report(50);
        lossy.lost_slices = 2;
        for (r, ok) in [(report(40), true), (lossy, true), (report(60), false)] {
            lock(&rx.out).events.push((r, 100, ok, false, 0));
        }
        for _ in 0..2 {
            let t = rx.totals();
            assert_eq!(
                (t.frames, t.concealed_frames, t.undecodable_frames),
                (2, 1, 1),
                "each once"
            );
        }
    }

    /// The link speed is read from the interface the slices arrive on.
    #[test]
    fn the_receiving_interface_is_named_from_the_slices() {
        let mut rx =
            JxsReceiver::bind(ReceiverConfig::new("127.0.0.1:0".parse().unwrap())).unwrap();
        let tx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        tx.send_to(b"x", rx.local_addr().unwrap()).unwrap();
        // well inside the first report period: only the call below names the interface
        let start = Instant::now();
        while rx.totals().malformed == 0 && start.elapsed() < Duration::from_millis(500) {
            let _ = rx.poll(Duration::from_millis(5));
        }
        assert_eq!(rx.totals().malformed, 1, "the datagram came");
        rx.core().refresh_link();
        assert_eq!(rx.link_iface().as_deref(), Some("lo"));
    }

    /// Once a report period has passed, the report goes to the sender and counts; a send the
    /// kernel refuses is a counted, named error; before the period ends nothing goes.
    #[test]
    fn a_report_goes_to_the_sender_once_a_period() {
        let rx = JxsReceiver::bind(ReceiverConfig::new("127.0.0.1:0".parse().unwrap())).unwrap();
        let tx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        tx.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let past = || Instant::now() - Duration::from_millis(jxs_link::REPORT_PERIOD_MS + 1);
        {
            let mut c = rx.core();
            c.sender = Some(tx.local_addr().unwrap());
            c.camera = Some(5);
            c.cfg.max_bpp = 6;
            c.last_report = past();
            c.maybe_report();
        }
        let mut b = [0u8; 512];
        let n = tx.recv(&mut b).expect("the report came");
        let r = jxs_link::ReceiverReport::decode(&b[..n]).unwrap();
        assert_eq!((r.camera_id, r.max_bpp), (5, 6), "{r:?}");
        assert_eq!(
            (rx.totals().reports_sent, rx.totals().report_errors),
            (1, 0)
        );
        rx.core().maybe_report();
        assert_eq!(rx.totals().reports_sent, 1, "not before the next period");
        {
            let mut c = rx.core();
            // broadcast without SO_BROADCAST: the kernel refuses the send (EACCES)
            c.sender = Some("255.255.255.255:9".parse().unwrap());
            c.last_report = past();
            c.maybe_report();
        }
        assert_eq!(
            (rx.totals().reports_sent, rx.totals().report_errors),
            (1, 1)
        );
        let mut rx = rx;
        let err = rx.take_last_error().expect("named");
        assert!(err.contains("report to 255.255.255.255:9"), "{err}");
    }

    /// The accessors read the receiver thread's core.
    #[test]
    fn the_accessors_read_the_core() {
        let mut rx =
            JxsReceiver::bind(ReceiverConfig::new("127.0.0.1:0".parse().unwrap())).unwrap();
        let buffer = rx.core().sock.recv_buffer();
        assert!(buffer > 1, "{buffer}");
        assert_eq!(rx.recv_buffer(), buffer);
        let (gro, ts) = rx.core().sock.features();
        let on = |b: bool| if b { "on" } else { "OFF" };
        let line = rx.listen_line().unwrap();
        let addr = rx.local_addr().unwrap();
        assert_eq!(
            line,
            format!(
                "jxs recv: listening on {addr} (GRO {}, kernel timestamps {}, receive buffer {buffer} bytes) (issue 1387)",
                on(gro),
                on(ts)
            )
        );
        rx.set_max_bpp(6);
        assert_eq!(rx.config().max_bpp, 6);
        rx.set_late_ms(250.0);
        assert_eq!(rx.config().late_ms, 250.0);
        assert_eq!(rx.core().late_bound_ms(), 250.0);
        assert_eq!(rx.link_mbps(), None);
        rx.core().link_mbps = Some(2500);
        assert_eq!(rx.link_mbps(), Some(2500));
        assert_eq!(
            rx.core().wait_slice(),
            RECV_SLICE,
            "no hold: the longest wait"
        );
    }

    /// One poll waits for a whole picture whose packets come one by one, and returns it.
    #[test]
    fn one_poll_waits_for_the_picture_its_packets_make() {
        use svt_jpegxs_sys::{Encoder, EncoderSettings};
        let mut enc = Encoder::open(EncoderSettings::issue_1387(256, 64)).expect("encoder");
        let mut packets = Vec::new();
        enc.encode_frame(|_, b, _| packets.push(b.to_vec()))
            .expect("encode");
        let mut rx =
            JxsReceiver::bind(ReceiverConfig::new("127.0.0.1:0".parse().unwrap())).unwrap();
        let to = rx.local_addr().unwrap();
        let count = packets.len() as u8;
        let sender = std::thread::spawn(move || {
            let tx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            for (i, p) in packets.iter().enumerate() {
                // the poll below is already waiting and takes each packet on its own
                std::thread::sleep(Duration::from_millis(20));
                let mut buf = Vec::new();
                jxs_link::build_slice_datagrams(
                    PacketHeader {
                        camera_id: 5,
                        timecode_100ns: 500,
                        slice_index: i as u8,
                        slice_count: count,
                        offset: 0,
                        slice_len: 0,
                    },
                    p,
                    &mut buf,
                )
                .unwrap();
                for d in buf.chunks(jxs_link::DATAGRAM_LEN) {
                    tx.send_to(d, to).unwrap();
                }
            }
        });
        let f = rx
            .poll(Duration::from_secs(5))
            .unwrap()
            .map(|f| f.timecode_100ns);
        sender.join().unwrap();
        assert_eq!(f, Some(500), "one poll, one picture: {:?}", rx.totals());
    }

    /// A dropped receiver's thread is gone with it: its socket is closed, the port free again.
    #[test]
    fn a_dropped_receiver_frees_its_socket() {
        let mut rx =
            JxsReceiver::bind(ReceiverConfig::new("127.0.0.1:0".parse().unwrap())).unwrap();
        let addr = rx.local_addr().unwrap();
        let _ = rx.poll(Duration::from_millis(1));
        drop(rx);
        assert!(std::net::UdpSocket::bind(addr).is_ok(), "the port is free");
    }

    /// Dropping a receiver ends its thread at once, not after its wait.
    #[test]
    fn a_dropped_receiver_stops_its_thread_at_once() {
        let fastest = (0..3)
            .map(|_| {
                let mut rx =
                    JxsReceiver::bind(ReceiverConfig::new("127.0.0.1:0".parse().unwrap())).unwrap();
                let _ = rx.poll(Duration::from_millis(1));
                // the thread is in its wait now
                std::thread::sleep(Duration::from_millis(5));
                let start = Instant::now();
                drop(rx);
                start.elapsed()
            })
            .min()
            .unwrap();
        assert!(fastest < RECV_SLICE / 2, "{fastest:?}");
    }

    /// vstack#58: only a datagram longer than 1472 counts as jumbo (a full 1472 one does not).
    #[test]
    fn a_full_1472_datagram_is_not_counted_jumbo() {
        use crate::jxs_link::{build_slice_datagrams_sized, DatagramSize, PacketHeader};
        let mut rx =
            JxsReceiver::bind(ReceiverConfig::new("127.0.0.1:0".parse().unwrap())).unwrap();
        let tx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let to = rx.local_addr().unwrap();
        let slice = vec![7u8; 20_000];
        for (index, size) in [(0u8, DatagramSize::DEFAULT), (1, DatagramSize::JUMBO)] {
            let h = PacketHeader {
                camera_id: 4,
                timecode_100ns: 1,
                slice_index: index,
                slice_count: 69,
                offset: 0,
                slice_len: 0,
            };
            let mut d = Vec::new();
            build_slice_datagrams_sized(size, h, &slice, &mut d).unwrap();
            tx.send_to(&d[..size.bytes()], to).unwrap();
        }
        let end = Instant::now() + Duration::from_secs(2);
        while rx.totals().datagrams < 2 && Instant::now() < end {
            let _ = rx.poll(Duration::from_millis(10));
        }
        let t = rx.totals();
        assert_eq!(
            (t.datagrams, t.jumbo_dgrams, t.malformed),
            (2, 1, 0),
            "{t:?}"
        );
    }

    /// vstack#58: a probe answer the socket refuses is a counted report error with its reason,
    /// and an answer that leaves counts in the window's `probes`.
    #[test]
    fn a_refused_probe_answer_is_counted_and_named() {
        let mut rx =
            JxsReceiver::bind(ReceiverConfig::new("127.0.0.1:0".parse().unwrap())).unwrap();
        let ack = jxs_link::ProbeAck {
            camera_id: 4,
            seq: 1,
            len: 8972,
        };
        // broadcast without SO_BROADCAST: the kernel refuses the send (EACCES)
        rx.core()
            .acks
            .push(("255.255.255.255:9".parse().unwrap(), ack));
        rx.core().answer_probes();
        assert_eq!((rx.totals().report_errors, rx.totals().probes), (1, 0));
        let err = rx.take_last_error().expect("the refusal is named");
        assert!(
            err.contains("jumbo probe answer to 255.255.255.255:9"),
            "{err}"
        );
        rx.core().acks.push(("127.0.0.1:9".parse().unwrap(), ack));
        rx.core().acks.push(("127.0.0.1:9".parse().unwrap(), ack));
        rx.core().answer_probes();
        assert_eq!((rx.totals().report_errors, rx.totals().probes), (1, 2));
    }

    #[test]
    fn neither_an_opened_nor_a_joined_frame_is_a_codec_sample() {
        // vstack#52: a joined frame's decode time and lateness are the receiver's start
        assert!(!no_codec_sample(false, false));
        assert!(no_codec_sample(true, false));
        assert!(no_codec_sample(false, true));
        assert!(no_codec_sample(true, true));
    }

    #[test]
    fn a_frame_decoded_through_an_open_is_never_reported_late() {
        // vstack #21: late by its own init, not by the path
        assert!(reports_late(40.0, 33.0, false));
        assert!(!reports_late(40.0, 33.0, true));
        assert!(
            !reports_late(33.0, 33.0, false),
            "exactly the bound is in time"
        );
        assert!(!reports_late(20.0, 33.0, false));
    }

    #[test]
    fn an_opened_frame_adds_no_decode_time_and_the_others_their_own_in_microseconds() {
        assert_eq!(report_decode_us(1_000_350, 1_000_000, false), Some(35));
        assert_eq!(report_decode_us(1_000_350, 1_000_000, true), None);
        // a clock that reads the decode before the last datagram: zero, never negative
        assert_eq!(report_decode_us(1_000_000, 1_000_350, false), Some(0));
    }

    /// Live 31.10.2026: the strih program input on stream-snv holds 1087 ms in its genlock FIFO
    /// and read every frame decoded over 100 ms after its timecode as late, stepping the program
    /// link's bpp down. A frame is late only past what the input holds, never under 100 ms.
    #[test]
    fn a_frame_is_late_only_past_the_inputs_genlock_latency_never_under_100_ms() {
        assert_eq!(late_ms_for_latency(3), 100.0);
        assert_eq!(late_ms_for_latency(100), 100.0);
        assert_eq!(late_ms_for_latency(101), 101.0);
        assert_eq!(late_ms_for_latency(1087), 1087.0);
    }

    /// vstack#30: the decoder cores are a receiver setting the next decoder open uses; none by
    /// default (the polling thread's own cores).
    #[test]
    fn the_decoder_cores_are_kept_for_the_next_open() {
        let mut rx = JxsReceiver::bind(ReceiverConfig::new(SocketAddr::from((
            std::net::Ipv4Addr::LOCALHOST,
            0,
        ))))
        .unwrap();
        assert!(rx.decoder_cores().is_empty());
        rx.set_decoder_cores(vec![3, 5]);
        assert_eq!(rx.decoder_cores(), [3, 5]);
        rx.set_decoder_cores(Vec::new());
        assert!(rx.decoder_cores().is_empty());
    }

    fn report(tc: u64) -> FrameReport {
        FrameReport {
            timecode: tc,
            camera_id: 5,
            slice_count: 9,
            lost_slices: 0,
            first_arrival: 0,
            last_arrival: 0,
            held: false,
            missing_dgrams: 0,
            joined: false,
            reserve_left_ns: None,
        }
    }

    fn planes(fill: u8) -> YuvPlanes {
        let mut p = YuvPlanes::new(64, 16);
        let (y, u, v) = p.planes_mut();
        y.fill(fill);
        u.fill(fill);
        v.fill(fill);
        p
    }

    #[test]
    fn a_slow_caller_keeps_the_newest_frames_and_the_drop_is_counted() {
        let mut o = Outbox::default();
        let mut spares = 0;
        for i in 0..5u8 {
            spares += u32::from(o.spare(64, 16, ChromaFormat::Yuv422).is_some());
            o.decoded(&report(i as u64), 0, false, planes(i));
        }
        assert_eq!(o.ready.len(), MAX_READY_FRAMES);
        assert_eq!(o.dropped_unread, 2);
        let tcs: Vec<u64> = o.ready.iter().map(|f| f.timecode_100ns).collect();
        assert_eq!(tcs, [2, 3, 4], "the oldest go, the newest stay");
        assert_eq!(
            o.ready[0].planes.y()[0],
            2,
            "each frame holds its own planes"
        );
        // the 4th frame's drop pooled a buffer that the 5th frame took again
        assert_eq!((o.pool.len(), spares), (1, 1), "the dropped are reused");
    }

    #[test]
    fn a_pooled_buffer_of_another_geometry_is_never_reused() {
        let mut o = Outbox::default();
        o.reuse(YuvPlanes::new(32, 16));
        assert_eq!(o.spare(64, 16, ChromaFormat::Yuv422), None);
        // it waits for the change back (vstack#175)
        assert!(o.spare(32, 16, ChromaFormat::Yuv422).is_some());
        assert!(o.pool.is_empty());
    }

    /// vstack#175: both sizes have room for all that can be on the way, and what a geometry that is
    /// gone left behind does not stay for good.
    #[test]
    fn the_pool_ends_with_what_two_sizes_need() {
        let mut o = Outbox::default();
        for i in 0..MAX_POOL as u32 + 3 {
            o.reuse(YuvPlanes::new(64, i + 1));
        }
        let heights: Vec<u32> = o.pool.iter().map(YuvPlanes::height).collect();
        assert_eq!(heights, (4..=MAX_POOL as u32 + 3).collect::<Vec<_>>());
        assert_eq!(MAX_POOL, 10);
    }

    /// vstack#175: the picture that a caller gets is the memory the decoder wrote, and the decoder goes
    /// on in a buffer of the pool.
    #[test]
    fn a_finished_picture_reaches_the_caller_without_a_copy() {
        use svt_jpegxs_sys::{Decoder, Encoder, EncoderSettings};
        let mut enc = Encoder::open(EncoderSettings::issue_1387(256, 64)).expect("encoder");
        let mut packets = Vec::new();
        enc.encode_frame(|_, b, _| packets.push(b.to_vec()))
            .expect("encode");
        let mut dec = Decoder::open(&packets.concat()).expect("decoder");
        let mut to = ToOutbox {
            out: Arc::default(),
            epoch: Arc::default(),
        };
        let pooled = YuvPlanes::new(256, 64);
        let pooled_at = pooled.y().as_ptr();
        lock(&to.out).reuse(pooled);
        let mut decoded_at = Vec::new();
        for tc in 1..=2 {
            for p in &packets {
                dec.send_packet(p).expect("send packet");
            }
            let picture = dec.finish_frame(Duration::from_secs(5)).expect("decode");
            decoded_at.push(picture.y().as_ptr());
            to.frame(&report(tc), Some(picture), false);
        }
        let ready = &lock(&to.out).ready;
        let ready_at: Vec<_> = ready.iter().map(|f| f.planes.y().as_ptr()).collect();
        assert_eq!(ready_at, decoded_at);
        assert_eq!(decoded_at[1], pooled_at);
    }

    /// vstack#175: over the network, with a caller that changes its mind every third frame: each frame
    /// comes, in the size that was asked for, only two decoders were ever opened, and the camera is told
    /// of nothing lost or late.
    #[test]
    fn a_receiver_goes_to_half_size_and_back_without_losing_a_frame() {
        use svt_jpegxs_sys::{Encoder, EncoderSettings};
        let mut enc = Encoder::open(EncoderSettings::issue_1387(256, 64)).expect("encoder");
        let mut packets = Vec::new();
        enc.encode_frame(|_, b, _| packets.push(b.to_vec()))
            .expect("encode");
        let mut rx =
            JxsReceiver::bind(ReceiverConfig::new("127.0.0.1:0".parse().unwrap())).unwrap();
        let tx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        tx.connect(rx.local_addr().unwrap()).unwrap();
        for k in 0..12u64 {
            let small = k / 3 % 2 == 1;
            rx.set_small(small);
            for (i, p) in packets.iter().enumerate() {
                let header = PacketHeader {
                    camera_id: 5,
                    timecode_100ns: 500 + k,
                    slice_index: i as u8,
                    slice_count: packets.len() as u8,
                    offset: 0,
                    slice_len: 0,
                };
                let mut buf = Vec::new();
                jxs_link::build_slice_datagrams(header, p, &mut buf).unwrap();
                for d in buf.chunks(jxs_link::DATAGRAM_LEN) {
                    tx.send(d).unwrap();
                }
            }
            let f = rx.poll(Duration::from_secs(5)).unwrap().expect("a frame");
            let (w, h) = if small { (128, 32) } else { (256, 64) };
            assert!(f.planes.is_like(w, h, ChromaFormat::Yuv422), "{k}");
            assert_eq!((f.timecode_100ns, f.small), (500 + k, small));
        }
        let t = rx.totals();
        assert_eq!((t.decoder_opens, t.header_changes), (2, 0));
        assert_eq!((t.undecodable_frames, t.dropped_unread), (0, 0));
        assert_eq!(rx.take_last_error(), None);
        // What the camera is told: none lost. By their timecodes all are late, so all are told as late
        // but the two that opened a decoder: a change alone makes no camera step down.
        tx.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let (mut told, mut lost, mut late) = (0, 0, 0);
        while told < 12 {
            let mut b = [0u8; 2048];
            let n = tx.recv(&mut b).expect("a report");
            let report = jxs_link::ReceiverReport::decode(&b[..n]).expect("only reports");
            told += report.frames;
            lost += report.lost_slices;
            late += report.late_frames;
        }
        assert_eq!((told, lost, late), (12, 0, 10));
    }

    /// Issue 1387 slice 3: a 4:2:0 frame never lands in a pooled 4:2:2 buffer of the same size
    /// (its chroma planes are half as long).
    #[test]
    fn a_pooled_buffer_of_another_chroma_sampling_is_never_reused() {
        let mut o = Outbox::default();
        o.reuse(YuvPlanes::new(64, 16));
        assert_eq!(o.spare(64, 16, ChromaFormat::Yuv420), None);
    }

    #[test]
    fn a_hold_is_set_before_the_first_datagram_only() {
        let mut rx =
            JxsReceiver::bind(ReceiverConfig::new("127.0.0.1:0".parse().unwrap())).unwrap();
        assert_eq!(rx.set_hold_ms(5000), Ok(()), "clamped");
        assert_eq!(rx.take_hold_stats().hold_ms, 1000);
        assert_eq!(rx.set_hold_ms(0), Ok(()));
        assert_eq!(rx.hold_counts(), None, "0 = off");
        assert_eq!(rx.take_hold_stats().hold_ms, 0);
        let tx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        tx.send_to(b"x", rx.local_addr().unwrap()).unwrap();
        let _ = rx.poll(Duration::from_millis(50));
        assert!(rx.set_hold_ms(20).is_err());
    }

    #[test]
    fn a_hold_widens_the_late_bound_by_its_span_and_reserve() {
        let mut cfg = ReceiverConfig::new("127.0.0.1:0".parse().unwrap());
        let rx = JxsReceiver::bind(cfg).unwrap();
        assert_eq!(rx.core().late_bound_ms(), 100.0);
        assert_eq!(rx.hold_counts(), None);
        cfg.hold_ms = 33;
        let rx = JxsReceiver::bind(cfg).unwrap();
        assert!((rx.core().late_bound_ms() - (100.0 + 33.333_334 + 33.0)).abs() < 1e-6);
        assert_eq!(rx.hold_counts(), Some(jxs_link::HoldCounts::default()));
    }

    /// vstack#38 over a real socket: a held receiver asks the sender's address for a slice
    /// missing behind a later one, counts the request in its window, and the bytes it took.
    #[test]
    fn a_held_receiver_asks_for_a_gap_and_counts_it() {
        let mut cfg = ReceiverConfig::new("127.0.0.1:0".parse().unwrap());
        cfg.hold_ms = 33;
        cfg.window = Duration::from_millis(100);
        let mut rx = JxsReceiver::bind(cfg).unwrap();
        let tx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        tx.connect(rx.local_addr().unwrap()).unwrap();
        tx.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let send_at = |tc: u64, index: u8| {
            let mut buf = Vec::new();
            jxs_link::build_slice_datagrams(
                PacketHeader {
                    camera_id: 5,
                    timecode_100ns: tc,
                    slice_index: index,
                    slice_count: 3,
                    offset: 0,
                    slice_len: 0,
                },
                &[7u8; 100],
                &mut buf,
            )
            .unwrap();
            tx.send(&buf).unwrap();
        };
        // a whole frame first: the first frame after the open counts no missing datagrams
        for i in 0..3 {
            send_at(500, i);
        }
        send_at(1_000, 0);
        send_at(1_000, 2);
        let start = Instant::now();
        let mut lines = Vec::new();
        while start.elapsed() < Duration::from_millis(300) {
            let _ = rx.poll(Duration::from_millis(5));
            lines.extend(rx.take_window_line());
        }
        let mut b = [0u8; 2048];
        let n = tx.recv(&mut b).unwrap();
        let req = jxs_link::resend::ResendRequest::decode(&b[..n]).unwrap();
        assert_eq!(req.timecode_100ns, 1_000);
        assert_eq!(
            req.wants,
            vec![jxs_link::resend::Want {
                slice_index: 1,
                whole: true,
                mask: 0
            }]
        );
        // round 2, then the deadline conceals it: two requests in all
        let n = tx.recv(&mut b).unwrap();
        assert_eq!(
            jxs_link::resend::ResendRequest::decode(&b[..n]).unwrap(),
            req
        );
        assert_eq!(rx.hold_counts().unwrap().asked_slices, 1);
        assert!(
            lines
                .iter()
                .any(|l| l.contains(" lost_slices=1 ") && l.contains(
                    " asked_dgrams=0 asked_slices=1 asked_again=1 recovered=0 too_late=1 requests_sent=2 "
                )),
            "{lines:?}"
        );
        assert_eq!(rx.totals().bytes, 500, "five 100-byte slices");
        // slice 1 (one datagram, the frame's mean) never came; the maximum restarts per take
        let h = rx.take_hold_stats();
        assert_eq!(
            (h.hold_ms, h.max_missing_dgrams, h.requests_sent),
            (33, 1, 2)
        );
        assert_eq!(h.counts.asked_slices, 1);
        assert_eq!(rx.take_hold_stats().max_missing_dgrams, 0);
        assert!(
            lines.iter().any(|l| l.contains(" max_missing_dgrams=1 ")),
            "{lines:?}"
        );
    }

    /// vstack#47: only the declared address is taken, on any port; a datagram with no source
    /// address is never the declared one.
    #[test]
    fn only_the_declared_address_is_taken() {
        let ip: Ipv4Addr = "10.0.0.5".parse().unwrap();
        assert!(from_expected(None, None), "no sender declared = anyone");
        assert!(from_expected(None, Some("10.0.0.9:1".parse().unwrap())));
        assert!(from_expected(
            Some(ip),
            Some("10.0.0.5:40000".parse().unwrap())
        ));
        assert!(!from_expected(
            Some(ip),
            Some("10.0.0.6:40000".parse().unwrap())
        ));
        assert!(!from_expected(Some(ip), None));
        assert!(!from_expected(
            Some(ip),
            Some("[::ffff:10.0.0.5]:1".parse().unwrap())
        ));
    }

    /// vstack#47 over real sockets: a host other than the declared sender fills nothing. Its
    /// datagrams are counted as `foreign_sender` only, it becomes no report target, it gets no
    /// datagram back and it does not lock the hold; the declared host's datagrams are taken.
    #[test]
    fn a_foreign_sender_is_dropped_counted_and_never_answered() {
        let mut cfg = ReceiverConfig::new("127.0.0.1:0".parse().unwrap());
        cfg.sender = Some("127.0.0.2".parse().unwrap());
        cfg.window = Duration::from_millis(100);
        let mut rx = JxsReceiver::bind(cfg).unwrap();
        let to = rx.local_addr().unwrap();
        let foreign = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let declared = std::net::UdpSocket::bind("127.0.0.2:0").unwrap();
        foreign
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let frame = |tc: u64| {
            (0..3u8)
                .map(|i| {
                    let mut buf = Vec::new();
                    jxs_link::build_slice_datagrams(
                        PacketHeader {
                            camera_id: 100,
                            timecode_100ns: tc,
                            slice_index: i,
                            slice_count: 3,
                            offset: 0,
                            slice_len: 0,
                        },
                        &[7u8; 100],
                        &mut buf,
                    )
                    .unwrap();
                    buf
                })
                .collect::<Vec<_>>()
        };
        let run = |rx: &mut JxsReceiver, ms: u64| {
            let mut lines = Vec::new();
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(ms) {
                let _ = rx.poll(Duration::from_millis(5));
                lines.extend(rx.take_window_line());
            }
            lines
        };
        for d in frame(500).iter().chain(&frame(1_000)) {
            foreign.send_to(d, to).unwrap();
        }
        let lines = run(&mut rx, jxs_link::REPORT_PERIOD_MS + 100);
        let t = rx.totals();
        assert_eq!(
            (t.foreign_sender, t.datagrams, t.bytes, t.foreign),
            (6, 0, 0, 0),
            "counted as foreign_sender only"
        );
        assert_eq!((rx.sender(), rx.camera()), (None, None));
        assert!(
            foreign.recv(&mut [0u8; 64]).is_err(),
            "no report, no request"
        );
        assert_eq!(
            rx.set_hold_ms(20),
            Ok(()),
            "a foreign datagram does not lock the hold"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains(" foreign_sender=6 jumbo_dgrams=0 probes=0 left_out=- ")),
            "{lines:?}"
        );
        for d in frame(2_000) {
            declared.send_to(&d, to).unwrap();
        }
        run(&mut rx, 150);
        let t = rx.totals();
        assert_eq!((t.foreign_sender, t.datagrams, t.bytes), (6, 3, 300));
        assert_eq!(
            rx.sender().map(|a| a.ip()),
            Some("127.0.0.2".parse().unwrap())
        );
        assert_eq!(rx.camera(), Some(100));
    }

    /// vstack#47: declaring a sender at run time forgets what a refused host set (the report
    /// target and a learnt camera id), keeps both for the declared address; clearing it takes
    /// anyone again.
    #[test]
    fn declaring_a_sender_forgets_what_a_refused_host_set() {
        let mut rx =
            JxsReceiver::bind(ReceiverConfig::new("127.0.0.1:0".parse().unwrap())).unwrap();
        rx.core().sender = Some("10.0.0.6:4000".parse().unwrap());
        rx.core().camera = Some(100);
        rx.set_sender(Some("10.0.0.6".parse().unwrap()));
        assert_eq!(rx.sender(), Some("10.0.0.6:4000".parse().unwrap()), "kept");
        assert_eq!(rx.camera(), Some(100), "kept with its sender");
        rx.set_sender(Some("10.0.0.5".parse().unwrap()));
        assert_eq!(rx.sender(), None, "forgotten");
        assert_eq!(
            rx.camera(),
            None,
            "the camera the refused host locked is forgotten too"
        );
        assert_eq!(rx.config().sender, Some("10.0.0.5".parse().unwrap()));
        rx.core().sender = Some("10.0.0.7:4000".parse().unwrap());
        rx.core().camera = Some(100);
        rx.set_sender(None);
        assert_eq!(
            rx.sender(),
            Some("10.0.0.7:4000".parse().unwrap()),
            "anyone = kept"
        );
        assert_eq!(rx.camera(), Some(100));
        assert_eq!(rx.config().sender, None);
        // a camera learnt without a source address is no declared sender's either
        rx.core().sender = None;
        rx.set_sender(Some("10.0.0.5".parse().unwrap()));
        assert_eq!(rx.camera(), None);
        // a configured camera stays whatever the sender
        let mut cfg = ReceiverConfig::new("127.0.0.1:0".parse().unwrap());
        cfg.camera = Some(7);
        let mut rx = JxsReceiver::bind(cfg).unwrap();
        rx.core().sender = Some("10.0.0.6:4000".parse().unwrap());
        rx.set_sender(Some("10.0.0.5".parse().unwrap()));
        assert_eq!((rx.sender(), rx.camera()), (None, Some(7)));
    }

    /// vstack#52: the frame a receiver joins mid-way (here its slice 0 came before the open) is
    /// no loss on the path: its missing slices reach neither the window, nor the sender's report,
    /// nor the congestion meter. A later frame's real loss still counts.
    #[test]
    fn the_joined_first_frame_counts_no_lost_slices() {
        let mut rx =
            JxsReceiver::bind(ReceiverConfig::new("127.0.0.1:0".parse().unwrap())).unwrap();
        let to = rx.local_addr().unwrap();
        let tx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let send = |tc: u64, index: u8| {
            let mut buf = Vec::new();
            jxs_link::build_slice_datagrams(
                PacketHeader {
                    camera_id: 5,
                    timecode_100ns: tc,
                    slice_index: index,
                    slice_count: 3,
                    offset: 0,
                    slice_len: 0,
                },
                &[7u8; 100],
                &mut buf,
            )
            .unwrap();
            tx.send_to(&buf, to).unwrap();
        };
        let run = |rx: &mut JxsReceiver| {
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(100) {
                let _ = rx.poll(Duration::from_millis(5));
            }
        };
        let period_start = rx.core().last_report;
        // joined mid-frame: slice 0 of frame 500 went by before the receiver listened
        send(500, 1);
        send(500, 2);
        for i in 0..3 {
            send(1_000, i);
        }
        for i in 0..3 {
            send(1_500, i);
        }
        run(&mut rx);
        assert_eq!(rx.core().last_report, period_start, "one report period");
        assert_eq!(
            rx.totals().lost_slices,
            0,
            "the joined frame is no path loss"
        );
        // The test's slices carry no real codestream, so every frame is undecodable, and an
        // undecodable frame reports a loss of at least 1 to the sender. The joined one must add
        // nothing: 3 undecodable frames, 2 losses reported.
        assert_eq!(rx.totals().undecodable_frames, 3);
        assert_eq!(
            rx.core().take_report().lost_slices,
            2,
            "the sender hears of no loss for the joined frame"
        );
        // a real loss later still counts: frame 2000 misses slice 1, frame 2500 closes it
        send(2_000, 0);
        send(2_000, 2);
        for i in 0..3 {
            send(2_500, i);
        }
        run(&mut rx);
        assert_eq!(rx.totals().lost_slices, 1);
    }

    /// The congestion meter reads arrivals with the receiver's own wall steps taken out: a step
    /// moves neither the delay nor the span (the meter module's doc).
    #[test]
    fn a_wall_step_is_taken_out_of_the_meters_arrivals() {
        let mut rx =
            JxsReceiver::bind(ReceiverConfig::new("127.0.0.1:0".parse().unwrap())).unwrap();
        let to = rx.local_addr().unwrap();
        let tx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let send = |tc: u64, index: u8| {
            let mut buf = Vec::new();
            jxs_link::build_slice_datagrams(
                PacketHeader {
                    camera_id: 5,
                    timecode_100ns: tc,
                    slice_index: index,
                    slice_count: 3,
                    offset: 0,
                    slice_len: 0,
                },
                &[7u8; 100],
                &mut buf,
            )
            .unwrap();
            tx.send_to(&buf, to).unwrap();
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64
            / 100;
        // as if the wall clock had stepped 10 s forward since the receiver opened
        {
            let mut c = rx.core();
            c.wall_steps = c.wall_steps.stepped(100_000_000);
        }
        for k in 0..3u64 {
            for i in 0..3 {
                send(now + k * 333_333, i);
            }
        }
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(100) {
            let _ = rx.poll(Duration::from_millis(5));
        }
        let m = rx.core().meter.take();
        // arrivals minus the 10 s step: about 10 s early (the frames' wall arrival never stepped)
        let delay = m.delay_mean_us.expect("frames were noted");
        assert!((-10_500_000..-9_000_000).contains(&delay), "{m:?}");
        // the span is a difference of two stepped arrivals: the step cancels
        assert!(m.span_p50_us.expect("whole frames") < 1_000_000, "{m:?}");
    }

    /// vstack#52 review: a decodable joined frame with the decoder already open (here after a
    /// sender change flushed the assembler) is no loss and no codec sample: its concealed slice,
    /// its lateness and its decode time all stay out of the window and the sender's report.
    #[cfg(feature = "jxs")]
    #[test]
    fn a_decodable_joined_frame_after_a_flush_is_no_loss_and_never_late() {
        use svt_jpegxs_sys::{Encoder, EncoderSettings};
        let mut cfg = ReceiverConfig::new("127.0.0.1:0".parse().unwrap());
        cfg.window = Duration::from_millis(50);
        let mut rx = JxsReceiver::bind(cfg).unwrap();
        let to = rx.local_addr().unwrap();
        let tx = std::net::UdpSocket::bind("127.0.0.2:0").unwrap();
        let mut enc = Encoder::open(EncoderSettings::issue_1387(256, 64)).expect("encoder");
        let mut send = |tc: u64, skip: Option<usize>| {
            let mut packets: Vec<Vec<u8>> = Vec::new();
            enc.encode_frame(|_, b, _| packets.push(b.to_vec()))
                .expect("encode");
            let n = packets.len() as u8;
            for (i, p) in packets.iter().enumerate() {
                if Some(i) == skip {
                    continue;
                }
                if i + 1 == packets.len() {
                    // the last slice 30 ms after the rest: each frame's arrival spread is ~30 ms
                    std::thread::sleep(Duration::from_millis(30));
                }
                let mut buf = Vec::new();
                jxs_link::build_slice_datagrams(
                    PacketHeader {
                        camera_id: 5,
                        timecode_100ns: tc,
                        slice_index: i as u8,
                        slice_count: n,
                        offset: 0,
                        slice_len: 0,
                    },
                    p,
                    &mut buf,
                )
                .unwrap();
                // one slice is several datagrams, back to back in buf
                for d in buf.chunks(jxs_link::DATAGRAM_LEN) {
                    tx.send_to(d, to).unwrap();
                }
            }
        };
        let mut lines = Vec::new();
        let mut run = |rx: &mut JxsReceiver| {
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(150) {
                let _ = rx.poll(Duration::from_millis(5));
                lines.extend(rx.take_window_line());
            }
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64
            / 100;
        let step = 333_333;
        // Every frame is a few seconds old, so each is late, in timecode order. Two whole frames
        // open the decoder.
        let t0 = now - 30_000_000;
        send(t0, None);
        send(t0 + step, None);
        run(&mut rx);
        // a declared other host flushes the assembler, then ours is declared again (no flush)
        rx.set_sender(Some("127.0.0.3".parse().unwrap()));
        rx.set_sender(Some("127.0.0.2".parse().unwrap()));
        let _ = rx.core().take_report();
        let before = rx.totals();
        // the joined frame (late, slice 2 missing), then two whole frames that close it
        send(t0 + 2 * step, Some(2));
        send(t0 + 3 * step, None);
        send(t0 + 4 * step, None);
        run(&mut rx);
        let after = rx.totals();
        assert_eq!(after.lost_slices - before.lost_slices, 0, "no loss");
        assert_eq!(after.concealed_frames - before.concealed_frames, 0);
        assert_eq!(
            after.undecodable_frames - before.undecodable_frames,
            0,
            "it decoded"
        );
        let r = rx.core().take_report();
        // the two closing frames are late; the joined one is not counted
        assert_eq!((r.lost_slices, r.late_frames), (0, 2), "{r:?}");
        // a frame's first arrival is read from its timecode: ~3 s here (the frames are that old)
        let first: Vec<f64> = lines
            .iter()
            .filter_map(|l| l.split("first_arrival_ms_p50/max=").nth(1))
            .filter_map(|v| v.split(['/', ' ']).nth(1)?.parse().ok())
            .collect();
        assert!(!first.is_empty(), "{lines:?}");
        assert!(
            first.iter().all(|ms| (2_000.0..10_000.0).contains(ms)),
            "{first:?}"
        );
        // and a frame's spread from its first to its last arrival
        let spread: Vec<f64> = lines
            .iter()
            .filter_map(|l| l.split("spread_ms_p50/max=").nth(1))
            .filter_map(|v| v.split(['/', ' ']).nth(1)?.parse().ok())
            .collect();
        assert!(!spread.is_empty(), "{lines:?}");
        assert!(
            spread.iter().all(|ms| (20.0..1_000.0).contains(ms)),
            "{spread:?}"
        );
    }

    /// vstack#47 review: a sender declared while a refused host's frame is half in finishes that
    /// frame, so the declared host's camera is taken and nothing of it reads as malformed.
    #[test]
    fn a_sender_declared_mid_frame_takes_the_declared_camera() {
        let mut rx =
            JxsReceiver::bind(ReceiverConfig::new("127.0.0.1:0".parse().unwrap())).unwrap();
        let to = rx.local_addr().unwrap();
        let old = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let declared = std::net::UdpSocket::bind("127.0.0.2:0").unwrap();
        let send = |tx: &std::net::UdpSocket, camera_id: u8, tc: u64, index: u8| {
            let mut buf = Vec::new();
            jxs_link::build_slice_datagrams(
                PacketHeader {
                    camera_id,
                    timecode_100ns: tc,
                    slice_index: index,
                    slice_count: 3,
                    offset: 0,
                    slice_len: 0,
                },
                &[7u8; 100],
                &mut buf,
            )
            .unwrap();
            tx.send_to(&buf, to).unwrap();
        };
        let run = |rx: &mut JxsReceiver| {
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(100) {
                let _ = rx.poll(Duration::from_millis(5));
            }
        };
        let period_start = rx.core().last_report;
        // camera 9 from the old host: a whole frame, then one whose tail never comes (without a
        // hold nothing closes it until a newer frame of camera 9)
        for i in 0..3 {
            send(&old, 9, 500, i);
        }
        send(&old, 9, 1_000, 0);
        send(&old, 9, 1_000, 1);
        run(&mut rx);
        assert_eq!(rx.camera(), Some(9));
        rx.set_sender(Some("127.0.0.2".parse().unwrap()));
        let before = rx.totals();
        assert_eq!(
            before.lost_slices, 1,
            "the refused frame's missing tail, in the window"
        );
        run(&mut rx);
        // no report period ended in the meantime (it would have emptied the window this checks)
        assert_eq!(
            rx.core().last_report,
            period_start,
            "the test ran under one report period"
        );
        let r = rx.core().take_report();
        assert_eq!(
            (r.frames, r.lost_slices, r.last_timecode_100ns),
            (0, 0, 0),
            "nothing of the refused host reaches the declared sender's report"
        );
        assert_eq!(
            rx.core().meter.take(),
            crate::jxs_link::congestion_meter::CongestionSample::default(),
            "nor its congestion signal"
        );
        for i in 0..3 {
            send(&declared, 5, 2_000, i);
        }
        run(&mut rx);
        let t = rx.totals();
        assert_eq!(rx.camera(), Some(5));
        assert_eq!(
            t.malformed, before.malformed,
            "the declared camera is never malformed"
        );
        assert_eq!(t.bytes - before.bytes, 300);
        assert_eq!(
            rx.sender().map(|a| a.ip()),
            Some("127.0.0.2".parse().unwrap())
        );
    }

    /// vstack#47 review: a parity the refused host sent before the switch never repairs a
    /// datagram of the declared one, even of the same camera id and timecode.
    #[test]
    fn a_refused_hosts_parity_repairs_nothing_after_the_switch() {
        let mut rx =
            JxsReceiver::bind(ReceiverConfig::new("127.0.0.1:0".parse().unwrap())).unwrap();
        let to = rx.local_addr().unwrap();
        let old = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let declared = std::net::UdpSocket::bind("127.0.0.2:0").unwrap();
        let mut data = Vec::new();
        let mut par = Vec::new();
        jxs_link::build_slice_datagrams(
            PacketHeader {
                camera_id: 100,
                timecode_100ns: 1_000,
                slice_index: 0,
                slice_count: 1,
                offset: 0,
                slice_len: 0,
            },
            &[7u8; 4000],
            &mut data,
        )
        .unwrap();
        jxs_link::fec::build_parity(&data, &mut par);
        let ds: Vec<&[u8]> = data.chunks(jxs_link::DATAGRAM_LEN).collect();
        assert_eq!(ds.len(), 3);
        let run = |rx: &mut JxsReceiver| {
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(60) {
                let _ = rx.poll(Duration::from_millis(5));
            }
        };
        // datagram 0 is lost: the parity and datagram 1 wait for datagram 2 to rebuild it
        old.send_to(&par, to).unwrap();
        old.send_to(ds[1], to).unwrap();
        run(&mut rx);
        rx.set_sender(Some("127.0.0.2".parse().unwrap()));
        declared.send_to(ds[2], to).unwrap();
        run(&mut rx);
        let t = rx.totals();
        assert_eq!(t.datagrams, 3, "the parity and both datagrams came in");
        assert_eq!(t.fec_repaired, 0, "the refused host's parity is forgotten");
    }

    /// vstack#38: a request the socket refuses is counted and named, never lost silently.
    #[test]
    fn a_refused_request_is_counted_and_named() {
        let mut cfg = ReceiverConfig::new("127.0.0.1:0".parse().unwrap());
        cfg.hold_ms = 20;
        let mut rx = JxsReceiver::bind(cfg).unwrap();
        // port 0 is no destination: the kernel refuses the send at once
        rx.core().sender = Some("127.0.0.1:0".parse().unwrap());
        rx.core().requests.push(jxs_link::resend::ResendRequest {
            camera_id: 5,
            timecode_100ns: 1,
            wants: vec![jxs_link::resend::Want {
                slice_index: 0,
                whole: true,
                mask: 0,
            }],
        });
        rx.core().hold_step();
        assert_eq!(rx.totals().report_errors, 1);
        assert_eq!(rx.take_hold_stats().requests_sent, 0);
        assert!(rx
            .take_last_error()
            .is_some_and(|e| e.contains("resend request")));
    }

    /// vstack#38: each window counts its own frames of which nothing came.
    #[test]
    fn each_window_counts_its_own_skipped_frames() {
        let mut cfg = ReceiverConfig::new("127.0.0.1:0".parse().unwrap());
        cfg.window = Duration::from_millis(60);
        let mut rx = JxsReceiver::bind(cfg).unwrap();
        let tx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        tx.connect(rx.local_addr().unwrap()).unwrap();
        let step = 10_000_000 / jxs_link::JXS_FPS;
        let send = |k: u64| {
            let mut buf = Vec::new();
            jxs_link::build_slice_datagrams(
                PacketHeader {
                    camera_id: 5,
                    timecode_100ns: 1_000_000_000 + k * step,
                    slice_index: 0,
                    slice_count: 1,
                    offset: 0,
                    slice_len: 0,
                },
                &[7u8; 50],
                &mut buf,
            )
            .unwrap();
            tx.send(&buf).unwrap();
        };
        let window = |rx: &mut JxsReceiver| {
            let start = Instant::now();
            let mut lines = Vec::new();
            while start.elapsed() < Duration::from_millis(150) {
                let _ = rx.poll(Duration::from_millis(5));
                lines.extend(rx.take_window_line());
            }
            lines
        };
        send(0);
        send(3);
        let first = window(&mut rx);
        send(4);
        send(7);
        let second = window(&mut rx);
        let skipped = |lines: &[String]| -> u64 {
            lines
                .iter()
                .map(|l| {
                    let v = l.split(" frames_skipped=").nth(1).unwrap();
                    v.split(' ').next().unwrap().parse::<u64>().unwrap()
                })
                .sum()
        };
        assert_eq!(skipped(&first), 2, "{first:?}");
        assert_eq!(skipped(&second), 2, "{second:?}");
        assert_eq!(rx.take_hold_stats().frames_skipped, 4);
    }

    /// vstack#185: each window splits its own skipped frames by the sender's word, and only the taken
    /// camera's word counts.
    #[test]
    fn each_window_tells_its_own_frames_left_out_from_those_lost() {
        let mut cfg = ReceiverConfig::new("127.0.0.1:0".parse().unwrap());
        cfg.window = Duration::from_millis(60);
        let mut rx = JxsReceiver::bind(cfg).unwrap();
        let tx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        tx.connect(rx.local_addr().unwrap()).unwrap();
        let at = |k: u64| 1_000_000_000 + k * 10_000_000 / jxs_link::JXS_FPS;
        let state = |camera_id: u8, k: u64, sent: u32| {
            jxs_link::SenderState {
                camera_id,
                signal: Some(camera_id == 5),
                sent,
                first_100ns: at(0),
                timecode_100ns: at(k),
            }
            .encode()
        };
        // the picture of slot `k`, the sender's `sent`th, and its state
        let send = |k: u64, sent: u32| {
            let header = PacketHeader {
                camera_id: 5,
                timecode_100ns: at(k),
                slice_index: 0,
                slice_count: 1,
                offset: 0,
                slice_len: 0,
            };
            let mut buf = Vec::new();
            jxs_link::build_slice_datagrams(header, &[7u8; 50], &mut buf).unwrap();
            tx.send(&buf).unwrap();
            tx.send(&state(5, k, sent)).unwrap();
        };
        let window = |rx: &mut JxsReceiver| {
            let start = Instant::now();
            let mut sums = [0u64; 5];
            let mut signal = String::new();
            while start.elapsed() < Duration::from_millis(150) {
                let _ = rx.poll(Duration::from_millis(5));
                let Some(line) = rx.take_window_line() else {
                    continue;
                };
                let field = |name: &str| {
                    let v = line.split(&format!(" {name}=")).nth(1).unwrap();
                    v.split(' ').next().unwrap().to_string()
                };
                let names = [
                    "left_out",
                    "lost_whole",
                    "frames_skipped",
                    "foreign",
                    "malformed",
                ];
                for (sum, name) in sums.iter_mut().zip(names) {
                    *sum += field(name).parse::<u64>().unwrap_or(0);
                }
                signal = field("signal");
            }
            (sums, signal)
        };
        // before the first picture there is no camera it could be about
        tx.send(&state(6, 0, 1)).unwrap();
        assert_eq!(window(&mut rx), ([0; 5], "-".to_string()));
        // slot 2 left out, slot 4 lost
        for (k, sent) in [(0, 1), (1, 2), (3, 3), (5, 5), (6, 6)] {
            send(k, sent);
        }
        assert_eq!(window(&mut rx), ([1, 1, 2, 0, 0], "yes".to_string()));
        // slots 8 and 9 left out; another camera's word and a cut one change nothing
        send(7, 7);
        send(10, 8);
        tx.send(&state(6, 11, 90)).unwrap();
        tx.send(&state(5, 11, 90)[..20]).unwrap();
        send(11, 9);
        assert_eq!(window(&mut rx), ([2, 0, 2, 1, 1], "yes".to_string()));
        assert_eq!(
            rx.take_hold_stats().sender,
            Some(jxs_link::SenderSays {
                left_out: 3,
                lost: 1,
                signal: Some(true),
            })
        );
    }
}
