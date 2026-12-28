//! vstack#185: what the sender says about its own pictures, and the receiver's account of the ones
//! that did not come.
//!
//! The receiver finds a picture that did not come by the gap in the timecodes alone
//! ([`super::FrameAssembler::frames_skipped`]). It cannot see whether the sender left it out (the
//! card gave nothing or a damaged picture, or the encoder was busy) or it was lost on the way. So
//! after each picture the sender says how many it has sent since its start. Two such states tell
//! the pictures between them apart: `sent - came` were lost on the way, every other 30 fps slot
//! was left out by the sender. They are running totals, so a lost state costs nothing: the next
//! one covers its pictures too, over a gap of any length.
//!
//! # The datagram
//!
//! 20 bytes, behind the last datagram of a picture, little-endian:
//!
//! | bytes | field | meaning |
//! |---|---|---|
//! | 0 | magic | `0x53` (`'S'`) |
//! | 1 | version | [`STATE_VERSION`] (1) |
//! | 2 | camera id | as in the slice header |
//! | 3 | signal | 0 = not known, 1 = the camera gives a picture, 2 = it gives none (the box sends its card's black in its place) |
//! | 4..8 | run | another number after each start of the sender |
//! | 8..16 | timecode | the last picture sent (100 ns since the Unix epoch) |
//! | 16..20 | sent | pictures sent since that start (wraps) |
//!
//! It goes only to a receiver whose report asks for it
//! ([`super::ReceiverReport::reads_state`]): an older receiver would count each one as malformed.

use std::collections::VecDeque;

/// State magic byte (`'S'`).
pub const STATE_MAGIC: u8 = 0x53;
/// The state format version.
pub const STATE_VERSION: u8 = 1;
/// A state is exactly this long.
pub const STATE_LEN: usize = 20;
/// So many pictures came with no state (3 s): the sender does not say it any more, as after an
/// older version was started on the box.
const FORGET_AFTER: usize = 90;

/// One state datagram.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SenderState {
    pub camera_id: u8,
    /// Whether the camera gives a picture (`None` = the sender does not know).
    pub signal: Option<bool>,
    pub run: u32,
    pub timecode_100ns: u64,
    pub sent: u32,
}

impl SenderState {
    pub fn encode(&self) -> [u8; STATE_LEN] {
        let mut b = [0u8; STATE_LEN];
        b[0] = STATE_MAGIC;
        b[1] = STATE_VERSION;
        b[2] = self.camera_id;
        b[3] = signal_code(self.signal);
        b[4..8].copy_from_slice(&self.run.to_le_bytes());
        b[8..16].copy_from_slice(&self.timecode_100ns.to_le_bytes());
        b[16..20].copy_from_slice(&self.sent.to_le_bytes());
        b
    }

    /// `None` = no state this version reads.
    pub fn decode(b: &[u8]) -> Option<Self> {
        let b: &[u8; STATE_LEN] = b.try_into().ok()?;
        if b[0] != STATE_MAGIC || b[1] != STATE_VERSION {
            return None;
        }
        let u32_at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        let mut tc = [0u8; 8];
        tc.copy_from_slice(&b[8..16]);
        Some(Self {
            camera_id: b[2],
            signal: signal_of(b[3]),
            run: u32_at(4),
            timecode_100ns: u64::from_le_bytes(tc),
            sent: u32_at(16),
        })
    }
}

/// The signal as its byte on the wire.
pub fn signal_code(signal: Option<bool>) -> u8 {
    match signal {
        None => 0,
        Some(true) => 1,
        Some(false) => 2,
    }
}

/// [`signal_code`] read back; a code this version does not know is "not known".
pub fn signal_of(code: u8) -> Option<bool> {
    match code {
        1 => Some(true),
        2 => Some(false),
        _ => None,
    }
}

/// What the sender says, for the receiver's caller.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SenderSays {
    /// Pictures the sender left out itself, since the receiver opened: its card gave nothing or a
    /// damaged picture, it was busy, or it did not run.
    pub left_out: u64,
    /// Pictures lost whole on the way, since the receiver opened.
    pub lost: u64,
    /// Whether the sender has a signal from its camera (`Some(false)` = it sends its card's black
    /// in its place, `None` = it does not know). Its card's picture tells it, looked at once a
    /// second; it comes with the pictures, so it is as old as the last one that came.
    pub signal: Option<bool>,
}

/// Whole 30 fps intervals from `from` to `to` (rounded: a timecode jitters; 0 = not later).
pub(super) fn intervals(from: u64, to: u64) -> u64 {
    let step = 10_000_000 / super::JXS_FPS;
    (to.saturating_sub(from) + step / 2) / step
}

/// The account of the pictures that did not come.
#[derive(Debug, Default)]
pub(super) struct Told {
    /// The state the counts below reach up to.
    counted: Option<SenderState>,
    /// The newest state. It is counted once a newer picture and a newer state came: until then the
    /// assembler has not seen the gap before that picture.
    newest: Option<SenderState>,
    /// The timecodes of the pictures that came after `counted`.
    came: VecDeque<u64>,
    left_out: u64,
    lost: u64,
}

impl Told {
    /// A datagram of the picture `timecode` came (its first, or a later one).
    pub(super) fn came(&mut self, timecode: u64) {
        let Some(counted) = self.counted else {
            return;
        };
        // one that comes only now, after its slot was counted, is no picture of the next slots
        if timecode <= counted.timecode_100ns || self.came.contains(&timecode) {
            return;
        }
        self.came.push_back(timecode);
        if self.came.len() > FORGET_AFTER {
            self.start_over();
        }
    }

    /// The sender's next state.
    pub(super) fn on_state(&mut self, s: SenderState) {
        let Some(newest) = self.newest else {
            (self.counted, self.newest) = (Some(s), Some(s));
            return;
        };
        if s.timecode_100ns <= newest.timecode_100ns {
            // overtaken on the way; or a sender started anew on a clock that was set back
            if s.run != newest.run {
                self.start_over();
                self.on_state(s);
            }
            return;
        }
        if self.came.iter().any(|t| *t > newest.timecode_100ns) {
            self.count_up_to(newest);
        }
        self.newest = Some(s);
    }

    fn count_up_to(&mut self, s: SenderState) {
        let Some(from) = self.counted.replace(s) else {
            return;
        };
        // a sender that started since counts from 0 again: the slots before its start are its own
        let sent = if s.run == from.run {
            s.sent.wrapping_sub(from.sent)
        } else {
            s.sent
        };
        let all = self.came.len();
        self.came.retain(|t| *t > s.timecode_100ns);
        let came = (all - self.came.len()) as u64;
        let lost = u64::from(sent).saturating_sub(came);
        self.lost += lost;
        self.left_out +=
            intervals(from.timecode_100ns, s.timecode_100ns).saturating_sub(came + lost);
    }

    /// Forget the states, not the counts: another sender, or a stream that starts over.
    pub(super) fn start_over(&mut self) {
        (self.counted, self.newest) = (None, None);
        self.came.clear();
    }

    /// `None` = the sender does not say it.
    pub(super) fn says(&self) -> Option<SenderSays> {
        self.newest.map(|s| SenderSays {
            left_out: self.left_out,
            lost: self.lost,
            signal: s.signal,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEP: u64 = 10_000_000 / super::super::JXS_FPS;

    fn tc(k: u64) -> u64 {
        17_617_300_000_000_000 + k * 10_000_000 / super::super::JXS_FPS
    }

    fn state(run: u32, k: u64, sent: u32) -> SenderState {
        SenderState {
            camera_id: 3,
            signal: Some(true),
            run,
            timecode_100ns: tc(k),
            sent,
        }
    }

    /// One sender's pictures as they reach the receiver: `(slot, it came, its state came)`; a slot
    /// not named was left out.
    fn run(told: &mut Told, run: u32, sent: &mut u32, pictures: &[(u64, bool, bool)]) {
        for (k, picture, says) in pictures {
            *sent = sent.wrapping_add(1);
            if *picture {
                told.came(tc(*k));
            }
            if *says {
                told.on_state(state(run, *k, *sent));
            }
        }
    }

    fn whole(slots: std::ops::Range<u64>) -> Vec<(u64, bool, bool)> {
        slots.map(|k| (k, true, true)).collect()
    }

    fn counts(told: &Told) -> (u64, u64) {
        let s = told.says().expect("the sender says it");
        (s.left_out, s.lost)
    }

    #[test]
    fn a_state_survives_the_wire() {
        for signal in [None, Some(true), Some(false)] {
            let s = SenderState {
                camera_id: 5,
                signal,
                run: 0x0102_0304,
                timecode_100ns: 0x0005_0607_0809_0A0B,
                sent: 0xF0E0_D0C0,
            };
            assert_eq!(SenderState::decode(&s.encode()), Some(s));
        }
        let b = SenderState {
            signal: Some(false),
            ..state(0x0102_0304, 0, 0x0A0B_0C0D)
        }
        .encode();
        assert_eq!(b[..8], [0x53, 1, 3, 2, 4, 3, 2, 1], "the layout is fixed");
        assert_eq!(b[8..16], tc(0).to_le_bytes());
        assert_eq!(b[16..], [0x0D, 0x0C, 0x0B, 0x0A]);
    }

    #[test]
    fn what_is_no_state_is_refused_and_an_unknown_signal_is_not_known() {
        let good = state(1, 0, 1).encode();
        assert_eq!(SenderState::decode(&good[..19]), None);
        assert_eq!(SenderState::decode(&[good.as_slice(), &[0]].concat()), None);
        let mut b = good;
        b[0] = super::super::MAGIC;
        assert_eq!(SenderState::decode(&b), None);
        b = good;
        b[1] = 2;
        assert_eq!(SenderState::decode(&b), None);
        b = good;
        b[3] = 7;
        assert_eq!(SenderState::decode(&b).map(|s| s.signal), Some(None));
    }

    /// The case of 27.12.2026: the card of cam3 gave a damaged picture and missed the next one.
    #[test]
    fn a_picture_the_sender_left_out_is_no_loss() {
        let (mut t, mut sent) = (Told::default(), 0);
        run(&mut t, 1, &mut sent, &whole(0..5));
        // slots 5 and 6 never left the box
        run(&mut t, 1, &mut sent, &whole(7..9));
        assert_eq!(counts(&t), (2, 0));
        run(&mut t, 1, &mut sent, &whole(9..100));
        assert_eq!(counts(&t), (2, 0));
    }

    #[test]
    fn a_picture_lost_whole_is_a_loss_with_its_state_or_without() {
        for its_state_came in [true, false] {
            let (mut t, mut sent) = (Told::default(), 0);
            run(&mut t, 1, &mut sent, &whole(0..5));
            run(&mut t, 1, &mut sent, &[(5, false, its_state_came)]);
            run(&mut t, 1, &mut sent, &whole(6..8));
            assert_eq!(counts(&t), (0, 1), "its state came: {its_state_came}");
        }
    }

    /// Both in one gap: slots 5 and 8 left out, 6 and 7 sent and lost.
    #[test]
    fn one_gap_may_hold_both() {
        let (mut t, mut sent) = (Told::default(), 0);
        run(&mut t, 1, &mut sent, &whole(0..5));
        run(
            &mut t,
            1,
            &mut sent,
            &[(6, false, false), (7, false, false)],
        );
        run(&mut t, 1, &mut sent, &whole(9..11));
        assert_eq!(counts(&t), (2, 2));
    }

    /// A gap is told once the picture after it is counted: never more than the assembler has seen.
    #[test]
    fn a_gap_is_told_one_picture_after_it() {
        let (mut t, mut sent) = (Told::default(), 0);
        run(&mut t, 1, &mut sent, &whole(0..5));
        run(&mut t, 1, &mut sent, &[(5, false, true), (6, false, true)]);
        assert_eq!(counts(&t), (0, 0), "no newer picture came yet");
        run(&mut t, 1, &mut sent, &whole(7..8));
        assert_eq!(counts(&t), (0, 2));
        run(&mut t, 1, &mut sent, &whole(9..10));
        assert_eq!(counts(&t), (0, 2), "slot 8 is not counted yet");
        run(&mut t, 1, &mut sent, &whole(10..11));
        assert_eq!(counts(&t), (1, 2));
    }

    #[test]
    fn lost_states_cost_nothing_and_a_long_outage_is_told() {
        let (mut t, mut sent) = (Told::default(), 0);
        run(&mut t, 1, &mut sent, &whole(0..5));
        // 40 pictures without their states, slot 20 left out among them
        let silent: Vec<_> = (5..45)
            .filter(|k| *k != 20)
            .map(|k| (k, true, false))
            .collect();
        run(&mut t, 1, &mut sent, &silent);
        // the network is gone for 75 s, the sender leaves out 3 of them
        let gone: Vec<_> = (48..2295).map(|k| (k, false, false)).collect();
        run(&mut t, 1, &mut sent, &gone);
        run(&mut t, 1, &mut sent, &whole(2295..2297));
        assert_eq!(counts(&t), (1 + 3, 2247));
    }

    /// The box was started anew (a power cut): what it did not send is not lost on the way, what
    /// it lost since its start is.
    #[test]
    fn a_new_start_of_the_sender_counts_from_its_own_zero() {
        let (mut t, mut sent) = (Told::default(), 1000);
        run(&mut t, 1, &mut sent, &whole(0..5));
        let mut again = 0;
        run(
            &mut t,
            2,
            &mut again,
            &[(905, true, false), (906, false, false)],
        );
        run(&mut t, 2, &mut again, &whole(907..909));
        assert_eq!(counts(&t), (900, 1));
        run(&mut t, 2, &mut again, &whole(909..920));
        assert_eq!(counts(&t), (900, 1));
    }

    #[test]
    fn a_new_start_on_a_clock_set_back_starts_over() {
        let (mut t, mut sent) = (Told::default(), 0);
        run(&mut t, 1, &mut sent, &whole(100..105));
        let mut again = 0;
        t.on_state(state(2, 50, 1));
        assert_eq!(t.newest, Some(state(2, 50, 1)));
        assert!(t.came.is_empty());
        again += 1;
        run(&mut t, 2, &mut again, &whole(51..53));
        assert_eq!(counts(&t), (0, 0));
    }

    #[test]
    fn the_count_of_sent_pictures_wraps() {
        let (mut t, mut sent) = (Told::default(), u32::MAX - 2);
        run(&mut t, 1, &mut sent, &whole(0..5));
        assert_eq!(sent, 2);
        run(&mut t, 1, &mut sent, &[(5, false, true)]);
        run(&mut t, 1, &mut sent, &whole(6..8));
        assert_eq!(counts(&t), (0, 1));
    }

    #[test]
    fn a_state_that_was_overtaken_changes_nothing() {
        let (mut t, mut sent) = (Told::default(), 0);
        run(&mut t, 1, &mut sent, &whole(0..5));
        // the picture of slot 5 comes before the state of slot 4 is repeated, then slot 5's
        t.came(tc(5));
        t.on_state(state(1, 4, 5));
        t.on_state(state(1, 2, 3));
        assert_eq!(t.newest, Some(state(1, 4, 5)));
        t.on_state(state(1, 5, 6));
        run(&mut t, 1, &mut 6, &whole(6..9));
        assert_eq!(counts(&t), (0, 0));
    }

    /// A picture so late that its slot is counted as lost already must not pass for a later one.
    #[test]
    fn a_picture_that_comes_after_it_was_counted_changes_nothing() {
        let (mut t, mut sent) = (Told::default(), 0);
        run(&mut t, 1, &mut sent, &whole(0..5));
        run(&mut t, 1, &mut sent, &[(5, false, true)]);
        run(&mut t, 1, &mut sent, &whole(6..8));
        assert_eq!(counts(&t), (0, 1));
        t.came(tc(5));
        t.came(tc(6));
        run(&mut t, 1, &mut sent, &[(8, false, true)]);
        run(&mut t, 1, &mut sent, &whole(9..11));
        assert_eq!(counts(&t), (0, 2));
    }

    /// Before the first state and after 3 s of pictures without one the sender does not say it;
    /// the counts stay for when it does again.
    #[test]
    fn a_sender_that_says_nothing_is_not_known() {
        let mut t = Told::default();
        for k in 0..200 {
            t.came(tc(k));
        }
        assert_eq!(t.says(), None);
        assert!(
            t.came.is_empty(),
            "nothing is kept for a sender that is silent"
        );
        let mut sent = 0;
        run(&mut t, 1, &mut sent, &whole(200..203));
        run(&mut t, 1, &mut sent, &whole(204..206));
        assert_eq!(counts(&t), (1, 0));
        // slot 205 came after the last state that is counted, 89 more make 90
        for k in 206..295 {
            t.came(tc(k));
            t.came(tc(k));
        }
        assert_eq!(counts(&t), (1, 0), "90 pictures: still said");
        t.came(tc(295));
        assert_eq!(t.says(), None, "an older version runs on the box now");
        t.on_state(state(7, 300, 1));
        assert_eq!(counts(&t), (1, 0));
    }

    #[test]
    fn the_signal_is_the_newest_states() {
        let mut t = Told::default();
        for (k, signal) in [
            (0, None),
            (1, Some(true)),
            (2, Some(false)),
            (3, Some(true)),
        ] {
            t.on_state(SenderState {
                signal,
                ..state(1, k, k as u32)
            });
            assert_eq!(t.says().unwrap().signal, signal);
        }
        t.start_over();
        assert_eq!(t.says(), None);
    }

    #[test]
    fn intervals_round_and_never_go_back() {
        assert_eq!(intervals(tc(0), tc(0)), 0);
        assert_eq!(intervals(tc(0), tc(0) + STEP * 14 / 10), 1);
        assert_eq!(intervals(tc(0), tc(0) + STEP * 16 / 10), 2);
        assert_eq!(intervals(tc(9), tc(0)), 0);
    }
}
