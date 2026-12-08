//! Issue 1387 slice 2 -- the ONE JPEG XS receive loop: socket -> [`FrameAssembler`] ->
//! [`DecodeSink`] -> decoded frames, the per-window statistics and the receiver report back to
//! the sender (the automatic bpp's back channel).
//!
//! `jxs-recv-probe` and the strih OBS source (through `jxs/recv-ffi`, a C ABI over this type)
//! both run exactly this code, so the probe's measurements describe what OBS receives.
//!
//! [`JxsReceiver::poll`] blocks up to a timeout and returns the next decoded frame, borrowed
//! until the next call. Frames decoded faster than the caller polls queue up to
//! [`MAX_READY_FRAMES`]; past that the OLDEST is dropped and counted (`dropped_unread`), so a slow
//! caller always gets the newest pictures. The socket is read only inside `poll`, so between two
//! polls the kernel receive buffer (`SO_RCVBUF`, capped by `net.core.rmem_max`) holds what
//! arrives; a caller that polls again within a frame never comes near it. A frame
//! the decoder gave up on never reaches the caller: it is counted (`undecodable_frames`) and
//! reported to the sender as a loss, exactly as the probe always did.

use std::collections::VecDeque;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::{realtime_100ns, DecodeSink, JxsRecvSocket};
use crate::jxs_link::congestion_meter::{CongestionMeter, WallSteps};
use crate::jxs_link::fec::{FecRepair, FEC_MAGIC};
use crate::jxs_link::{
    self, FrameAssembler, FrameReport, PacketHeader, PushOutcome, RecvWindow, ReportWindow,
};
use svt_jpegxs_sys::{ChromaFormat, YuvPlanes};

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
    /// Decoded frames dropped because the caller did not poll in time.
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

/// Filled by the decoder callback, drained by the loop (one thread; the lock is uncontended and
/// only makes the receiver `Send`).
#[derive(Default)]
struct Outbox {
    /// Every finished frame: its report, when it was decoded, whether it decoded, and whether it
    /// came through a decoder open from the whole frame (vstack #21).
    events: Vec<(FrameReport, i64, bool, bool)>,
    ready: VecDeque<DecodedFrame>,
    /// Plane buffers to reuse.
    pool: Vec<YuvPlanes>,
    dropped_unread: u64,
}

impl Outbox {
    fn take_planes(&mut self, w: u32, h: u32, chroma: ChromaFormat) -> YuvPlanes {
        while let Some(p) = self.pool.pop() {
            if p.width() == w && p.height() == h && p.chroma() == chroma {
                return p;
            }
        }
        YuvPlanes::with_chroma(w, h, chroma)
    }

    fn decoded(&mut self, r: &FrameReport, at: i64, p: &YuvPlanes) {
        let mut planes = self.take_planes(p.width(), p.height(), p.chroma());
        let (y, u, v) = planes.planes_mut();
        y.copy_from_slice(p.y());
        u.copy_from_slice(p.u());
        v.copy_from_slice(p.v());
        self.ready.push_back(DecodedFrame {
            camera_id: r.camera_id,
            timecode_100ns: r.timecode,
            lost_slices: r.lost_slices,
            first_arrival_100ns: r.first_arrival,
            last_arrival_100ns: r.last_arrival,
            decoded_at_100ns: at,
            planes,
        });
        while self.ready.len() > MAX_READY_FRAMES {
            if let Some(old) = self.ready.pop_front() {
                self.pool.push(old.planes);
                self.dropped_unread += 1;
            }
        }
    }
}

type Callback = Box<dyn FnMut(&FrameReport, Option<&YuvPlanes>, bool) + Send>;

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

/// One camera's JPEG XS receiver (see the module doc).
pub struct JxsReceiver {
    cfg: ReceiverConfig,
    sock: JxsRecvSocket,
    assembler: FrameAssembler,
    sink: DecodeSink<Callback>,
    out: Arc<Mutex<Outbox>>,
    camera: Option<u8>,
    sender: Option<SocketAddr>,
    report: ReportWindow,
    last_report: Instant,
    window: RecvWindow,
    window_start: Instant,
    window_line: Option<String>,
    totals: ReceiverTotals,
    timeout: Option<Duration>,
    current: Option<DecodedFrame>,
    /// The newest failed report send, handed out once by [`Self::take_last_error`].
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
    /// [`Self::take_hold_stats`] (vstack#38).
    requests_total: u64,
    max_missing_take: u32,
    /// The assembler's skipped frames at the window's start.
    skipped_start: u64,
    /// A datagram was received: the hold can no longer change ([`Self::set_hold_ms`]).
    started: bool,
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
    /// Frames of which no datagram came, since the receiver opened.
    pub frames_skipped: u64,
}

// The strih OBS source opens the receiver on one thread and polls it on another (jxs/recv-ffi's
// threading contract): it must stay `Send`.
const _: fn() = || {
    fn is_send<T: Send>() {}
    is_send::<JxsReceiver>();
};

fn lock(m: &Mutex<Outbox>) -> std::sync::MutexGuard<'_, Outbox> {
    // A panic while holding the lock leaves plain counters and buffers: keep using them.
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Hand one datagram (received or rebuilt by the FEC) to the assembler and count its outcome.
fn push_one(
    assembler: &mut FrameAssembler,
    sink: &mut DecodeSink<Callback>,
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

impl JxsReceiver {
    /// Bind the listening socket. Nothing is received until the first [`Self::poll`].
    pub fn bind(mut cfg: ReceiverConfig) -> std::io::Result<Self> {
        cfg.hold_ms = cfg.hold_ms.min(jxs_link::assembler::MAX_HOLD_MS);
        let sock = JxsRecvSocket::bind(cfg.listen)?;
        let out = Arc::new(Mutex::new(Outbox::default()));
        let sink_out = Arc::clone(&out);
        let callback: Callback = Box::new(move |report, planes, opened| {
            let at = realtime_100ns();
            let mut o = lock(&sink_out);
            o.events.push((*report, at, planes.is_some(), opened));
            if let Some(p) = planes {
                o.decoded(report, at, p);
            }
        });
        let now = Instant::now();
        Ok(Self {
            cfg,
            sock,
            assembler: assembler_for(&cfg),
            sink: DecodeSink::new(callback),
            out,
            camera: cfg.camera,
            sender: None,
            report: ReportWindow::default(),
            last_report: now,
            window: RecvWindow::default(),
            window_start: now,
            window_line: None,
            totals: ReceiverTotals::default(),
            timeout: None,
            current: None,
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
            started: false,
        })
    }

    /// vstack#38: set the reserve (ms, 0 = off, clamped to `MAX_HOLD_MS`). Only before the first
    /// datagram: the reserve never changes while frames flow (`Err` then, nothing changed).
    pub fn set_hold_ms(&mut self, hold_ms: u32) -> Result<(), &'static str> {
        if self.started {
            return Err("the reserve is fixed once the first datagram has come");
        }
        self.cfg.hold_ms = hold_ms.min(jxs_link::assembler::MAX_HOLD_MS);
        self.assembler = assembler_for(&self.cfg);
        Ok(())
    }

    /// vstack#38: the hold's counters, and the most datagrams one frame missed since the last
    /// take (taking restarts that maximum).
    pub fn take_hold_stats(&mut self) -> HoldStats {
        HoldStats {
            hold_ms: self.assembler.hold().map_or(0, |_| self.cfg.hold_ms),
            counts: self.assembler.hold_counts(),
            requests_sent: self.requests_total,
            max_missing_dgrams: std::mem::take(&mut self.max_missing_take),
            frames_skipped: self.assembler.frames_skipped(),
        }
    }

    /// vstack#38: what the hold did since the receiver opened (`None` = no hold).
    pub fn hold_counts(&self) -> Option<jxs_link::HoldCounts> {
        self.assembler.hold().map(|_| self.assembler.hold_counts())
    }

    /// The report the receiver has gathered since its last one, taken now (tests).
    #[cfg(test)]
    pub(crate) fn take_report(&mut self) -> jxs_link::ReceiverReport {
        self.report
            .take(self.camera.unwrap_or(0), self.cfg.max_bpp as u32)
    }

    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.sock.local_addr()
    }

    pub fn socket(&self) -> &JxsRecvSocket {
        &self.sock
    }

    pub fn config(&self) -> &ReceiverConfig {
        &self.cfg
    }

    /// Change the highest bpp this receiver takes (0 = no limit): the next report carries it. The
    /// socket, the decoder and the report sequence stay as they are, so the sender's auto bpp
    /// steps at once (a receiver cap) without a reopen.
    pub fn set_max_bpp(&mut self, max_bpp: u8) {
        self.cfg.max_bpp = max_bpp;
    }

    /// Change the bound past which a decoded frame counts as late in the report (ms after its
    /// timecode); the next report carries the new count.
    pub fn set_late_ms(&mut self, late_ms: f64) {
        self.cfg.late_ms = late_ms;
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
        self.link_mbps
    }

    /// The name of the interface the slices arrive on (`None` = none yet).
    pub fn link_iface(&self) -> Option<&str> {
        self.link_iface.as_ref().map(|(_, n)| n.as_str())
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

    /// vstack#47: take datagrams only from `sender` (any port; `None` = from anyone). Takes effect
    /// with the next datagram. What was learnt from a source the new setting refuses is
    /// forgotten: the report target (no report goes there any more) and, when no camera was
    /// configured, the camera id it locked, so the declared sender's own camera is taken next.
    /// The refused host's open frames are finished (their missing slices as lost in the window
    /// and, with a hold, as `too_late`) and its FEC groups dropped: an open slot of another
    /// camera would refuse every datagram of the declared one as malformed. What it put into the
    /// next report and the congestion meter is dropped too, so the declared sender never reacts
    /// to another host's losses or delays.
    pub fn set_sender(&mut self, sender: Option<Ipv4Addr>) {
        self.cfg.sender = sender;
        if !from_expected(sender, self.sender) {
            self.sender = None;
            self.camera = self.cfg.camera;
            self.assembler.flush(&mut self.sink);
            self.fec.forget();
            self.note_frames();
            // the report's seq moves on: the sender only skips a seq it has seen already
            let _ = self.report.take(0, 0);
            let _ = self.meter.take();
        }
    }

    /// The camera id being taken (`None` until the first datagram when none was configured).
    pub fn camera(&self) -> Option<u8> {
        self.camera
    }

    /// The address the taken camera's slices come from (the report goes there).
    pub fn sender(&self) -> Option<SocketAddr> {
        self.sender
    }

    /// The counters since the receiver opened, the current window included.
    pub fn totals(&self) -> ReceiverTotals {
        let mut t = self.totals;
        t.add_window(&self.window);
        t.header_changes = self.sink.header_changes;
        t.decoder_opens = self.sink.opens;
        t.dropped_unread = lock(&self.out).dropped_unread;
        t
    }

    /// The newest decoder error and the newest failed report send, each once.
    pub fn take_last_error(&mut self) -> Option<String> {
        let decoder = self.sink.last_error.take().map(|e| format!("decoder: {e}"));
        let report = self.report_error.take();
        match (decoder, report) {
            (Some(d), Some(r)) => Some(format!("{d}; {r}")),
            (d, r) => d.or(r),
        }
    }

    /// The status line of the last finished window (`jxs recv: fps= ...`), once.
    pub fn take_window_line(&mut self) -> Option<String> {
        self.window_line.take()
    }

    /// Receive until a decoded frame is ready or `timeout` has passed. `Ok(None)` = none in time.
    /// The frame is borrowed until the next call. Reports and the statistics window are kept
    /// on time while it waits.
    pub fn poll(&mut self, timeout: Duration) -> std::io::Result<Option<&DecodedFrame>> {
        if let Some(done) = self.current.take() {
            lock(&self.out).pool.push(done.planes);
        }
        let deadline = Instant::now() + timeout;
        // A zero timeout still receives once (a non-blocking caller must never starve).
        let mut received = false;
        loop {
            let next = lock(&self.out).ready.pop_front();
            if let Some(f) = next {
                self.current = Some(f);
                return Ok(self.current.as_ref());
            }
            let now = Instant::now();
            if now >= deadline && received {
                return Ok(None);
            }
            // a held frame's deadline, quiet timer or retry wakes the receiver on time (whole ms
            // up, so the socket timeout is not set anew for every nanosecond of drift)
            let hold_wake = self.assembler.next_wake_ns().map(|w| {
                let ns = w.saturating_sub(self.origin.elapsed().as_nanos() as u64);
                Duration::from_millis(ns.div_ceil(1_000_000))
            });
            let slice = deadline
                .saturating_duration_since(now)
                .min(RECV_SLICE)
                .min(hold_wake.unwrap_or(RECV_SLICE))
                .max(Duration::from_millis(1));
            if self.timeout != Some(slice) {
                self.sock.set_timeout(Some(slice))?;
                self.timeout = Some(slice);
            }
            self.receive_once()?;
            received = true;
        }
    }

    /// One `recvmmsg` batch, then the frame bookkeeping, the report and the window roll.
    fn receive_once(&mut self) -> std::io::Result<()> {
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
        self.answer_probes();
        self.hold_step();
        self.note_frames();
        self.maybe_report();
        self.maybe_roll_window();
        Ok(())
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

    fn note_frames(&mut self) {
        let events = std::mem::take(&mut lock(&self.out).events);
        let ms = |t: i64| t as f64 / 10_000.0;
        let steps = self.wall_steps.steps_100ns();
        for (r, decoded_at, ok, opened) in &events {
            let tc = r.timecode as i64;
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
                self.meter.note_frame(
                    r.timecode,
                    r.first_arrival - steps,
                    r.last_arrival - steps,
                    r.lost_slices,
                );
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
                self.report.note_frame(
                    lost,
                    r.timecode,
                    reports_late(latency_ms, self.late_bound_ms(), no_codec),
                    decode_us,
                );
            } else {
                self.window.undecodable_frames += 1;
                self.window.lost_slices += lost as u64;
                // a frame the decoder gave up on reached the screen as nothing: a loss, unless it
                // is the joined one, which never was whole on this receiver
                let loss = if r.joined { 0 } else { r.lost_slices.max(1) };
                self.report.note_frame(loss, r.timecode, false, None);
            }
        }
        // hand the (now empty) buffer back so the callback never reallocates it
        let mut events = events;
        events.clear();
        let mut o = lock(&self.out);
        if o.events.is_empty() {
            o.events = events;
        }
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

    fn maybe_roll_window(&mut self) {
        let el = self.window_start.elapsed();
        if el < self.cfg.window {
            return;
        }
        let skipped = self.assembler.frames_skipped();
        self.window.frames_skipped = skipped - std::mem::replace(&mut self.skipped_start, skipped);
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

#[cfg(test)]
mod tests {
    use super::*;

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
        rx.acks.push(("255.255.255.255:9".parse().unwrap(), ack));
        rx.answer_probes();
        assert_eq!((rx.totals().report_errors, rx.totals().probes), (1, 0));
        let err = rx.take_last_error().expect("the refusal is named");
        assert!(
            err.contains("jumbo probe answer to 255.255.255.255:9"),
            "{err}"
        );
        rx.acks.push(("127.0.0.1:9".parse().unwrap(), ack));
        rx.acks.push(("127.0.0.1:9".parse().unwrap(), ack));
        rx.answer_probes();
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
        for i in 0..5u8 {
            o.decoded(&report(i as u64), 0, &planes(i));
        }
        assert_eq!(o.ready.len(), MAX_READY_FRAMES);
        assert_eq!(o.dropped_unread, 2);
        let tcs: Vec<u64> = o.ready.iter().map(|f| f.timecode_100ns).collect();
        assert_eq!(tcs, [2, 3, 4], "the oldest go, the newest stay");
        assert_eq!(o.ready[0].planes.y()[0], 2, "each frame holds its own copy");
        // the 4th frame's drop pooled a buffer that the 5th frame took again
        assert_eq!(o.pool.len(), 1, "the dropped buffers are reused");
    }

    #[test]
    fn a_pooled_buffer_of_another_geometry_is_never_reused() {
        let mut o = Outbox::default();
        o.pool.push(YuvPlanes::new(32, 16));
        let p = o.take_planes(64, 16, ChromaFormat::Yuv422);
        assert_eq!((p.width(), p.height()), (64, 16));
        assert!(o.pool.is_empty(), "the stale buffer is dropped");
    }

    /// Issue 1387 slice 3: a 4:2:0 frame never lands in a pooled 4:2:2 buffer of the same size
    /// (its chroma planes are half as long).
    #[test]
    fn a_pooled_buffer_of_another_chroma_sampling_is_never_reused() {
        let mut o = Outbox::default();
        o.pool.push(YuvPlanes::new(64, 16));
        let p = o.take_planes(64, 16, ChromaFormat::Yuv420);
        assert_eq!(p.chroma(), ChromaFormat::Yuv420);
        assert_eq!(p.u().len(), 32 * 8);
        assert!(o.pool.is_empty());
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
        assert_eq!(rx.late_bound_ms(), 100.0);
        assert_eq!(rx.hold_counts(), None);
        cfg.hold_ms = 33;
        let rx = JxsReceiver::bind(cfg).unwrap();
        assert!((rx.late_bound_ms() - (100.0 + 33.333_334 + 33.0)).abs() < 1e-6);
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
                .any(|l| l.contains(" foreign_sender=6 jumbo_dgrams=0 probes=0 (issue 1387)")),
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
        rx.sender = Some("10.0.0.6:4000".parse().unwrap());
        rx.camera = Some(100);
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
        rx.sender = Some("10.0.0.7:4000".parse().unwrap());
        rx.camera = Some(100);
        rx.set_sender(None);
        assert_eq!(
            rx.sender(),
            Some("10.0.0.7:4000".parse().unwrap()),
            "anyone = kept"
        );
        assert_eq!(rx.camera(), Some(100));
        assert_eq!(rx.config().sender, None);
        // a camera learnt without a source address is no declared sender's either
        rx.sender = None;
        rx.set_sender(Some("10.0.0.5".parse().unwrap()));
        assert_eq!(rx.camera(), None);
        // a configured camera stays whatever the sender
        let mut cfg = ReceiverConfig::new("127.0.0.1:0".parse().unwrap());
        cfg.camera = Some(7);
        let mut rx = JxsReceiver::bind(cfg).unwrap();
        rx.sender = Some("10.0.0.6:4000".parse().unwrap());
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
        let period_start = rx.last_report;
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
        assert_eq!(rx.last_report, period_start, "one report period");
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
            rx.take_report().lost_slices,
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
        rx.wall_steps = rx.wall_steps.stepped(100_000_000);
        for k in 0..3u64 {
            for i in 0..3 {
                send(now + k * 333_333, i);
            }
        }
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(100) {
            let _ = rx.poll(Duration::from_millis(5));
        }
        let m = rx.meter.take();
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
        let _ = rx.take_report();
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
        let r = rx.take_report();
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
        let period_start = rx.last_report;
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
            rx.last_report, period_start,
            "the test ran under one report period"
        );
        let r = rx.take_report();
        assert_eq!(
            (r.frames, r.lost_slices, r.last_timecode_100ns),
            (0, 0, 0),
            "nothing of the refused host reaches the declared sender's report"
        );
        assert_eq!(
            rx.meter.take(),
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
        rx.sender = Some("127.0.0.1:0".parse().unwrap());
        rx.requests.push(jxs_link::resend::ResendRequest {
            camera_id: 5,
            timecode_100ns: 1,
            wants: vec![jxs_link::resend::Want {
                slice_index: 0,
                whole: true,
                mask: 0,
            }],
        });
        rx.hold_step();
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
}
