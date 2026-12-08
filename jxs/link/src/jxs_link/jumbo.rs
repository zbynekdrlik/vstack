//! vstack#58 (owner 8.12.2026, camera-box#1543): a link runs 8972-byte datagrams only on a path
//! proven to carry them, and drops back to 1472 on its own. Never break a network whose switch is
//! not set for jumbo; the same binary runs at every venue.
//!
//! # The probe and its answer
//!
//! The sender, when PERMITTED to try jumbo (`CAMERA_BOX_JXS_DATAGRAM=8972`), sends a probe
//! datagram of exactly [`DatagramSize::JUMBO`] bytes with the don't-fragment bit
//! (`IP_PMTUDISC_DO`): a hop that cannot carry it drops it (or the kernel refuses it with
//! `EMSGSIZE`), so no answer comes. The receiver answers every probe of its sender over the back
//! channel the reports use:
//!
//! ```text
//! probe (8972 bytes):  0 'P' (0x50) | 1 version (1) | 2 camera id | 3 0 | 4..8 seq LE | 0 ...
//! answer (12 bytes):   0 'A' (0x41) | 1 version (1) | 2 camera id | 3 0 | 4..8 seq LE
//!                      | 8..10 the probe's length as received LE | 10..12 0
//! ```
//!
//! An old receiver drops a probe as malformed (bad magic) and never answers: its sender stays at
//! 1472. An old sender drops an answer like any datagram it does not know.
//!
//! # The control ([`JumboControl`], pure: the caller passes a monotonic clock in ns)
//!
//! - Jumbo only after an answer to a probe whose received length is the full 8972.
//! - Probe at start; while on jumbo, again every [`JUMBO_REPROBE_NS`]; on 1472, again every
//!   [`RETRY_NS`].
//! - Back to 1472 when a probe gets no answer within [`PROBE_TIMEOUT_NS`], when a jumbo send is
//!   refused (`EMSGSIZE` / `EINVAL`), or when a receiver report that covers only jumbo frames
//!   counts more lost slices than the most any of the last [`BASELINE_REPORTS`] 1472 reports did.
//!   After a down the next probe waits [`BACKOFF_MIN_NS`], doubling to [`BACKOFF_MAX_NS`] (reset
//!   by a jumbo run that long), so a network that cannot carry it is not tried every few seconds.
//!   On 1472 an unanswered probe is retried after [`RETRY_NS`]; its late answer still counts.
//! - Every switch is counted ([`JumboCounts`]) and returned as a [`JumboEvent`] for the log.

use std::collections::VecDeque;

use super::DatagramSize;

/// The probe's magic byte (`'P'`), never a slice's, a parity's, a report's or a request's.
pub const PROBE_MAGIC: u8 = 0x50;
/// The answer's magic byte (`'A'`).
pub const ACK_MAGIC: u8 = 0x41;
/// The probe's and the answer's layout version.
pub const PROBE_VERSION: u8 = 1;
/// The answer's length.
pub const ACK_LEN: usize = 12;
/// How long a probe waits for its answer (a LAN round trip is well under a millisecond; the
/// receiver answers from its poll loop, which turns at least every 50 ms).
pub const PROBE_TIMEOUT_NS: u64 = 1_000_000_000;
/// While on jumbo, the path is probed again this often (a switch reconfigured, a path changed).
pub const JUMBO_REPROBE_NS: u64 = 10_000_000_000;
/// On 1472 after a probe went unanswered, the next probe.
pub const RETRY_NS: u64 = 30_000_000_000;
/// After a refused send or a loss on jumbo, the first wait before the next probe, and its cap.
pub const BACKOFF_MIN_NS: u64 = 60_000_000_000;
pub const BACKOFF_MAX_NS: u64 = 600_000_000_000;
/// The 1472 reports whose worst loss is the bar a jumbo report must not pass.
pub const BASELINE_REPORTS: usize = 10;

/// Write a probe of `seq` for `camera_id` into `out` (cleared): exactly 8972 bytes.
pub fn encode_probe(camera_id: u8, seq: u32, out: &mut Vec<u8>) {
    out.clear();
    out.extend_from_slice(&[PROBE_MAGIC, PROBE_VERSION, camera_id, 0]);
    out.extend_from_slice(&seq.to_le_bytes());
    out.resize(DatagramSize::JUMBO.bytes(), 0);
}

/// A probe's camera id and seq; `None` for anything else (a probe of another length included).
pub fn decode_probe(d: &[u8]) -> Option<(u8, u32)> {
    (d.len() == DatagramSize::JUMBO.bytes() && d[0] == PROBE_MAGIC && d[1] == PROBE_VERSION)
        .then(|| (d[2], u32::from_le_bytes([d[4], d[5], d[6], d[7]])))
}

/// The receiver's answer to one probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProbeAck {
    pub camera_id: u8,
    pub seq: u32,
    /// The probe's length as the receiver got it.
    pub len: u16,
}

impl ProbeAck {
    pub fn encode(&self) -> [u8; ACK_LEN] {
        let mut b = [0u8; ACK_LEN];
        b[0] = ACK_MAGIC;
        b[1] = PROBE_VERSION;
        b[2] = self.camera_id;
        b[4..8].copy_from_slice(&self.seq.to_le_bytes());
        b[8..10].copy_from_slice(&self.len.to_le_bytes());
        b
    }

    pub fn decode(b: &[u8]) -> Option<Self> {
        (b.len() == ACK_LEN && b[0] == ACK_MAGIC && b[1] == PROBE_VERSION).then(|| Self {
            camera_id: b[2],
            seq: u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
            len: u16::from_le_bytes([b[8], b[9]]),
        })
    }
}

/// Why a link went back to 1472.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownReason {
    /// A probe got no answer in time.
    ProbeLost,
    /// The kernel refused a jumbo send (`EMSGSIZE`: the route's MTU is under 9000).
    SendRefused,
    /// A jumbo report lost more slices than the 1472 ones did.
    Loss,
}

impl std::fmt::Display for DownReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::ProbeLost => "probe-lost",
            Self::SendRefused => "send-refused",
            Self::Loss => "loss",
        })
    }
}

/// A size switch, for the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JumboEvent {
    /// The probe passed: 8972 from the next frame.
    Up,
    /// Back to 1472 from the next frame.
    Down(DownReason),
}

/// What the control did since the link opened.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JumboCounts {
    pub probes_sent: u64,
    pub probes_answered: u64,
    /// Switches to 8972 and back to 1472, and the downs per reason.
    pub ups: u64,
    pub downs: u64,
    pub down_probe: u64,
    pub down_refused: u64,
    pub down_loss: u64,
    /// The reason of the newest down (`None` = never down).
    pub last_down: Option<DownReason>,
}

/// The link's size on the sender's status line and in its stats (cumulative since the link
/// opened; `size` = the size in force at the window's end).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JumboWindow {
    pub size: DatagramSize,
    /// The sender may try jumbo (`CAMERA_BOX_JXS_DATAGRAM=8972`).
    pub permitted: bool,
    pub counts: JumboCounts,
}

impl JumboWindow {
    /// The status line's fields: `datagram=1472 jumbo=off|try|on jumbo_ups= jumbo_downs=
    /// jumbo_down=<last reason> probes=<answered>/<sent>`.
    pub fn text(&self) -> String {
        let c = self.counts;
        format!(
            "datagram={} jumbo={} jumbo_ups={} jumbo_downs={} jumbo_down={} probes={}/{}",
            self.size,
            match (self.permitted, self.size.is_jumbo()) {
                (false, _) => "off",
                (true, false) => "try",
                (true, true) => "on",
            },
            c.ups,
            c.downs,
            c.last_down.map_or("-".to_string(), |r| r.to_string()),
            c.probes_answered,
            c.probes_sent
        )
    }
}

/// The size control of one link (module doc).
#[derive(Debug, Clone)]
pub struct JumboControl {
    permitted: bool,
    size: DatagramSize,
    /// The probe awaiting its answer: its seq, when it left, and whether it is overdue (on 1472 an
    /// overdue probe's late answer still counts until the next probe: the answer proves the path,
    /// however late the receiver's loop read it).
    pending: Option<(u32, u64, bool)>,
    seq: u32,
    next_probe_ns: u64,
    backoff_ns: u64,
    /// When the current jumbo run started.
    up_since_ns: u64,
    /// The first frame sent on jumbo (its timecode; `None` = none yet since the switch).
    first_jumbo_tc: Option<u64>,
    /// The newest timecode of the previous report.
    prev_report_tc: u64,
    /// Lost slices of the last 1472 reports.
    baseline: VecDeque<u32>,
    counts: JumboCounts,
}

impl JumboControl {
    /// `permit` = the sender's setting: [`DatagramSize::JUMBO`] may try it (the first probe goes
    /// at once), the default never probes and stays at 1472.
    pub fn new(permit: DatagramSize) -> Self {
        Self {
            permitted: permit.is_jumbo(),
            size: DatagramSize::DEFAULT,
            pending: None,
            seq: 0,
            next_probe_ns: 0,
            backoff_ns: BACKOFF_MIN_NS,
            up_since_ns: 0,
            first_jumbo_tc: None,
            prev_report_tc: 0,
            baseline: VecDeque::with_capacity(BASELINE_REPORTS),
            counts: JumboCounts::default(),
        }
    }

    /// Whether the link may try jumbo at all.
    pub fn permitted(&self) -> bool {
        self.permitted
    }

    /// The size the next frame goes at.
    pub fn size(&self) -> DatagramSize {
        self.size
    }

    pub fn counts(&self) -> JumboCounts {
        self.counts
    }

    /// The status window's view.
    pub fn window(&self) -> JumboWindow {
        JumboWindow {
            size: self.size,
            permitted: self.permitted,
            counts: self.counts,
        }
    }

    /// The probe to send now (its seq), if one is due; it then awaits its answer.
    pub fn probe_due(&mut self, now_ns: u64) -> Option<u32> {
        let waiting = self.pending.is_some_and(|(_, _, overdue)| !overdue);
        if !self.permitted || waiting || now_ns < self.next_probe_ns {
            return None;
        }
        self.seq = self.seq.wrapping_add(1);
        self.pending = Some((self.seq, now_ns, false));
        self.counts.probes_sent += 1;
        Some(self.seq)
    }

    /// The pending probe's answer is overdue at `now_ns`: a down on jumbo, a later retry on 1472
    /// (its late answer still lifts the link until then).
    pub fn tick(&mut self, now_ns: u64) -> Option<JumboEvent> {
        let (seq, sent, overdue) = self.pending?;
        if overdue || now_ns.saturating_sub(sent) < PROBE_TIMEOUT_NS {
            return None;
        }
        if self.size.is_jumbo() {
            return Some(self.down(DownReason::ProbeLost, now_ns));
        }
        self.pending = Some((seq, sent, true));
        self.next_probe_ns = now_ns + RETRY_NS;
        None
    }

    /// An answer read from the back channel. Only the pending probe's, received whole, counts.
    pub fn on_ack(&mut self, ack: ProbeAck, now_ns: u64) -> Option<JumboEvent> {
        let (seq, _, _) = self.pending?;
        if ack.seq != seq || ack.len as usize != DatagramSize::JUMBO.bytes() {
            return None;
        }
        self.pending = None;
        self.counts.probes_answered += 1;
        self.next_probe_ns = now_ns + JUMBO_REPROBE_NS;
        if self.size.is_jumbo() {
            return None;
        }
        self.size = DatagramSize::JUMBO;
        self.counts.ups += 1;
        self.up_since_ns = now_ns;
        self.first_jumbo_tc = None;
        Some(JumboEvent::Up)
    }

    /// A frame of timecode `tc` is about to go at [`Self::size`].
    pub fn on_frame(&mut self, tc: u64) {
        // a timecode stepped back below the first jumbo frame restarts the mark, or no report
        // would ever count as jumbo-only again
        if self.size.is_jumbo() && self.first_jumbo_tc.is_none_or(|f| tc < f) {
            self.first_jumbo_tc = Some(tc);
        }
    }

    /// The kernel refused a jumbo send (`EMSGSIZE`).
    pub fn on_send_refused(&mut self, now_ns: u64) -> Option<JumboEvent> {
        self.size
            .is_jumbo()
            .then(|| self.down(DownReason::SendRefused, now_ns))
    }

    /// A receiver report: `lost` slices in its period, `last_tc` its newest frame. On 1472 it
    /// feeds the bar; on jumbo, a report whose whole period followed the switch (the previous
    /// report already reached the first jumbo frame) and lost more than the bar is a down.
    pub fn on_report(&mut self, lost: u32, last_tc: u64, now_ns: u64) -> Option<JumboEvent> {
        let prev = std::mem::replace(&mut self.prev_report_tc, last_tc);
        if !self.size.is_jumbo() {
            if self.baseline.len() == BASELINE_REPORTS {
                self.baseline.pop_front();
            }
            self.baseline.push_back(lost);
            return None;
        }
        let jumbo_only = self.first_jumbo_tc.is_some_and(|f| prev >= f);
        let bar = self.baseline.iter().copied().max().unwrap_or(0);
        (jumbo_only && lost > bar).then(|| self.down(DownReason::Loss, now_ns))
    }

    fn down(&mut self, reason: DownReason, now_ns: u64) -> JumboEvent {
        self.size = DatagramSize::DEFAULT;
        self.pending = None;
        self.counts.downs += 1;
        self.counts.last_down = Some(reason);
        match reason {
            DownReason::ProbeLost => self.counts.down_probe += 1,
            DownReason::SendRefused => self.counts.down_refused += 1,
            DownReason::Loss => self.counts.down_loss += 1,
        }
        // every down waits, doubling, so a path that keeps failing (or a receiver whose loop
        // keeps stalling past the probe timeout) is not switched every few seconds; a long clean
        // run forgets the earlier failures
        if now_ns.saturating_sub(self.up_since_ns) >= BACKOFF_MAX_NS {
            self.backoff_ns = BACKOFF_MIN_NS;
        }
        self.next_probe_ns = now_ns + self.backoff_ns;
        self.backoff_ns = (self.backoff_ns * 2).min(BACKOFF_MAX_NS);
        JumboEvent::Down(reason)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: u64 = 1_000_000_000;

    fn ack(seq: u32) -> ProbeAck {
        ProbeAck {
            camera_id: 3,
            seq,
            len: 8972,
        }
    }

    /// A permitted control taken up at `at`.
    fn up_at(at: u64) -> JumboControl {
        let mut j = JumboControl::new(DatagramSize::JUMBO);
        let seq = j.probe_due(at).unwrap();
        assert_eq!(j.on_ack(ack(seq), at + 1), Some(JumboEvent::Up));
        j
    }

    #[test]
    fn the_probe_and_its_answer_round_trip() {
        let mut p = Vec::new();
        encode_probe(7, 0x0102_0304, &mut p);
        assert_eq!(p.len(), 8972);
        assert_eq!(&p[..8], &[0x50, 1, 7, 0, 4, 3, 2, 1]);
        assert!(p[8..].iter().all(|b| *b == 0));
        assert_eq!(decode_probe(&p), Some((7, 0x0102_0304)));
        assert_eq!(decode_probe(&p[..1472]), None, "a cut probe is no probe");
        let mut bad = p.clone();
        bad[0] = 0x4A;
        assert_eq!(decode_probe(&bad), None);
        bad[0] = PROBE_MAGIC;
        bad[1] = 2;
        assert_eq!(decode_probe(&bad), None);
        let a = ProbeAck {
            camera_id: 7,
            seq: 0x0A0B_0C0D,
            len: 8972,
        };
        let b = a.encode();
        assert_eq!(
            &b,
            &[0x41, 1, 7, 0, 0x0D, 0x0C, 0x0B, 0x0A, 0x0C, 0x23, 0, 0]
        );
        assert_eq!(ProbeAck::decode(&b), Some(a));
        assert_eq!(ProbeAck::decode(&b[..11]), None);
        let mut x = b;
        x[0] = 0x52;
        assert_eq!(ProbeAck::decode(&x), None);
        x[0] = ACK_MAGIC;
        x[1] = 2;
        assert_eq!(ProbeAck::decode(&x), None);
    }

    #[test]
    fn without_permission_it_never_probes_and_stays_at_1472() {
        let mut j = JumboControl::new(DatagramSize::DEFAULT);
        assert!(!j.permitted());
        for t in [0, S, 100 * S] {
            assert_eq!(j.probe_due(t), None);
            assert_eq!(j.tick(t), None);
        }
        assert_eq!(j.on_ack(ack(1), S), None);
        assert_eq!(j.on_send_refused(S), None);
        assert_eq!(j.size(), DatagramSize::DEFAULT);
        assert_eq!(j.counts(), JumboCounts::default());
    }

    #[test]
    fn jumbo_comes_only_after_a_whole_probe_is_answered() {
        let mut j = JumboControl::new(DatagramSize::JUMBO);
        assert!(j.permitted());
        assert_eq!(
            j.size(),
            DatagramSize::DEFAULT,
            "1472 until the probe passed"
        );
        let seq = j.probe_due(5).unwrap();
        assert_eq!(j.probe_due(6), None, "one probe at a time");
        assert_eq!(j.on_ack(ack(seq + 1), 7), None, "another probe's answer");
        assert_eq!(
            j.on_ack(
                ProbeAck {
                    len: 1472,
                    ..ack(seq)
                },
                7
            ),
            None,
            "a cut probe proves nothing"
        );
        assert_eq!(j.size(), DatagramSize::DEFAULT);
        assert_eq!(j.on_ack(ack(seq), 8), Some(JumboEvent::Up));
        assert_eq!(j.size(), DatagramSize::JUMBO);
        assert_eq!(j.on_ack(ack(seq), 9), None, "answered once");
        let c = j.counts();
        assert_eq!(
            (c.probes_sent, c.probes_answered, c.ups, c.downs),
            (1, 1, 1, 0)
        );
    }

    #[test]
    fn an_unanswered_probe_retries_later_and_takes_jumbo_down() {
        let mut j = JumboControl::new(DatagramSize::JUMBO);
        j.probe_due(0).unwrap();
        assert_eq!(j.tick(PROBE_TIMEOUT_NS - 1), None, "not yet overdue");
        assert_eq!(
            j.tick(PROBE_TIMEOUT_NS),
            None,
            "on 1472 a failure is no switch"
        );
        assert_eq!(j.tick(PROBE_TIMEOUT_NS + 1), None, "once");
        assert_eq!(j.probe_due(PROBE_TIMEOUT_NS + RETRY_NS - 1), None);
        let next = j.probe_due(PROBE_TIMEOUT_NS + RETRY_NS).unwrap();
        // an overdue probe's late answer lifts the link until the next probe replaces it
        let mut late = JumboControl::new(DatagramSize::JUMBO);
        let seq = late.probe_due(0).unwrap();
        late.tick(PROBE_TIMEOUT_NS);
        assert_eq!(
            late.on_ack(ack(seq), 2 * PROBE_TIMEOUT_NS),
            Some(JumboEvent::Up)
        );
        let t = PROBE_TIMEOUT_NS + RETRY_NS + 1;
        assert_eq!(j.on_ack(ack(next - 1), t), None, "replaced");
        assert_eq!(j.on_ack(ack(next), t), Some(JumboEvent::Up));
        // on jumbo: the periodic probe goes, gets nothing, and the link goes down
        let mut j = up_at(0);
        assert_eq!(j.tick(5 * S), None, "nothing pending");
        assert_eq!(
            j.probe_due(JUMBO_REPROBE_NS),
            None,
            "re-probe from the answer on"
        );
        let seq = j.probe_due(JUMBO_REPROBE_NS + 1).unwrap();
        assert_eq!(seq, 2);
        let late = JUMBO_REPROBE_NS + 1 + PROBE_TIMEOUT_NS;
        assert_eq!(j.tick(late), Some(JumboEvent::Down(DownReason::ProbeLost)));
        assert_eq!(j.size(), DatagramSize::DEFAULT);
        assert_eq!(j.on_ack(ack(seq), late + 1), None, "too late");
        let c = j.counts();
        assert_eq!(
            (c.downs, c.down_probe, c.last_down),
            (1, 1, Some(DownReason::ProbeLost))
        );
        assert_eq!(j.probe_due(late + BACKOFF_MIN_NS - 1), None, "a down waits");
        assert!(j.probe_due(late + BACKOFF_MIN_NS).is_some());
    }

    #[test]
    fn an_answered_reprobe_keeps_jumbo() {
        let mut j = up_at(0);
        let seq = j.probe_due(JUMBO_REPROBE_NS + 1).unwrap();
        assert_eq!(j.on_ack(ack(seq), JUMBO_REPROBE_NS + 2), None);
        assert_eq!(j.size(), DatagramSize::JUMBO);
        assert_eq!(j.counts().ups, 1);
        assert_eq!(j.counts().probes_answered, 2);
    }

    #[test]
    fn a_refused_send_takes_jumbo_down_with_a_growing_wait() {
        let mut j = up_at(0);
        let t = 3 * S;
        assert_eq!(
            j.on_send_refused(t),
            Some(JumboEvent::Down(DownReason::SendRefused))
        );
        assert_eq!(j.on_send_refused(t), None, "already down");
        assert_eq!(j.probe_due(t + BACKOFF_MIN_NS - 1), None);
        let seq = j.probe_due(t + BACKOFF_MIN_NS).unwrap();
        let t2 = t + BACKOFF_MIN_NS + 1;
        assert_eq!(j.on_ack(ack(seq), t2), Some(JumboEvent::Up));
        j.on_send_refused(t2 + S);
        assert_eq!(
            j.probe_due(t2 + S + 2 * BACKOFF_MIN_NS - 1),
            None,
            "doubled"
        );
        assert!(j.probe_due(t2 + S + 2 * BACKOFF_MIN_NS).is_some());
        let c = j.counts();
        assert_eq!((c.downs, c.down_refused, c.ups), (2, 2, 2));
        assert_eq!(c.last_down, Some(DownReason::SendRefused));
    }

    #[test]
    fn the_wait_is_capped_and_a_long_clean_run_resets_it() {
        let mut j = JumboControl::new(DatagramSize::JUMBO);
        let mut t = 0;
        let mut waits = Vec::new();
        for _ in 0..6 {
            let seq = loop {
                if let Some(s) = j.probe_due(t) {
                    break s;
                }
                t += S;
            };
            j.on_ack(ack(seq), t);
            let down = t + S;
            j.on_send_refused(down);
            let mut next = down;
            while j.probe_due(next).is_none() {
                next += S;
            }
            j.pending = None;
            j.next_probe_ns = next;
            waits.push((next - down) / S);
            t = next;
        }
        assert_eq!(waits, vec![60, 120, 240, 480, 600, 600]);
        // a jumbo run of BACKOFF_MAX_NS forgets them
        let seq = j.probe_due(t).unwrap();
        j.on_ack(ack(seq), t);
        let down = t + BACKOFF_MAX_NS;
        j.on_send_refused(down);
        assert_eq!(j.probe_due(down + BACKOFF_MIN_NS - 1), None);
        assert!(j.probe_due(down + BACKOFF_MIN_NS).is_some());
    }

    #[test]
    fn loss_above_the_1472_bar_takes_jumbo_down_once_a_report_covers_only_jumbo() {
        let mut j = JumboControl::new(DatagramSize::JUMBO);
        // the 1472 bar: the worst of the last 10 reports (an old 9 drops out)
        j.on_report(9, 100, 0);
        for i in 0..BASELINE_REPORTS as u64 {
            j.on_report(if i == 4 { 2 } else { 0 }, 200 + i, 0);
        }
        let seq = j.probe_due(S).unwrap();
        j.on_ack(ack(seq), S);
        assert_eq!(j.on_report(50, 300, 2 * S), None, "no jumbo frame sent yet");
        j.on_frame(1000);
        j.on_frame(1100);
        assert_eq!(j.first_jumbo_tc, Some(1000));
        assert_eq!(
            j.on_report(50, 1050, 3 * S),
            None,
            "its period began on 1472"
        );
        assert_eq!(j.on_report(2, 2000, 4 * S), None, "at the bar");
        assert_eq!(
            j.on_report(3, 3000, 5 * S),
            Some(JumboEvent::Down(DownReason::Loss))
        );
        assert_eq!(j.size(), DatagramSize::DEFAULT);
        let c = j.counts();
        assert_eq!((c.down_loss, c.last_down), (1, Some(DownReason::Loss)));
        assert_eq!(j.probe_due(5 * S + BACKOFF_MIN_NS - 1), None);
        assert!(j.probe_due(5 * S + BACKOFF_MIN_NS).is_some());
        // on 1472 a report never switches anything
        assert_eq!(j.on_report(99, 4000, 6 * S), None);
    }

    #[test]
    fn frames_on_1472_mark_no_jumbo_start() {
        let mut j = JumboControl::new(DatagramSize::JUMBO);
        j.on_frame(10);
        assert_eq!(j.first_jumbo_tc, None);
    }

    #[test]
    fn a_timecode_stepped_back_restarts_the_jumbo_mark() {
        let mut j = up_at(0);
        j.on_frame(5000);
        j.on_frame(6000);
        assert_eq!(j.first_jumbo_tc, Some(5000));
        j.on_frame(100);
        assert_eq!(j.first_jumbo_tc, Some(100));
        // a report past the new mark judges jumbo again
        j.on_report(0, 150, S);
        assert_eq!(
            j.on_report(1, 300, 2 * S),
            Some(JumboEvent::Down(DownReason::Loss))
        );
    }

    #[test]
    fn reasons_read_on_the_status_line() {
        assert_eq!(DownReason::ProbeLost.to_string(), "probe-lost");
        assert_eq!(DownReason::SendRefused.to_string(), "send-refused");
        assert_eq!(DownReason::Loss.to_string(), "loss");
        assert_eq!(
            JumboControl::new(DatagramSize::DEFAULT).window().text(),
            "datagram=1472 jumbo=off jumbo_ups=0 jumbo_downs=0 jumbo_down=- probes=0/0"
        );
        let mut j = JumboControl::new(DatagramSize::JUMBO);
        assert_eq!(
            j.window().text(),
            "datagram=1472 jumbo=try jumbo_ups=0 jumbo_downs=0 jumbo_down=- probes=0/0"
        );
        let seq = j.probe_due(0).unwrap();
        j.on_ack(ack(seq), 1);
        assert_eq!(
            j.window().text(),
            "datagram=8972 jumbo=on jumbo_ups=1 jumbo_downs=0 jumbo_down=- probes=1/1"
        );
        j.on_send_refused(2);
        assert_eq!(
            j.window().text(),
            "datagram=1472 jumbo=try jumbo_ups=1 jumbo_downs=1 jumbo_down=send-refused probes=1/1"
        );
    }
}
