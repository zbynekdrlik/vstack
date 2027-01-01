//! Issue 1387: reassembly of JPEG XS link datagrams into frames, slice by slice.
//!
//! No jitter buffer (owner decision 6489239017): a packet is handed on the moment every packet
//! before it in the same frame is complete, so the decoder works slice by slice while the frame
//! is still arriving. A datagram that never comes is not waited for: the frame is FINALIZED, and
//! its missing packets are handed on as lost (the receiver conceals them from the previous frame),
//! when
//! - the next frame is complete (everything of the older frame should have arrived first), or
//! - a datagram of a third frame arrives while two are open (the oldest is given up).
//!
//! So a lost slice costs at most about one frame of delay for that frame, never a stall.
//! Datagrams of a frame may arrive in any order (UDP over one LAN hop does not reorder in
//! practice, the assembler still does not rely on it). One assembler serves ONE sender: a
//! datagram whose camera id differs from its frame's is refused (the receiver filters senders).
//!
//! Allocation-free once warm: two frame slots, their slice buffers reused by capacity.
//!
//! # Hold mode (vstack#38, opt-in per link)
//!
//! [`FrameAssembler::with_hold`] trades a FIXED reserve `R` for resends: a gap is waited for
//! until the frame's first datagram arrival + one frame interval (the frame's own arrival span:
//! the sender spreads a frame over up to 80 % of the interval, and a slow encode stretches it;
//! the vstack#38 bench saw 40 ms) + `R`, on the receiver's monotonic clock (never the timecode,
//! so a wall-clock step moves nothing), and the assembler keeps `ceil(R / interval) + 3` frame
//! slots. Meanwhile [`FrameAssembler::requests`] names what to ask the sender for again: a gap
//! behind a later slice (the slice's FEC parity had its chance), and every slice still missing
//! once a NEWER frame has started arriving (the sender sends frames in order: the older one's
//! tail is lost) or the frame has been quiet for `quiet_ns` (the stream's last frame). A pause
//! of the encoder is never a reason to ask: the bench showed a 2 ms quiet timer asking for
//! whole slices that were only not coded yet. A slice is asked at most
//! `rounds` times, `retry_ns` apart. At the deadline what is still missing is handed on as lost
//! and concealed exactly as without a hold. The "newer frame complete" give-up rule is off in
//! hold mode, but for the first frame after an open, a resync or a flush when it did not begin with
//! its first datagram: its beginning went by before the receiver listened, a sender does not resend
//! half a frame, and the whole ones behind it would wait for the whole of `R` (vstack#225). Nothing
//! of it is asked for. The slot count bounds the frames held. `R` never changes while running.

use super::resend::{ResendRequest, Want};
use super::sender_state::{intervals, SenderSays, SenderState, Told};
use super::{DatagramSize, PacketHeader};

/// A timecode this far BEHIND the last finished frame is a clock step back (the nightly
/// dantesync date step is ~200 ms, a sender restart on another clock), never a late datagram:
/// start over at once instead of dropping every frame as stale until the clock catches up. A
/// genuinely late datagram is at most about one frame old (the assembler holds two frames), and
/// 50 ms is three frames at 60 fps, 1.5 at 30.
pub const RESYNC_BACKWARD_100NS: u64 = 500_000;

/// What the receiver does with the reassembled stream.
pub trait SliceSink {
    /// One packet of frame `timecode`, in index order. `None` = lost: conceal it.
    fn packet(&mut self, timecode: u64, index: u8, count: u8, bytes: Option<&[u8]>);
    /// Every packet of the frame was handed on.
    fn frame_done(&mut self, report: &FrameReport);
    /// vstack#98: [`Self::packet`] for a received packet, with its own buffer (exactly the
    /// packet's bytes): the sink may keep it and hands back a buffer the assembler fills with the
    /// slice's next frame (any length; it only grows). The default borrows and hands the same
    /// buffer back, as before.
    fn packet_owned(&mut self, timecode: u64, index: u8, count: u8, bytes: Vec<u8>) -> Vec<u8> {
        self.packet(timecode, index, count, Some(&bytes));
        bytes
    }
}

/// One finished frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameReport {
    pub timecode: u64,
    pub camera_id: u8,
    pub slice_count: u8,
    pub lost_slices: u32,
    /// Receive time of the frame's first and last datagram (the caller's clock).
    pub first_arrival: i64,
    pub last_arrival: i64,
    /// vstack#38: the frame waited in the hold, for a datagram it asked for (recovered or not) or
    /// whole behind an older frame (vstack#225): its decode time includes that wait, so it is no
    /// codec sample.
    pub held: bool,
    /// vstack#38: the frame's datagrams that did not come with its own sending (after FEC):
    /// those still missing at its end plus those a resend brought. A slice of which nothing came
    /// counts the frame's mean datagrams per slice (at least 1): its size is unknown here.
    pub missing_dgrams: u32,
    /// The first frame after the assembler started or started over (open, resync, flush): the
    /// receiver may have joined it mid-frame, so its missing datagrams say nothing of the path.
    pub joined: bool,
    /// Hold mode: how much of its reserve the frame had left when it was handed on, until the moment
    /// at which the hold would have finished it anyway (0 = it was finished then). Its picture is in
    /// time for so long (vstack#225). `None` = no hold.
    pub reserve_left_ns: Option<u64>,
}

/// What became of one datagram.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushOutcome {
    Accepted,
    /// Already received.
    Duplicate,
    /// Belongs to a frame already finished or given up.
    Stale,
    /// Inconsistent with its own header or with its frame (vstack#58: on neither datagram size's
    /// grid, or on another grid than its slice's other datagrams).
    Malformed,
    /// A clock step back: the state was reset and the datagram accepted into a fresh frame.
    Resync,
}

#[derive(Debug, Default)]
struct Slice {
    data: Vec<u8>,
    len: usize,
    mask: u64,
    need: u64,
    seen: bool,
    /// vstack#58: the segment length of the grid the slice was cut on (its first datagram's).
    seg: usize,
    /// Hold mode: the datagrams asked for (or the whole slice), how often, and when last.
    asked: u64,
    asked_whole: bool,
    asks: u8,
    asked_at_ns: u64,
}

impl Slice {
    fn complete(&self) -> bool {
        self.seen && self.mask == self.need
    }
}

#[derive(Debug, Default)]
struct Slot {
    active: bool,
    finalized: bool,
    timecode: u64,
    camera_id: u8,
    count: usize,
    next: usize,
    complete: usize,
    lost: u32,
    first_arrival: i64,
    last_arrival: i64,
    /// Hold mode: the monotonic times of the frame's first and newest datagram.
    first_ns: u64,
    last_ns: u64,
    /// Datagrams a resend brought (vstack#38).
    recovered: u32,
    /// [`FrameReport::joined`].
    joined: bool,
    /// The datagram that claimed the slot was the very first of its frame.
    from_start: bool,
    slices: Vec<Slice>,
}

impl Slot {
    fn claim(&mut self, h: &PacketHeader, arrival: i64, now_ns: u64) {
        self.active = true;
        self.finalized = false;
        self.timecode = h.timecode_100ns;
        self.camera_id = h.camera_id;
        self.count = h.slice_count as usize;
        self.next = 0;
        self.complete = 0;
        self.lost = 0;
        self.first_arrival = arrival;
        self.last_arrival = arrival;
        self.first_ns = now_ns;
        self.last_ns = now_ns;
        self.recovered = 0;
        self.from_start = h.slice_index == 0 && h.offset == 0;
        if self.slices.len() < self.count {
            self.slices.resize_with(self.count, Slice::default);
        }
        for s in &mut self.slices[..self.count] {
            s.seen = false;
            s.mask = 0;
            s.len = 0;
            s.asked = 0;
            s.asked_whole = false;
            s.asks = 0;
            s.asked_at_ns = 0;
        }
    }

    fn all_complete(&self) -> bool {
        self.complete == self.count
    }

    /// Whether its beginning went by before the receiver listened. That can be the frame it joined
    /// at, and the oldest one while none is finished (`is_first`). Nobody completes such a frame: its
    /// half is too much for a resend (vstack#225).
    fn cut_short(&self, is_first: bool) -> bool {
        (self.joined || is_first) && !self.from_start
    }

    /// [`FrameReport::missing_dgrams`].
    fn missing_dgrams(&self) -> u32 {
        let slices = &self.slices[..self.count];
        let (mut seen, mut seen_dgrams, mut missing, mut unseen) = (0u32, 0u32, 0u32, 0u32);
        for c in slices {
            if c.seen {
                seen += 1;
                seen_dgrams += c.need.count_ones();
                missing += (c.need & !c.mask).count_ones();
            } else {
                unseen += 1;
            }
        }
        // a claimed frame has at least the slice its first datagram belongs to
        let per_slice = seen_dgrams.div_ceil(seen.max(1)).max(1);
        missing + unseen * per_slice + self.recovered
    }
}

/// The longest reserve a hold takes (a larger setting is clamped to it).
pub const MAX_HOLD_MS: u32 = 1000;

/// The hold of vstack#38 (module doc), fixed when the assembler is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HoldConfig {
    /// The reserve: a frame is finished at the latest `span_ns` + this after its first datagram.
    pub reserve_ns: u64,
    /// A frame's own arrival span (one frame interval).
    pub span_ns: u64,
    /// A frame missing data and quiet this long (with no newer frame) has lost its tail.
    pub quiet_ns: u64,
    /// The wait before a slice is asked for again.
    pub retry_ns: u64,
    /// How often a slice is asked for at most.
    pub rounds: u8,
    /// Frames held at once.
    pub slots: usize,
}

impl HoldConfig {
    /// The setting for a reserve of `reserve_ms` at `fps` frames a second: a one-interval span,
    /// a one-interval quiet timer, 3 ms between rounds, 2 rounds, `ceil(R / interval) + 3`
    /// frames held.
    pub fn new(reserve_ms: u32, fps: u32) -> Self {
        let reserve_ns = reserve_ms.min(MAX_HOLD_MS) as u64 * 1_000_000;
        let fps = fps.max(1) as u64;
        let interval_ns = 1_000_000_000_u64.div_ceil(fps);
        Self {
            reserve_ns,
            span_ns: interval_ns,
            quiet_ns: interval_ns,
            retry_ns: 3_000_000,
            rounds: 2,
            // ceil(R / interval) on whole numbers: R x fps / 1 s
            slots: (reserve_ns * fps).div_ceil(1_000_000_000) as usize + 3,
        }
    }

    /// When a frame whose first datagram came at `first_ns` is finished at the latest.
    pub fn deadline_ns(&self, first_ns: u64) -> u64 {
        first_ns + self.span_ns + self.reserve_ns
    }
}

/// What the hold did (vstack#38), counted since the assembler was made.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HoldCounts {
    /// Datagrams asked for the first time (a gap seen: the raw loss the FEC did not repair),
    /// and whole slices asked for the first time (their datagram count is unknown).
    pub asked_datagrams: u64,
    pub asked_slices: u64,
    /// Requests that asked again (a later round).
    pub repeated: u64,
    /// Datagrams that arrived after they were asked for (in time: the frame was still held).
    pub recovered: u64,
    /// Slices still missing at the deadline although asked for: concealed.
    pub too_late: u64,
}

/// The receiver's reassembly state for ONE sender.
#[derive(Debug)]
pub struct FrameAssembler {
    slots: Vec<Slot>,
    last_done: Option<u64>,
    /// The newest timecode a frame was claimed for, and the frames between claims of which no
    /// datagram came (vstack#38: a burst that takes a whole frame).
    newest_claimed: Option<u64>,
    frames_skipped: u64,
    /// vstack#185: which of those the sender left out, by its own word.
    told: Told,
    hold: Option<HoldConfig>,
    /// Hold mode: the monotonic time of the newest push or tick.
    now_ns: u64,
    counts: HoldCounts,
}

impl Default for FrameAssembler {
    fn default() -> Self {
        Self {
            slots: vec![Slot::default(), Slot::default()],
            last_done: None,
            newest_claimed: None,
            frames_skipped: 0,
            told: Told::default(),
            hold: None,
            now_ns: 0,
            counts: HoldCounts::default(),
        }
    }
}

fn segment_mask(size: DatagramSize, len: usize) -> u64 {
    let n = size.datagrams_of(len);
    if n >= 64 {
        u64::MAX
    } else {
        (1u64 << n) - 1
    }
}

impl FrameAssembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// An assembler that holds a frame for `hold` (vstack#38). A zero reserve is [`Self::new`].
    pub fn with_hold(hold: HoldConfig) -> Self {
        if hold.reserve_ns == 0 {
            return Self::new();
        }
        let mut a = Self::new();
        a.slots.resize_with(hold.slots.max(2), Slot::default);
        a.hold = Some(hold);
        a
    }

    /// The hold this assembler runs (`None` = none: today's rules).
    pub fn hold(&self) -> Option<HoldConfig> {
        self.hold
    }

    /// What the hold did so far.
    pub fn hold_counts(&self) -> HoldCounts {
        self.counts
    }

    /// Hold mode: the clock moved to `now_ns` (monotonic): finish every frame past its deadline.
    pub fn tick(&mut self, now_ns: u64, sink: &mut impl SliceSink) {
        if self.hold.is_some() {
            self.now_ns = self.now_ns.max(now_ns);
            self.deliver(sink);
        }
    }

    /// Hold mode: when the next deadline, quiet timer or retry falls due (`None` = nothing held).
    pub fn next_wake_ns(&self) -> Option<u64> {
        let hold = self.hold?;
        let now = self.now_ns;
        self.slots
            .iter()
            .filter(|s| s.active && !s.all_complete())
            .flat_map(|s| {
                let retry = s.slices[..s.count]
                    .iter()
                    .filter(|c| c.asks > 0 && c.asks < hold.rounds && !c.complete())
                    .map(|c| c.asked_at_ns + hold.retry_ns)
                    .min();
                [
                    Some(hold.deadline_ns(s.first_ns)),
                    Some(s.last_ns + hold.quiet_ns),
                    retry,
                ]
            })
            .flatten()
            // a time already passed was acted on (`requests`), or waits behind the oldest frame
            // (`deliver` finishes in order): never a reason to wake again at once
            .filter(|&w| w > now)
            .min()
    }

    /// Hold mode: the requests due at `now_ns`, one per frame, appended to `out`. Each named
    /// slice counts as asked (once per round).
    pub fn requests(&mut self, now_ns: u64, out: &mut Vec<ResendRequest>) {
        let Some(hold) = self.hold else { return };
        self.now_ns = self.now_ns.max(now_ns);
        let now = self.now_ns;
        let newest_tc = self
            .slots
            .iter()
            .filter(|s| s.active)
            .map(|s| s.timecode)
            .max();
        let first = self.oldest().filter(|_| self.last_done.is_none());
        for (i, slot) in self.slots.iter_mut().enumerate().filter(|(_, s)| s.active) {
            if slot.cut_short(first == Some(i)) {
                continue;
            }
            // a newer frame arriving ends this one's sending; quiet is the last frame's fallback
            let quiet =
                newest_tc.is_some_and(|t| t > slot.timecode) || now >= slot.last_ns + hold.quiet_ns;
            // the newest slice anything arrived for; a gap before it is no reordering on a LAN
            let newest = slot.slices[..slot.count].iter().rposition(|c| c.seen);
            let mut wants = Vec::new();
            for (i, c) in slot.slices[..slot.count].iter_mut().enumerate() {
                if c.complete() || c.asks >= hold.rounds {
                    continue;
                }
                if c.asks > 0 {
                    // asked before: due again on its retry time alone (a resend that arrived
                    // since must not hide the rest of the slice behind the quiet timer)
                    if now < c.asked_at_ns + hold.retry_ns {
                        continue;
                    }
                } else if !(newest.is_some_and(|n| i < n) || quiet) {
                    continue;
                }
                let missing = if c.seen { c.need & !c.mask } else { 0 };
                if c.asks == 0 {
                    if c.seen {
                        self.counts.asked_datagrams += missing.count_ones() as u64;
                    } else {
                        self.counts.asked_slices += 1;
                    }
                } else {
                    self.counts.repeated += 1;
                }
                c.asks += 1;
                c.asked_at_ns = now;
                c.asked |= missing;
                c.asked_whole |= !c.seen;
                wants.push(Want {
                    slice_index: i as u8,
                    whole: !c.seen,
                    mask: missing,
                });
            }
            for chunk in wants.chunks(super::resend::MAX_ENTRIES) {
                out.push(ResendRequest {
                    camera_id: slot.camera_id,
                    timecode_100ns: slot.timecode,
                    wants: chunk.to_vec(),
                });
            }
        }
    }

    /// Finish every open frame (its missing packets as lost, so a sink that already took part of
    /// it sees the frame end) and forget the timecode history (a resync).
    pub fn flush(&mut self, sink: &mut impl SliceSink) {
        for s in &mut self.slots {
            if s.active {
                s.finalized = true;
            }
        }
        self.deliver(sink);
        self.last_done = None;
        self.newest_claimed = None;
        self.told.start_over();
    }

    /// Frames of which no datagram came, since the assembler was made: a claimed timecode more
    /// than one 30 fps interval past the newest one before it. A sender's own skipped frame
    /// (`dropped_busy`) counts too: [`Self::sender_says`] tells it from a frame lost whole.
    pub fn frames_skipped(&self) -> u64 {
        self.frames_skipped
    }

    /// The sender's state after one of its pictures (vstack#185).
    pub fn on_sender_state(&mut self, s: SenderState) {
        // before the first picture there is no gap it could tell
        if self.newest_claimed.is_some() {
            self.told.on_state(s);
        }
    }

    /// Which of the skipped frames the sender left out itself, and whether its camera has a signal
    /// (vstack#185; `None` = the sender does not say it).
    pub fn sender_says(&self) -> Option<SenderSays> {
        self.told.says()
    }

    /// Take one datagram's payload (the bytes after the header) received at `arrival` (any
    /// clock; it is only copied into [`FrameReport`]). Hands every packet that became
    /// deliverable to `sink`.
    pub fn push(
        &mut self,
        h: &PacketHeader,
        payload: &[u8],
        arrival: i64,
        sink: &mut impl SliceSink,
    ) -> PushOutcome {
        let now = self.now_ns;
        self.push_at(h, payload, arrival, now, sink)
    }

    /// [`Self::push`] at the monotonic time `now_ns` (hold mode reads it; without a hold it is
    /// only kept).
    pub fn push_at(
        &mut self,
        h: &PacketHeader,
        payload: &[u8],
        arrival: i64,
        now_ns: u64,
        sink: &mut impl SliceSink,
    ) -> PushOutcome {
        self.now_ns = self.now_ns.max(now_ns);
        let offset = h.offset as usize;
        let slice_len = h.slice_len as usize;
        // vstack#58: the datagram's own size, read from its offset and length
        let Some(grid) = DatagramSize::grid_of(offset, payload.len(), slice_len) else {
            return PushOutcome::Malformed;
        };
        let seg = grid.segment_data();

        let mut outcome = PushOutcome::Accepted;
        if let Some(done) = self.last_done {
            if h.timecode_100ns <= done {
                if done - h.timecode_100ns > RESYNC_BACKWARD_100NS {
                    self.flush(sink);
                    outcome = PushOutcome::Resync;
                } else {
                    return PushOutcome::Stale;
                }
            }
        }

        // One sender per assembler: a datagram of another camera never claims a slot (which
        // could give up this sender's oldest frame) nor joins a frame.
        if self
            .slots
            .iter()
            .any(|s| s.active && s.camera_id != h.camera_id)
        {
            return PushOutcome::Malformed;
        }

        let slot_ix = match self.find(h.timecode_100ns) {
            Some(i) => i,
            None => match self.claim_for(h, arrival, sink) {
                Some(i) => i,
                None => return PushOutcome::Stale,
            },
        };
        let slot = &mut self.slots[slot_ix];
        // Every camera stamps the same genlock grid: a datagram of another sender with the same
        // timecode must never complete this frame.
        if h.slice_count as usize != slot.count || h.camera_id != slot.camera_id {
            return PushOutcome::Malformed;
        }
        let s = &mut slot.slices[h.slice_index as usize];
        if !s.seen {
            s.seen = true;
            s.len = slice_len;
            s.seg = seg;
            s.need = segment_mask(grid, slice_len);
            s.mask = 0;
            // vstack#98: grow only (zero-filling only what the buffer grows by, never the whole
            // slice each frame): every byte below `slice_len` is written by its datagram before
            // the slice is complete, and only a complete slice is delivered
            s.data.resize(s.data.len().max(slice_len), 0);
        } else if s.len != slice_len || s.seg != seg {
            // another length, or the other grid (a slice of up to 1456 bytes always reads as
            // 1472: the same single datagram on both)
            return PushOutcome::Malformed;
        }
        let bit = 1u64 << (offset / seg);
        if s.mask & bit != 0 {
            return PushOutcome::Duplicate;
        }
        let asked = s.asked_whole || s.asked & bit != 0;
        if asked {
            self.counts.recovered += 1;
            slot.recovered += 1;
        }
        s.data[offset..offset + payload.len()].copy_from_slice(payload);
        s.mask |= bit;
        if s.mask == s.need {
            slot.complete += 1;
        }
        // a recovered datagram is no arrival of the frame's own sending: its first -> last
        // span stays the path's (the congestion signal reads it)
        if !asked {
            slot.last_arrival = arrival;
        }
        slot.last_ns = self.now_ns;
        self.deliver(sink);
        outcome
    }

    fn find(&self, timecode: u64) -> Option<usize> {
        self.slots
            .iter()
            .position(|s| s.active && s.timecode == timecode)
    }

    fn oldest(&self) -> Option<usize> {
        // the first of equal timecodes, as the two-slot rule always picked slot 0 on a tie
        let mut best: Option<usize> = None;
        for (i, s) in self.slots.iter().enumerate() {
            if s.active && best.is_none_or(|b| s.timecode < self.slots[b].timecode) {
                best = Some(i);
            }
        }
        best
    }

    /// A slot for a new frame; when both are open, the oldest is given up first (if the new
    /// frame is newer than it, else the datagram is stale).
    fn claim_for(
        &mut self,
        h: &PacketHeader,
        arrival: i64,
        sink: &mut impl SliceSink,
    ) -> Option<usize> {
        let now = self.now_ns;
        let joined = self.last_done.is_none() && !self.slots.iter().any(|s| s.active);
        let tc = h.timecode_100ns;
        if let Some(prev) = self.newest_claimed {
            self.frames_skipped += intervals(prev, tc).saturating_sub(1);
        }
        self.told.came(tc);
        self.newest_claimed = Some(self.newest_claimed.map_or(tc, |p| p.max(tc)));
        if let Some(free) = self.slots.iter().position(|s| !s.active) {
            self.slots[free].claim(h, arrival, now);
            self.slots[free].joined = joined;
            return Some(free);
        }
        let old = self.oldest()?;
        if h.timecode_100ns < self.slots[old].timecode {
            return None;
        }
        self.slots[old].finalized = true;
        self.deliver(sink);
        let free = self.slots.iter().position(|s| !s.active)?;
        self.slots[free].claim(h, arrival, now);
        self.slots[free].joined = false;
        Some(free)
    }

    fn deliver(&mut self, sink: &mut impl SliceSink) {
        // every turn returns or finishes one frame (frees its slot): at most one turn per slot
        // (bounded so a wrong `oldest` can never spin, vstack#38 CI: an endless turn grew the
        // sink's frame list until the runner ran out of memory)
        for _ in 0..self.slots.len() {
            let Some(old) = self.oldest() else {
                return;
            };
            // The first frame delivered after an open or a resync is joined too, even when a
            // straggler of it claimed its slot after the frame that was first claimed: its
            // start also went by before the receiver listened (vstack#52).
            let joined = self.slots[old].joined || self.last_done.is_none();
            let due_ns = self.hold.map(|h| h.deadline_ns(self.slots[old].first_ns));
            // held until its deadline, never given up for a newer frame
            let waits = due_ns.is_some() && !self.slots[old].cut_short(self.last_done.is_none());
            let newer_complete = || {
                let mut others = self.slots.iter().enumerate().filter(|(i, _)| *i != old);
                others.any(|(_, s)| s.active && s.all_complete())
            };
            if due_ns.is_some_and(|due| self.now_ns >= due) || (!waits && newer_complete()) {
                // At its deadline, or the newer frame is all here: what it still lacks is lost.
                self.slots[old].finalized = true;
            }
            let slot = &mut self.slots[old];
            while slot.next < slot.count {
                let i = slot.next;
                let s = &mut slot.slices[i];
                if s.complete() {
                    // vstack#98: the slice's buffer itself goes on, no copy; the sink hands one
                    // back for the slice's next frame
                    let mut bytes = std::mem::take(&mut s.data);
                    bytes.truncate(s.len);
                    s.data = sink.packet_owned(slot.timecode, i as u8, slot.count as u8, bytes);
                } else if slot.finalized {
                    slot.lost += 1;
                    if s.asks > 0 {
                        self.counts.too_late += 1;
                    }
                    sink.packet(slot.timecode, i as u8, slot.count as u8, None);
                } else {
                    break;
                }
                slot.next += 1;
            }
            if slot.next < slot.count {
                return;
            }
            let report = FrameReport {
                timecode: slot.timecode,
                camera_id: slot.camera_id,
                slice_count: slot.count as u8,
                lost_slices: slot.lost,
                first_arrival: slot.first_arrival,
                last_arrival: slot.last_arrival,
                held: due_ns.is_some()
                    && (slot.slices[..slot.count].iter().any(|c| c.asks > 0)
                        || slot.last_ns < self.now_ns),
                missing_dgrams: slot.missing_dgrams(),
                joined,
                reserve_left_ns: due_ns.map(|due| due.saturating_sub(self.now_ns)),
            };
            slot.active = false;
            self.last_done = Some(report.timecode);
            sink.frame_done(&report);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        build_slice_datagrams, split_gro, PacketHeader, DATAGRAM_LEN, HEADER_LEN, SEGMENT_DATA_LEN,
    };
    use super::*;

    #[derive(Default)]
    struct Rec {
        events: Vec<(u64, u8, Option<Vec<u8>>)>,
        done: Vec<FrameReport>,
    }

    impl SliceSink for Rec {
        fn packet(&mut self, tc: u64, index: u8, _count: u8, bytes: Option<&[u8]>) {
            self.events.push((tc, index, bytes.map(<[u8]>::to_vec)));
        }
        fn frame_done(&mut self, r: &FrameReport) {
            self.done.push(*r);
        }
    }

    /// The datagrams of one frame: packet i is `sizes[i]` bytes of value `i`.
    fn frame(tc: u64, sizes: &[usize]) -> Vec<Vec<Vec<u8>>> {
        let mut out = Vec::new();
        for (i, &n) in sizes.iter().enumerate() {
            let base = PacketHeader {
                camera_id: 3,
                timecode_100ns: tc,
                slice_index: i as u8,
                slice_count: sizes.len() as u8,
                offset: 0,
                slice_len: 0,
            };
            let data = vec![i as u8 + 1; n];
            let mut buf = Vec::new();
            build_slice_datagrams(base, &data, &mut buf).unwrap();
            out.push(
                split_gro(&buf, Some(DATAGRAM_LEN))
                    .map(<[u8]>::to_vec)
                    .collect(),
            );
        }
        out
    }

    fn push(a: &mut FrameAssembler, d: &[u8], at: i64, r: &mut Rec) -> PushOutcome {
        let h = PacketHeader::decode(d).unwrap();
        a.push(&h, &d[HEADER_LEN..], at, r)
    }

    /// vstack#98: a sink that keeps the packets' own buffers and hands back the buffer it is
    /// given in `back` (garbage of any length).
    struct Owning {
        events: Vec<(u64, u8, Vec<u8>)>,
        back: Vec<Vec<u8>>,
        done: usize,
    }

    impl SliceSink for Owning {
        fn packet(&mut self, _tc: u64, _index: u8, _count: u8, bytes: Option<&[u8]>) {
            assert!(bytes.is_none(), "a received packet comes owned");
        }
        fn frame_done(&mut self, _r: &FrameReport) {
            self.done += 1;
        }
        fn packet_owned(&mut self, tc: u64, index: u8, _count: u8, bytes: Vec<u8>) -> Vec<u8> {
            self.events.push((tc, index, bytes));
            self.back.pop().unwrap_or_default()
        }
    }

    /// The slice's buffer goes on whole, exactly its bytes; the one handed back is refilled for
    /// the next frame whatever it held, longer or shorter, and no stale byte leaks into it.
    #[test]
    fn a_received_slice_goes_on_in_its_own_buffer_and_a_spare_comes_back() {
        let mut a = FrameAssembler::new();
        let mut sink = Owning {
            events: Vec::new(),
            // handed back after frame 1's two packets: a longer garbage buffer, a shorter one
            back: vec![vec![0xEE; 7], vec![0xDD; 9000]],
            done: 0,
        };
        let push_all = |a: &mut FrameAssembler, sink: &mut Owning, tc: u64, sizes: &[usize]| {
            for d in frame(tc, sizes).iter().flatten() {
                let h = PacketHeader::decode(d).unwrap();
                a.push(&h, &d[HEADER_LEN..], 1, sink);
            }
        };
        // frames of other lengths after each other: each slot's buffers are refilled from what
        // went back (garbage, longer and shorter) with no stale byte; the newest frame stays open
        let sizes: [&[usize]; 5] = [
            &[50, 3000],
            &[40, 2000],
            &[60, 4000],
            &[30, 1000],
            &[30, 1000],
        ];
        for (k, sz) in sizes.iter().enumerate() {
            push_all(&mut a, &mut sink, 1000 * (k as u64 + 1), sz);
        }
        let got: Vec<(u64, u8, usize, bool)> = sink
            .events
            .iter()
            .map(|(tc, i, b)| (*tc, *i, b.len(), b.iter().all(|x| *x == i + 1)))
            .collect();
        assert_eq!(
            got[..8],
            [
                (1000, 0, 50, true),
                (1000, 1, 3000, true),
                (2000, 0, 40, true),
                (2000, 1, 2000, true),
                (3000, 0, 60, true),
                (3000, 1, 4000, true),
                (4000, 0, 30, true),
                (4000, 1, 1000, true)
            ],
            "each packet exactly its own bytes, refilled buffers included"
        );
        assert!(sink.back.is_empty(), "the spares were taken");
    }

    #[test]
    fn an_in_order_frame_is_handed_on_slice_by_slice() {
        let f = frame(1000, &[50, 3000, 1456]);
        let (mut a, mut r) = (FrameAssembler::new(), Rec::default());
        for d in &f[0] {
            assert_eq!(push(&mut a, d, 1, &mut r), PushOutcome::Accepted);
        }
        // the header packet goes on before the slices arrive
        assert_eq!(r.events.len(), 1);
        assert_eq!(r.events[0], (1000, 0, Some(vec![1; 50])));
        push(&mut a, &f[1][0], 2, &mut r);
        push(&mut a, &f[1][1], 3, &mut r);
        assert_eq!(r.events.len(), 1, "slice 1 waits for its last datagram");
        push(&mut a, &f[1][2], 4, &mut r);
        assert_eq!(r.events[1], (1000, 1, Some(vec![2; 3000])));
        push(&mut a, &f[2][0], 5, &mut r);
        assert_eq!(r.events.len(), 3);
        assert_eq!(
            r.done,
            vec![FrameReport {
                timecode: 1000,
                camera_id: 3,
                slice_count: 3,
                lost_slices: 0,
                first_arrival: 1,
                last_arrival: 5,
                held: false,
                missing_dgrams: 0,
                joined: true,
                reserve_left_ns: None,
            }]
        );
    }

    #[test]
    fn reordered_datagrams_are_handed_on_in_index_order() {
        let f = frame(1000, &[20, 3000, 3000]);
        let mut all: Vec<Vec<u8>> = f.into_iter().flatten().collect();
        all.reverse();
        let (mut a, mut r) = (FrameAssembler::new(), Rec::default());
        for d in &all {
            push(&mut a, d, 0, &mut r);
        }
        let idx: Vec<u8> = r.events.iter().map(|e| e.1).collect();
        assert_eq!(idx, vec![0, 1, 2]);
        assert!(r.events.iter().all(|e| e.2.is_some()));
        assert_eq!(r.done.len(), 1);
    }

    #[test]
    fn a_lost_slice_is_handed_on_as_lost_once_the_next_frame_is_complete() {
        let f1 = frame(1000, &[20, 100, 100, 100]);
        let f2 = frame(1167, &[20, 100, 100, 100]);
        let (mut a, mut r) = (FrameAssembler::new(), Rec::default());
        for (i, s) in f1.iter().enumerate() {
            if i != 2 {
                push(&mut a, &s[0], 0, &mut r);
            }
        }
        assert!(
            r.done.is_empty(),
            "no jitter wait, but no early give-up either"
        );
        assert_eq!(r.events.len(), 2);
        for s in f2.iter().take(3) {
            push(&mut a, &s[0], 0, &mut r);
        }
        assert!(r.done.is_empty(), "frame 2 still incomplete");
        push(&mut a, &f2[3][0], 0, &mut r);
        assert_eq!(r.done.len(), 2);
        assert_eq!(r.done[0].lost_slices, 1);
        assert_eq!(r.done[1].lost_slices, 0);
        assert_eq!(r.events[2], (1000, 2, None));
        assert_eq!(r.events[3], (1000, 3, Some(vec![4; 100])));
    }

    #[test]
    fn a_third_frame_gives_up_the_oldest() {
        let f1 = frame(1000, &[20, 100]);
        let f2 = frame(1167, &[20, 100]);
        let f3 = frame(1333, &[20, 100]);
        let (mut a, mut r) = (FrameAssembler::new(), Rec::default());
        push(&mut a, &f1[0][0], 0, &mut r);
        push(&mut a, &f2[0][0], 0, &mut r);
        push(&mut a, &f3[0][0], 0, &mut r);
        assert_eq!(r.done.len(), 1);
        assert_eq!(r.done[0].timecode, 1000);
        assert_eq!(r.done[0].lost_slices, 1);
        // frame 1167 is now the oldest open frame; its late slice still completes it
        push(&mut a, &f2[1][0], 0, &mut r);
        assert_eq!(r.done.len(), 2);
        assert_eq!(r.done[1].lost_slices, 0);
    }

    #[test]
    fn duplicates_stale_and_malformed_datagrams_change_nothing() {
        let f1 = frame(5000, &[20, 100]);
        let (mut a, mut r) = (FrameAssembler::new(), Rec::default());
        push(&mut a, &f1[0][0], 0, &mut r);
        assert_eq!(push(&mut a, &f1[0][0], 0, &mut r), PushOutcome::Duplicate);
        push(&mut a, &f1[1][0], 0, &mut r);
        assert_eq!(r.done.len(), 1);
        assert_eq!(push(&mut a, &f1[1][0], 0, &mut r), PushOutcome::Stale);
        // an older frame than both open ones
        let late = frame(4000, &[20, 100]);
        assert_eq!(push(&mut a, &late[0][0], 0, &mut r), PushOutcome::Stale);
        // a payload shorter than the header says
        let d = &frame(6000, &[20, 100])[1][0];
        let h = PacketHeader::decode(d).unwrap();
        assert_eq!(
            a.push(&h, &d[HEADER_LEN..HEADER_LEN + 50], 0, &mut r),
            PushOutcome::Malformed
        );
        // a slice count that disagrees with the open frame
        let d0 = &frame(7000, &[20, 100])[0][0];
        push(&mut a, d0, 0, &mut r);
        let d1 = &frame(7000, &[20, 100, 100])[1][0];
        assert_eq!(push(&mut a, d1, 0, &mut r), PushOutcome::Malformed);
        assert_eq!(r.done.len(), 1);
    }

    #[test]
    fn a_clock_step_back_starts_over() {
        let (mut a, mut r) = (FrameAssembler::new(), Rec::default());
        let f = frame(100_000_000, &[20]);
        push(&mut a, &f[0][0], 0, &mut r);
        assert_eq!(r.done.len(), 1);
        let back = frame(100_000_000 - RESYNC_BACKWARD_100NS - 1, &[20]);
        assert_eq!(push(&mut a, &back[0][0], 0, &mut r), PushOutcome::Resync);
        assert_eq!(r.done.len(), 2);
    }

    /// vstack#185: a receiver that opens (or starts over) between a picture and its state counts no
    /// gap before its own first picture, so the state may tell none there.
    #[test]
    fn a_state_before_the_first_picture_is_not_taken() {
        let (mut a, mut r) = (FrameAssembler::new(), Rec::default());
        let tc = |k: u64| 900_000_000 + k * 10_000_000 / super::super::JXS_FPS;
        let state = |k: u64, sent: u32| SenderState {
            camera_id: 5,
            signal: None,
            sent,
            first_100ns: tc(0),
            timecode_100ns: tc(k),
        };
        a.on_sender_state(state(0, 1));
        assert_eq!(a.sender_says(), None);
        // slot 1 is lost
        push(&mut a, &frame(tc(2), &[20])[0][0], 0, &mut r);
        a.on_sender_state(state(2, 3));
        assert_eq!(a.sender_says(), Some(SenderSays::default()));
        assert_eq!(a.frames_skipped(), 0);
    }

    /// vstack#185: the sender's states end with its clock's step, or its later ones would all look
    /// overtaken until the clock is there again; the counts go on.
    #[test]
    fn a_clock_step_back_starts_the_senders_account_over() {
        let (mut a, mut r) = (FrameAssembler::new(), Rec::default());
        let step = 10_000_000 / super::super::JXS_FPS;
        let mut sent = 0;
        let mut picture = |a: &mut FrameAssembler, tc: u64| {
            sent += 1;
            push(a, &frame(tc, &[20])[0][0], 0, &mut r);
            a.on_sender_state(SenderState {
                camera_id: 5,
                signal: Some(true),
                sent,
                first_100ns: 900_000_000,
                timecode_100ns: tc,
            });
            a.sender_says().map(|s| (s.left_out, s.lost))
        };
        for k in [0, 1, 3, 4] {
            picture(&mut a, 900_000_000 + k * step);
        }
        assert_eq!(a.sender_says().map(|s| s.left_out), Some(1));
        // 10 s back; its first picture comes without its state
        let back = |k: u64| 800_000_000 + k * step;
        push(&mut a, &frame(back(0), &[20])[0][0], 0, &mut Rec::default());
        assert_eq!(a.sender_says(), None);
        assert_eq!(picture(&mut a, back(1)), Some((1, 0)));
        assert_eq!(picture(&mut a, back(3)), Some((2, 0)));
        assert_eq!(picture(&mut a, back(4)), Some((2, 0)));
        assert_eq!(a.frames_skipped(), 2);
    }

    #[test]
    fn a_resync_finishes_a_partly_handed_on_frame_first() {
        let (mut a, mut r) = (FrameAssembler::new(), Rec::default());
        let f = frame(100_000_000, &[20]);
        push(&mut a, &f[0][0], 0, &mut r);
        let open = frame(100_000_000 + 166_667, &[20, 100, 100]);
        push(&mut a, &open[0][0], 0, &mut r);
        assert_eq!(r.events.len(), 2, "the open frame's header went on");
        // a 200 ms step back (the nightly dantesync date step)
        let back = frame(100_000_000 - 2_000_000, &[20]);
        assert_eq!(push(&mut a, &back[0][0], 0, &mut r), PushOutcome::Resync);
        // the open frame was ended (its slices as lost) before the new epoch's frame
        assert_eq!(r.done.len(), 3);
        assert_eq!(r.done[1].timecode, 100_000_000 + 166_667);
        assert_eq!(r.done[1].lost_slices, 2);
        assert_eq!(r.done[2].timecode, 100_000_000 - 2_000_000);
    }

    #[test]
    fn a_step_back_inside_the_late_window_is_stale_not_a_resync() {
        let (mut a, mut r) = (FrameAssembler::new(), Rec::default());
        push(&mut a, &frame(100_000_000, &[20])[0][0], 0, &mut r);
        let late = frame(100_000_000 - RESYNC_BACKWARD_100NS, &[20]);
        assert_eq!(push(&mut a, &late[0][0], 0, &mut r), PushOutcome::Stale);
        assert_eq!(r.done.len(), 1);
    }

    #[test]
    fn another_camera_on_the_same_timecode_never_completes_the_frame() {
        let (mut a, mut r) = (FrameAssembler::new(), Rec::default());
        let mine = frame(5000, &[20, 100]);
        push(&mut a, &mine[0][0], 0, &mut r);
        let mut other = mine[1][0].clone();
        other[2] = 7; // camera id byte
        assert_eq!(push(&mut a, &other, 0, &mut r), PushOutcome::Malformed);
        // nor can another camera's NEW timecode claim a slot and give this frame up
        let mut third = frame(9000, &[20, 100])[0][0].clone();
        third[2] = 7;
        assert_eq!(push(&mut a, &third, 0, &mut r), PushOutcome::Malformed);
        let mut fourth = frame(9167, &[20, 100])[0][0].clone();
        fourth[2] = 7;
        assert_eq!(push(&mut a, &fourth, 0, &mut r), PushOutcome::Malformed);
        assert!(r.done.is_empty());
        push(&mut a, &mine[1][0], 0, &mut r);
        assert_eq!(r.done.len(), 1);
    }

    #[test]
    fn slots_reuse_their_buffers() {
        let (mut a, mut r) = (FrameAssembler::new(), Rec::default());
        for k in 0..4u64 {
            for s in frame(1000 + k * 167, &[20, 3000]) {
                for d in &s {
                    push(&mut a, d, 0, &mut r);
                }
            }
        }
        let caps: Vec<usize> = a.slots[0]
            .slices
            .iter()
            .map(|s| s.data.capacity())
            .collect();
        for s in frame(9000, &[20, 3000]) {
            for d in &s {
                push(&mut a, d, 0, &mut r);
            }
        }
        let after: Vec<usize> = a.slots[0]
            .slices
            .iter()
            .map(|s| s.data.capacity())
            .collect();
        assert_eq!(caps, after);
        assert_eq!(r.done.len(), 5);
    }

    // ---- vstack#38: hold mode ----

    const MS: u64 = 1_000_000;

    fn cfg() -> HoldConfig {
        HoldConfig::new(33, 30)
    }

    fn held() -> FrameAssembler {
        FrameAssembler::with_hold(cfg())
    }

    fn push_at(a: &mut FrameAssembler, d: &[u8], now: u64, r: &mut Rec) -> PushOutcome {
        let h = PacketHeader::decode(d).unwrap();
        // the wall arrival is deliberately nonsense: the hold reads only `now`
        a.push_at(&h, &d[HEADER_LEN..], -5, now, r)
    }

    /// Three slices of three datagrams each.
    fn three() -> [usize; 3] {
        let n = 2 * SEGMENT_DATA_LEN + 10;
        [n, n, n]
    }

    #[test]
    fn a_zero_reserve_is_todays_assembler() {
        let a = FrameAssembler::with_hold(HoldConfig::new(0, 30));
        assert_eq!(a.hold(), None);
        assert_eq!(a.slots.len(), 2);
        let mut a = a;
        let mut out = Vec::new();
        a.requests(10 * MS, &mut out);
        assert!(out.is_empty());
        assert_eq!(a.next_wake_ns(), None);
        // and tick changes nothing without a hold
        let mut r = Rec::default();
        let f = frame(100, &three());
        push_at(&mut a, &f[0][0], MS, &mut r);
        a.tick(u64::MAX / 2, &mut r);
        assert!(r.done.is_empty() && r.events.is_empty());
    }

    #[test]
    fn the_hold_spans_a_frame_interval_plus_its_reserve_in_frame_slots() {
        let h = cfg();
        assert_eq!(
            (
                h.reserve_ns,
                h.span_ns,
                h.quiet_ns,
                h.retry_ns,
                h.rounds,
                h.slots
            ),
            (33 * MS, 33_333_334, 33_333_334, 3 * MS, 2, 4)
        );
        assert_eq!(h.deadline_ns(MS), MS + 33_333_334 + 33 * MS);
        assert_eq!(HoldConfig::new(34, 30).slots, 5, "past one interval");
        assert_eq!(HoldConfig::new(100, 60).slots, 9, "exactly six intervals");
        assert_eq!(held().slots.len(), 4);
    }

    #[test]
    fn a_gap_is_asked_for_held_past_the_next_frame_and_recovered_whole() {
        let mut a = held();
        let mut r = Rec::default();
        let f = frame(100, &three());
        let g = frame(200, &three());
        push_at(&mut a, &f[0][0], MS, &mut r);
        push_at(&mut a, &f[0][1], MS, &mut r);
        push_at(&mut a, &f[0][2], MS, &mut r);
        // slice 1's first datagram is lost
        push_at(&mut a, &f[1][1], MS, &mut r);
        push_at(&mut a, &f[1][2], MS, &mut r);
        let mut out = Vec::new();
        a.requests(MS, &mut out);
        assert!(
            out.is_empty(),
            "slice 1 is the newest: its parity may still come"
        );
        for d in &f[2] {
            push_at(&mut a, d, 2 * MS, &mut r);
        }
        a.requests(2 * MS, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].timecode_100ns, 100);
        assert_eq!(out[0].camera_id, 3);
        assert_eq!(
            out[0].wants,
            vec![Want {
                slice_index: 1,
                whole: false,
                mask: 0b001
            }]
        );
        // asked once: not again within the retry wait
        out.clear();
        a.requests(4 * MS, &mut out);
        assert!(out.is_empty());
        // the next frame arrives whole: today's rule would conceal the gap now, the hold waits
        for s in &g {
            for d in s {
                push_at(&mut a, d, 40 * MS, &mut r);
            }
        }
        assert_eq!(r.events.len(), 1, "only slice 0 of the held frame is out");
        assert!(r.done.is_empty());
        // the resend arrives in time
        push_at(&mut a, &f[1][0], 40 * MS, &mut r);
        assert_eq!(r.done.len(), 2, "the held frame and the one behind it");
        assert_eq!(r.done[0].lost_slices, 0);
        assert!(r.events.iter().all(|e| e.2.is_some()));
        let c = a.hold_counts();
        assert_eq!((c.asked_datagrams, c.recovered, c.too_late), (1, 1, 0));
    }

    #[test]
    fn at_the_deadline_a_gap_is_concealed_and_counted_too_late() {
        let mut a = held();
        let mut r = Rec::default();
        let f = frame(100, &three());
        push_at(&mut a, &f[0][0], 10 * MS, &mut r);
        push_at(&mut a, &f[0][2], 10 * MS, &mut r);
        for d in f[1].iter().chain(&f[2]) {
            push_at(&mut a, d, 11 * MS, &mut r);
        }
        let mut out = Vec::new();
        a.requests(11 * MS, &mut out);
        assert_eq!(out[0].wants[0].mask, 0b010);
        let deadline = cfg().deadline_ns(10 * MS);
        assert_eq!(a.next_wake_ns(), Some(14 * MS), "the retry comes first");
        a.tick(deadline - 1, &mut r);
        assert!(r.done.is_empty(), "held until first arrival + span + R");
        a.tick(deadline, &mut r);
        assert_eq!(r.done.len(), 1);
        assert_eq!(r.done[0].lost_slices, 1);
        assert_eq!(r.events[0], (100, 0, None));
        assert_eq!(a.hold_counts().too_late, 1);
        assert_eq!(a.next_wake_ns(), None);
    }

    #[test]
    fn an_encoder_pause_asks_nothing_and_a_newer_frame_asks_for_the_lost_tail() {
        let mut a = held();
        let mut r = Rec::default();
        let f = frame(100, &three());
        for d in f[0].iter().chain(&f[1]) {
            push_at(&mut a, d, 5 * MS, &mut r);
        }
        let mut out = Vec::new();
        // a 20 ms pause of the encoder: slice 2 is only not coded yet
        a.requests(25 * MS, &mut out);
        assert!(out.is_empty(), "{out:?}");
        // the next frame starts: frame 100's slice 2 is lost
        let g = frame(200, &three());
        push_at(&mut a, &g[0][0], 34 * MS, &mut r);
        a.requests(34 * MS, &mut out);
        assert_eq!(
            out[0].wants,
            vec![Want {
                slice_index: 2,
                whole: true,
                mask: 0
            }]
        );
        assert_eq!(
            out.len(),
            1,
            "the newer frame is not asked: nothing newer than it"
        );
        out.clear();
        a.requests(37 * MS - 1, &mut out);
        assert!(out.is_empty());
        a.requests(37 * MS, &mut out);
        assert_eq!(out.len(), 1, "round 2");
        out.clear();
        a.requests(60 * MS, &mut out);
        assert!(out.is_empty(), "never a third round");
        let c = a.hold_counts();
        assert_eq!((c.asked_slices, c.repeated), (1, 1));
        // the whole slice comes back: every datagram of it is recovered
        for d in &f[2] {
            push_at(&mut a, d, 61 * MS, &mut r);
        }
        assert_eq!(r.done.len(), 1);
        assert_eq!(r.done[0].lost_slices, 0);
        assert_eq!(a.hold_counts().recovered, 3);
    }

    #[test]
    fn the_last_frame_asks_for_its_tail_once_quiet() {
        let mut a = held();
        let mut r = Rec::default();
        let f = frame(100, &three());
        for d in &f[0] {
            push_at(&mut a, d, 5 * MS, &mut r);
        }
        let quiet = 5 * MS + cfg().quiet_ns;
        let mut out = Vec::new();
        a.requests(quiet - 1, &mut out);
        assert!(out.is_empty());
        assert_eq!(a.next_wake_ns(), Some(quiet));
        a.requests(quiet, &mut out);
        assert_eq!(out[0].wants.len(), 2, "slices 1 and 2, whole");
    }

    #[test]
    fn frames_past_the_held_slots_give_the_oldest_up() {
        let mut a = held();
        let mut r = Rec::default();
        // five frames with a gap each: the fifth needs a slot, the first is given up
        for k in 0..5u64 {
            let f = frame(100 * (k + 1), &three());
            push_at(&mut a, &f[0][0], k * MS, &mut r);
        }
        assert_eq!(r.done.len(), 1);
        assert_eq!(r.done[0].timecode, 100);
        assert_eq!(r.done[0].lost_slices, 3);
        assert_eq!(
            a.hold_counts().too_late,
            0,
            "never asked: no resend came too late"
        );
        // the given-up frame's timers are gone: the next wake is frame 200's quiet time
        assert_eq!(a.next_wake_ns(), Some(MS + cfg().quiet_ns));
    }

    #[test]
    fn a_recovered_slice_and_a_slice_out_of_rounds_set_no_retry_wake() {
        let mut a = held();
        let mut r = Rec::default();
        let f = frame(100, &three());
        // slice 0 lacks its last datagram, slice 1 lacks its first; slice 2 arrives
        push_at(&mut a, &f[0][0], MS, &mut r);
        push_at(&mut a, &f[0][1], MS, &mut r);
        push_at(&mut a, &f[1][1], MS, &mut r);
        push_at(&mut a, &f[1][2], MS, &mut r);
        push_at(&mut a, &f[2][0], MS, &mut r);
        let mut out = Vec::new();
        a.requests(MS, &mut out);
        assert_eq!(out[0].wants.len(), 2);
        // slice 0 recovers: only slice 1's retry is left
        push_at(&mut a, &f[0][2], 2 * MS, &mut r);
        assert_eq!(a.next_wake_ns(), Some(4 * MS), "slice 1's retry");
        out.clear();
        a.requests(4 * MS, &mut out);
        assert_eq!(out[0].wants[0].slice_index, 1);
        // out of rounds: the next wake is the quiet timer, never a retry
        assert_eq!(a.next_wake_ns(), Some(2 * MS + cfg().quiet_ns));
    }

    #[test]
    fn an_asked_slice_is_asked_again_on_its_retry_alone_and_no_wake_lies_in_the_past() {
        let mut a = held();
        let mut r = Rec::default();
        let f = frame(100, &three());
        for d in &f[0] {
            push_at(&mut a, d, 5 * MS, &mut r);
        }
        let quiet = 5 * MS + cfg().quiet_ns;
        let mut out = Vec::new();
        a.requests(quiet, &mut out);
        assert_eq!(out[0].wants.len(), 2, "slices 1 and 2, whole");
        // nothing due now: every wake lies ahead
        assert!(a.next_wake_ns().is_some_and(|w| w > quiet));
        // slice 1 comes back, which makes the frame active again (not quiet)
        for d in &f[1] {
            push_at(&mut a, d, quiet + MS, &mut r);
        }
        out.clear();
        a.requests(quiet + 3 * MS, &mut out);
        assert_eq!(
            out[0].wants,
            vec![Want {
                slice_index: 2,
                whole: true,
                mask: 0
            }],
            "round 2 on its retry time, quiet or not"
        );
        assert!(a.next_wake_ns().is_some_and(|w| w > quiet + 3 * MS));
    }

    #[test]
    fn a_recovered_datagram_leaves_the_frames_span_and_marks_it_held() {
        let mut a = held();
        let mut r = Rec::default();
        let f = frame(100, &three());
        let h = |d: &[u8]| PacketHeader::decode(d).unwrap();
        a.push_at(&h(&f[0][0]), &f[0][0][HEADER_LEN..], 1_000, MS, &mut r);
        for d in f[0][2..].iter().chain(&f[1]).chain(&f[2]) {
            a.push_at(&h(d), &d[HEADER_LEN..], 2_000, MS, &mut r);
        }
        let mut out = Vec::new();
        a.requests(2 * MS, &mut out);
        assert_eq!(out[0].wants[0].mask, 0b010);
        // the resend arrives much later: the frame's own span stays 1_000 -> 2_000
        a.push_at(&h(&f[0][1]), &f[0][1][HEADER_LEN..], 90_000, 9 * MS, &mut r);
        assert_eq!(r.done.len(), 1);
        assert_eq!(
            (r.done[0].first_arrival, r.done[0].last_arrival),
            (1_000, 2_000)
        );
        assert!(r.done[0].held);
        // a frame nothing was asked for is not held
        let g = frame(200, &three());
        for d in g.iter().flatten() {
            push_at(&mut a, d, 40 * MS, &mut r);
        }
        assert!(!r.done[1].held);
    }

    #[test]
    fn a_reserve_past_a_second_is_clamped() {
        assert_eq!(
            HoldConfig::new(u32::MAX, 30),
            HoldConfig::new(MAX_HOLD_MS, 30)
        );
        assert_eq!(HoldConfig::new(MAX_HOLD_MS, 30).reserve_ns, 1_000_000_000);
        assert_eq!(HoldConfig::new(MAX_HOLD_MS + 1, 30).slots, 33);
    }

    #[test]
    fn a_frame_counts_what_did_not_come_with_its_own_sending() {
        // no hold: slice 0 lacks one datagram, slice 1 never came (the frame's mean: 3)
        let mut a = FrameAssembler::new();
        let mut r = Rec::default();
        let f = frame(100, &three());
        let g = frame(200, &three());
        push(&mut a, &f[0][0], 1, &mut r);
        push(&mut a, &f[0][2], 1, &mut r);
        for d in &f[2] {
            push(&mut a, d, 1, &mut r);
        }
        for d in g.iter().flatten() {
            push(&mut a, d, 2, &mut r);
        }
        assert_eq!(r.done[0].missing_dgrams, 1 + 3);
        assert_eq!(r.done[1].missing_dgrams, 0);
        // held: what a resend brought still counts as missed by the frame's own sending
        let mut a = held();
        let mut r = Rec::default();
        push_at(&mut a, &f[0][0], MS, &mut r);
        push_at(&mut a, &f[0][2], MS, &mut r);
        for d in f[1].iter().chain(&f[2]) {
            push_at(&mut a, d, MS, &mut r);
        }
        let mut out = Vec::new();
        a.requests(MS, &mut out);
        push_at(&mut a, &f[0][1], 2 * MS, &mut r);
        assert_eq!(r.done[0].lost_slices, 0);
        assert_eq!(r.done[0].missing_dgrams, 1);
        // a frame of which only one slice came counts one per missing slice
        let mut a = FrameAssembler::new();
        let mut r = Rec::default();
        push(&mut a, &f[1][0], 1, &mut r);
        a.flush(&mut r);
        assert_eq!(r.done[0].missing_dgrams, 2 + 3 + 3);
    }

    #[test]
    fn a_delivered_frames_timers_never_wake_the_receiver() {
        let mut a = held();
        let mut r = Rec::default();
        for d in frame(100, &three()).iter().flatten() {
            push_at(&mut a, d, MS, &mut r);
        }
        assert_eq!(r.done.len(), 1, "frame 100 is out, its slot free");
        let g = frame(200, &three());
        push_at(&mut a, &g[0][0], 5 * MS, &mut r);
        // frame 100's quiet time (1 ms + 33.3) would come first: it is no frame any more
        assert_eq!(a.next_wake_ns(), Some(5 * MS + cfg().quiet_ns));
    }

    /// vstack#52 review: a straggler of an older frame claims its slot after the first claimed
    /// frame, but is delivered first (oldest first): it is joined too, its missing slices went by
    /// before the receiver listened.
    #[test]
    fn the_first_frame_delivered_is_joined_even_when_claimed_second() {
        let step = 10_000_000 / super::super::JXS_FPS;
        let tc = |k: u64| 1_000_000_000 + k * step;
        let mut a = FrameAssembler::new();
        let mut r = Rec::default();
        // frame 1's last slice first, then a straggler of frame 0's last slice
        push(&mut a, &frame(tc(1), &three())[2][0], 1, &mut r);
        push(&mut a, &frame(tc(0), &three())[2][0], 1, &mut r);
        for k in [2u64, 3] {
            for d in frame(tc(k), &three()).iter().flatten() {
                push(&mut a, d, 1, &mut r);
            }
        }
        let done: Vec<(u64, bool)> = r.done.iter().map(|d| (d.timecode, d.joined)).collect();
        assert_eq!(
            done,
            vec![(tc(0), true), (tc(1), true), (tc(2), false), (tc(3), false)],
            "both frames that started before the receiver listened are joined"
        );
    }

    #[test]
    fn the_first_frame_is_joined_and_a_frame_lost_whole_is_skipped() {
        let step = 10_000_000 / super::super::JXS_FPS;
        let tc = |k: u64| 1_000_000_000 + k * step;
        let mut a = FrameAssembler::new();
        let mut r = Rec::default();
        // joined mid-frame: slices 0 and 1 of frame 0 never came
        push(&mut a, &frame(tc(0), &three())[2][0], 1, &mut r);
        for k in [1u64, 2, 5, 6] {
            for d in frame(tc(k), &three()).iter().flatten() {
                push(&mut a, d, 1, &mut r);
            }
        }
        let joined: Vec<bool> = r.done.iter().map(|d| d.joined).collect();
        assert_eq!(joined, vec![true, false, false, false, false]);
        assert_eq!(a.frames_skipped(), 2, "frames 3 and 4 never came");
        // a jittered stamp rounds to whole intervals: 1.6 is two (one frame skipped), 1.4 one
        let mut b = FrameAssembler::new();
        for t in [0, step * 16 / 10, step * 30 / 10] {
            for d in frame(tc(0) + t, &three()).iter().flatten() {
                push(&mut b, d, 1, &mut r);
            }
        }
        assert_eq!(b.frames_skipped(), 1);
        // a resync starts over: its first frame is joined again, its jump is no skipped frame
        a.flush(&mut r);
        for d in frame(tc(900), &three()).iter().flatten() {
            push(&mut a, d, 1, &mut r);
        }
        assert!(r.done.last().unwrap().joined);
        assert_eq!(a.frames_skipped(), 2);
    }

    #[test]
    fn a_frame_given_up_by_a_resync_never_wakes_the_receiver() {
        let mut a = held();
        let mut r = Rec::default();
        push_at(&mut a, &frame(100, &three())[0][0], MS, &mut r);
        assert!(a.next_wake_ns().is_some());
        a.flush(&mut r);
        assert_eq!(
            r.done.len(),
            1,
            "given up, its slot free but its slices incomplete"
        );
        assert_eq!(a.next_wake_ns(), None);
    }

    /// vstack#225: the reserve of the stream computers, and frames one grid slot apart that come whole.
    const LONG: u32 = 800;

    fn slot_tc(k: u64) -> u64 {
        1_000_000_000 + k * (10_000_000 / super::super::JXS_FPS)
    }

    /// The time at which the first datagram of frame `k` comes.
    fn slot_ns(k: u64) -> u64 {
        10 * MS + k * 1_000_000_000 / 30
    }

    /// Frame `k` without the slices `lost`.
    fn push_slot(a: &mut FrameAssembler, k: u64, lost: &[usize], r: &mut Rec) {
        for (i, s) in frame(slot_tc(k), &three()).iter().enumerate() {
            for d in s.iter().filter(|_| !lost.contains(&i)) {
                push_at(a, d, slot_ns(k), r);
            }
        }
    }

    fn frames_done(r: &Rec) -> Vec<u64> {
        let step = 10_000_000 / super::super::JXS_FPS;
        let of = |d: &FrameReport| (d.timecode - 1_000_000_000) / step;
        r.done.iter().map(of).collect()
    }

    /// vstack#225: nobody can complete a frame whose beginning went by before the receiver listened (a
    /// sender resends only a few datagrams of one frame), so it never holds up the whole ones.
    #[test]
    fn a_first_frame_joined_in_its_middle_is_not_waited_for() {
        let mut a = FrameAssembler::with_hold(HoldConfig::new(LONG, 30));
        let mut r = Rec::default();
        push_slot(&mut a, 0, &[0], &mut r);
        assert!(r.done.is_empty(), "the rest of it may still come");
        push_slot(&mut a, 1, &[], &mut r);
        assert_eq!(frames_done(&r), [0, 1]);
        assert_eq!((r.done[0].joined, r.done[0].lost_slices), (true, 1));
        // the same after a resync
        a.flush(&mut r);
        r.done.clear();
        push_slot(&mut a, 9, &[0, 1], &mut r);
        push_slot(&mut a, 10, &[], &mut r);
        assert_eq!(frames_done(&r), [9, 10]);
        // only the very first datagram is its beginning, not the second one of its first slice
        let mut a = FrameAssembler::with_hold(HoldConfig::new(LONG, 30));
        let mut r = Rec::default();
        push_at(&mut a, &frame(slot_tc(0), &three())[0][1], MS, &mut r);
        push_slot(&mut a, 1, &[], &mut r);
        assert_eq!(frames_done(&r), [0, 1]);
    }

    /// Also when a datagram of an older one comes after the first claimed frame. Nothing of them is
    /// asked for: a resend that comes when they are given up would read as a clock set back, and what
    /// never could come in time is not too late.
    #[test]
    fn two_frames_joined_in_their_middle_are_not_waited_for() {
        let mut a = FrameAssembler::with_hold(HoldConfig::new(LONG, 30));
        let mut r = Rec::default();
        let mut out = Vec::new();
        push_at(&mut a, &frame(slot_tc(1), &three())[2][0], 1, &mut r);
        push_at(&mut a, &frame(slot_tc(0), &three())[2][0], 1, &mut r);
        a.requests(10 * MS, &mut out);
        push_slot(&mut a, 2, &[], &mut r);
        a.requests(slot_ns(2), &mut out);
        assert_eq!(frames_done(&r), [0, 1, 2]);
        assert!(out.is_empty(), "{out:?}");
        assert_eq!(a.hold_counts(), HoldCounts::default());
        // the next one that misses its beginning is asked for
        push_slot(&mut a, 3, &[0], &mut r);
        a.requests(slot_ns(3), &mut out);
        assert_eq!(out.len(), 1);
    }

    /// The first frame is held for a gap, so none is finished yet. One behind it that lost its beginning
    /// was sent while the receiver listened, and is asked for as any other.
    #[test]
    fn a_lost_beginning_behind_the_first_held_frame_is_asked_for() {
        let mut a = FrameAssembler::with_hold(HoldConfig::new(LONG, 30));
        let mut r = Rec::default();
        let mut out = Vec::new();
        push_slot(&mut a, 0, &[1], &mut r);
        push_slot(&mut a, 1, &[0], &mut r);
        push_slot(&mut a, 2, &[], &mut r);
        a.requests(slot_ns(2), &mut out);
        let asked: Vec<u64> = out.iter().map(|ask| ask.timecode_100ns).collect();
        assert_eq!(asked, [slot_tc(0), slot_tc(1)]);
    }

    /// A first frame that was heard from its beginning, and every later one, is held as before.
    #[test]
    fn a_frame_that_was_not_joined_in_its_middle_is_held() {
        let whole_start = |lost: &[usize]| {
            let mut a = FrameAssembler::with_hold(HoldConfig::new(LONG, 30));
            let mut r = Rec::default();
            push_slot(&mut a, 0, lost, &mut r);
            push_slot(&mut a, 1, &[0], &mut r);
            push_slot(&mut a, 2, &[], &mut r);
            frames_done(&r)
        };
        assert_eq!(whole_start(&[1]), [0; 0], "the first one misses its middle");
        assert_eq!(whole_start(&[]), [0], "the second one misses its beginning");
    }

    /// vstack#225: every frame tells how much of its reserve is left, also those that waited behind a
    /// gap; and their wait is no time of the decoder.
    #[test]
    fn the_frames_behind_a_gap_keep_the_rest_of_their_reserve() {
        let hold = HoldConfig::new(LONG, 30);
        let mut a = FrameAssembler::with_hold(hold);
        let mut r = Rec::default();
        push_slot(&mut a, 0, &[], &mut r);
        push_slot(&mut a, 1, &[1], &mut r);
        push_slot(&mut a, 2, &[], &mut r);
        push_slot(&mut a, 3, &[], &mut r);
        assert_eq!(frames_done(&r), [0]);
        a.tick(hold.deadline_ns(slot_ns(1)), &mut r);
        assert_eq!(frames_done(&r), [0, 1, 2, 3]);
        let left: Vec<Option<u64>> = r.done.iter().map(|d| d.reserve_left_ns).collect();
        let behind = |k: u64| Some(slot_ns(k) - slot_ns(1));
        let all = Some(hold.span_ns + hold.reserve_ns);
        assert_eq!(left, [all, Some(0), behind(2), behind(3)]);
        let held: Vec<bool> = r.done.iter().map(|d| d.held).collect();
        assert_eq!(held, [false, true, true, true]);
        // a later tick: nothing is left of the first one's, and never less than nothing
        push_slot(&mut a, 30, &[2], &mut r);
        a.tick(hold.deadline_ns(slot_ns(30)) + MS, &mut r);
        assert_eq!(r.done[4].reserve_left_ns, Some(0));
        // without a hold there is no reserve, and no wait that is not the frame's own
        let mut a = FrameAssembler::new();
        let mut r = Rec::default();
        push_slot(&mut a, 0, &[1], &mut r);
        push_slot(&mut a, 1, &[], &mut r);
        let told: Vec<_> = r.done.iter().map(|d| (d.held, d.reserve_left_ns)).collect();
        assert_eq!(told, [(false, None); 2]);
    }
}
