//! Issue 1381 (design 5901213031, receiver slice 2) — an EXECUTABLE C-vs-Rust parity gate for the
//! PENDING relabel (`audio_relabel_pending` / `genlock_audio_relabel_pending`,
//! `audio_step_relabel_pending_starts` / `genlock_audio_step_relabel_pending_starts`, the skew hold's
//! pending state) and the relabel remainder booked on the placement slew (`audio_relabel_book_ns` /
//! `genlock_audio_relabel_book_ns`).
//!
//! Split out of `tests/it/genlock_audio_step_hold_parity_1381.rs` (review round 1, the ~1000-line
//! budget). Like it, this gate lifts the contiguous audio-pairing block of
//! `vendor/obs-studio/libobs/obs-source.c` VERBATIM (the shared `tests/it/genlock_audio_pairing_lift/mod.rs`),
//! compiles it under `-Wall -Wextra -Wconversion -Wformat=2 -Werror`, and requires the scalar vectors
//! and one pending script to give the same result from the C and the Rust authority. The script
//! covers: pending relabels resolved 15 and 90 packets later, a receiver step that misses and then
//! resolves, the one-packet and drift resolution edges, a pause / dup / skipped slot inside a
//! pending, a second relabel-shaped jump inside a pending (folded, then resolved by one step of this
//! box), a raw-clock sender's late step-carrying packet (its lateness folded back on the next
//! packet), a dup / pause / leap that never starts one, a reset packet, a pending ended by a reset
//! and by leaving timecode, the 10 s bound, and a late follow. Slice 3 (design 5902870861,
//! ROZHODNUTÉ 5902983227) adds the one-slot sender-first steps (a stamp jump of one packet − 66 ns
//! and + 34 ns, the two N = +1 jumps on the sender's 100 ns grid), a start only the half-packet age
//! band admits, the band's exact edge (and 5 ms inside it, and one ns past it), a skipped slot at
//! the − 66 ns position, and scalars at the one-packet − 100 ns forward bound. Slice-3 review round
//! 1 adds a late one-slot relabel after a timed-out hold (a follow, never a start), a skipped slot
//! at − 66 ns INSIDE a pending (the held offset stays) and a jump back toward this box's wall that
//! still leaves the age over one packet off (the slice-2 start stays); round 2 adds the late
//! one-slot follow at − 66 ns with its first block 5 ms late (an age just over one packet, which
//! slice 2 read as away), the away guard's exact edge (as far off as the previous packet: no start;
//! 1 ns further: a start) and a backward move of one packet − 50 ns inside a pending (folded: backward
//! a slot starts at one packet). Review round 2 (ROZHODNUTÉ 5903945145) adds the REMEMBERED
//! unmatched step: a 34 ms step released early by alternating arrival jitter, then its one-slot follow
//! 60 s later (never a start, the memory cleared), the away guard's far bound from a timed-out +100 ms
//! pending (landing on it and 1 ns past), the edge with this box's offset moved by ±1 ms, and scalars
//! of the follow window (its size edge, sign, expiry and saturation). It FAILS LOUDLY when no C
//! compiler is present.

use camera_box::genlock_audio_pairing::{
    audio_relabel_book_ns, audio_relabel_pending, audio_stamp_age_ns, audio_step_hold,
    audio_step_relabel_pending_starts, audio_step_unmatched_follow, AudioStepHold,
    AudioStepRelease, AUDIO_RELABEL_ARRIVAL_JITTER_NS, AUDIO_STEP_HOLD_MAX_NS,
    AUDIO_STEP_NOMINAL_REANCHOR_NS, AUDIO_STEP_NOMINAL_WARM_PACKETS,
};
use camera_box::genlock_wall_step::WALL_STEP_MIN_NS;

use crate::genlock_audio_pairing_lift;
use genlock_audio_pairing_lift::{compile, i64_lit, lift_block, run_lines};

const PACKET: u64 = 33_333_333;
const WALL: u64 = 1_790_000_000_123_456_789;
const MONO: u64 = 86_400_000_000_000;
const OFF: i64 = (MONO as i64).wrapping_sub(WALL as i64);

/// One packet: (timecode, live offset, raw stamp, packet duration, now, timeline reset).
type Pkt = (bool, i64, u64, u64, u64, bool);

/// Packets that warm the nominal age up after a seed (plus the seed itself).
const WARM: u64 = AUDIO_STEP_NOMINAL_WARM_PACKETS as u64 + 1;

/// A packet outside timecode mode: clears the state.
fn clear(v: &mut Vec<Pkt>) {
    v.push((false, 7, WALL, PACKET, MONO, false));
}

/// The Rust hold's state after the packets so far (a row that needs an exact edge computes it here).
fn state_after(v: &[Pkt]) -> AudioStepHold {
    let mut s = AudioStepHold::default();
    for &(tc, off, raw, pkt, now, rst) in v {
        audio_step_hold(&mut s, tc, off, raw, pkt, now, rst, WALL_STEP_MIN_NS);
    }
    s
}

/// A relabelling sender's stamp jump at a wall step: N = floor(S / slot) slots, toward −∞.
fn relabel_stamp_jump(step_ns: i64) -> i64 {
    let n = (i128::from(step_ns) * 30).div_euclid(1_000_000_000) as i64;
    n * 1_000_000_000 / 30
}

/// Pending relabels and every shape that must NOT start one, on top of the hold script. The sender
/// re-phases its emit r earlier at each relabel (cumulative), so the stamps' age returns to its
/// nominal once this box's own step follows.
fn pending_sequence() -> Vec<Pkt> {
    let mut v: Vec<Pkt> = Vec::new();
    let mut k: u64 = 3_000_000;
    let (mut off, mut shift, mut early) = (OFF, 0_i64, 0_u64);
    let take = |v: &mut Vec<Pkt>, k: &mut u64, off: i64, shift: i64, early: u64, reset: bool| {
        let now = MONO + *k * PACKET - early;
        let raw = (WALL + *k * PACKET).wrapping_add(shift as u64);
        v.push((true, off, raw, PACKET, now, reset));
        *k += 1;
    };
    for _ in 0..WARM + 5 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    // the sender steps first, this box follows 15 or 90 packets later (0.5 s / 3 s)
    for (step, lag) in [
        (260_000_000_i64, 15_u64),
        (682_474_000, 90),
        (-1_500_000_000, 15),
        (2_500_000_000, 90),
    ] {
        let jump = relabel_stamp_jump(step);
        shift += jump;
        early += (step - jump) as u64;
        for _ in 0..=lag {
            take(&mut v, &mut k, off, shift, early, false);
        }
        off -= step;
        for _ in 0..5 {
            take(&mut v, &mut k, off, shift, early, false);
        }
    }
    // a receiver step that misses the jump (still pending), then the rest of it (resolved)
    let jump = relabel_stamp_jump(682_474_000);
    shift += jump;
    early += (682_474_000 - jump) as u64;
    take(&mut v, &mut k, off, shift, early, false);
    off -= 100_000_000;
    take(&mut v, &mut k, off, shift, early, false);
    off -= 582_474_000;
    for _ in 0..5 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    // the resolution edges: a receiver step exactly one packet off the jump stays pending (strict),
    // the rest of it resolves; then a jump of one packet + 1 ms whose offset only DRIFTS (0.5 ms per
    // packet, never a step) onto the held offset stays pending
    let p = PACKET as i64;
    shift += 666_666_666;
    take(&mut v, &mut k, off, shift, early, false);
    off -= 666_666_666 + p;
    take(&mut v, &mut k, off, shift, early, false);
    off += p;
    for _ in 0..3 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    shift += p + 1_000_000;
    take(&mut v, &mut k, off, shift, early, false);
    for _ in 0..6 {
        off -= 500_000;
        take(&mut v, &mut k, off, shift, early, false);
    }
    clear(&mut v);
    for _ in 0..WARM + 5 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    // review round 1: a pause, a duplicated slot and a skipped slot INSIDE a pending never move its
    // held offset (only a relabel-shaped jump does), so this box's own step still resolves it
    let jump = relabel_stamp_jump(682_474_000);
    shift += jump;
    early += (682_474_000 - jump) as u64;
    for _ in 0..4 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    k += 15;
    take(&mut v, &mut k, off, shift, early, false);
    let (dup_raw, dup_now) = {
        let l = v.last().expect("a packet");
        (l.2, l.4 + 3_000_000)
    };
    v.push((true, off, dup_raw, PACKET, dup_now, false));
    take(&mut v, &mut k, off, shift, early, false);
    k += 1;
    take(&mut v, &mut k, off, shift, early, false);
    off -= 682_474_000;
    for _ in 0..3 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    // a second relabel-shaped jump inside a pending (the sender's box steps again by 110 ms: 3 slots,
    // continuous arrival) moves the held offset with it, so one step of this box by both resolves it
    shift += jump;
    early += (682_474_000 - jump) as u64;
    for _ in 0..3 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    let again = relabel_stamp_jump(110_000_000);
    shift += again;
    early += (110_000_000 - again) as u64;
    for _ in 0..3 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    off -= 682_474_000 + 110_000_000;
    for _ in 0..3 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    // review round 2: a raw-clock sender steps first and submits the step-carrying packet 8 ms late
    // (its stamp and its arrival); the next on-time packet's -8 ms move folds back, so this box's
    // step resolves the pending with no residual
    let late = 8_000_000_u64;
    shift += 682_474_000;
    let raw = (WALL + k * PACKET).wrapping_add(shift as u64) + late;
    v.push((
        true,
        off,
        raw,
        PACKET,
        MONO + k * PACKET - early + late,
        false,
    ));
    k += 1;
    for _ in 0..5 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    off -= 682_474_000;
    for _ in 0..3 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    // slice 3 (ROZHODNUTÉ 5902983227): a sender-first step of ONE slot. On the sender's 100 ns grid
    // an N = +1 relabel jumps one packet − 66 ns or one packet + 34 ns; this box's own step of
    // −(one slot + r) resolves it
    for (jump, step, lag) in [(p - 66, 40_000_000_i64, 15_u64), (p + 34, 60_000_000, 90)] {
        shift += jump;
        early += (step - jump) as u64;
        for _ in 0..=lag {
            take(&mut v, &mut k, off, shift, early, false);
        }
        off -= step;
        for _ in 0..5 {
            take(&mut v, &mut k, off, shift, early, false);
        }
    }
    // the half-packet age band: a jump over one packet whose packet arrives 10 ms late (its age
    // −24.3 ms, inside the old one-packet band); this box's step 5 ms past the jump resolves it
    let jump = p + 1_000_000;
    shift += jump;
    let raw = (WALL + k * PACKET).wrapping_add(shift as u64);
    v.push((
        true,
        off,
        raw,
        PACKET,
        MONO + k * PACKET - early + 10_000_000,
        false,
    ));
    k += 1;
    for _ in 0..5 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    off -= jump + 5_000_000;
    for _ in 0..3 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    // a skipped slot on the same grid position (one packet − 66 ns, its arrival gapping one packet):
    // never pending
    k += 1;
    shift -= 66;
    for _ in 0..3 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    // the half-packet age band's edge: a backward jump of one packet + 1 ms arriving early, its age
    // exactly half a packet (strict: no start), 5 ms inside the band (no start), one ns past it
    // (starts). `edge` is the arrival shift that puts the age on half a packet (p / 2 truncates)
    let jump = -p - 1_000_000;
    let edge = p / 2 - p - 1_000_000;
    for late in [edge, edge - 5_000_000, edge + 1] {
        clear(&mut v);
        for _ in 0..WARM + 5 {
            take(&mut v, &mut k, off, shift, early, false);
        }
        shift += jump;
        let raw = (WALL + k * PACKET).wrapping_add(shift as u64);
        let now = ((MONO + k * PACKET - early) as i64 + late) as u64;
        v.push((true, off, raw, PACKET, now, false));
        k += 1;
        for _ in 0..3 {
            take(&mut v, &mut k, off, shift, early, false);
        }
    }
    clear(&mut v);
    for _ in 0..WARM + 5 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    // review round 1 (slice 3): this box steps first by 60 ms and its hold times out; the sender's
    // late one-slot relabel then moves the age back TOWARD the nominal, 26.7 ms off on its first block
    // (inside one packet, over half a packet): never a pending start
    off -= 60_000_000;
    for _ in 0..AUDIO_STEP_HOLD_MAX_NS.div_ceil(PACKET) + 3 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    let jump = relabel_stamp_jump(60_000_000);
    shift += jump;
    take(&mut v, &mut k, off, shift, early, false);
    early += (60_000_000 - jump) as u64;
    for _ in 0..3 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    clear(&mut v);
    for _ in 0..WARM + 5 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    // a skipped slot at the − 66 ns grid position INSIDE a pending (its arrival one packet late):
    // the held offset stays, and this box's step resolves the pending with −r
    let jump = relabel_stamp_jump(682_474_000);
    shift += jump;
    early += (682_474_000 - jump) as u64;
    for _ in 0..3 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    k += 1;
    shift -= 66;
    for _ in 0..3 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    off -= 682_474_000;
    for _ in 0..3 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    // a pending this box never follows (timed out, the age −682 ms off); the sender's box then steps
    // back 300 ms first: its jump TOWARD this box's wall still leaves the age over one packet off,
    // so the slice-2 pending start stays
    clear(&mut v);
    for _ in 0..WARM + 5 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    let jump = relabel_stamp_jump(682_474_000);
    shift += jump;
    early += (682_474_000 - jump) as u64;
    for _ in 0..AUDIO_STEP_HOLD_MAX_NS.div_ceil(PACKET) + 3 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    shift += relabel_stamp_jump(-300_000_000);
    for _ in 0..3 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    clear(&mut v);
    for _ in 0..WARM + 5 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    // review round 2 (slice 3): the same late follow, 66 ms at the − 66 ns grid position, its first
    // block 5 ms late: r + 5 ms passes one packet, which slice 2 read as away -- still never a start
    off -= 66_000_000;
    for _ in 0..AUDIO_STEP_HOLD_MAX_NS.div_ceil(PACKET) + 3 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    shift += PACKET as i64 - 66;
    take(&mut v, &mut k, off, shift, early - 5_000_000, false);
    early += (66_000_000 - (PACKET as i64 - 66)) as u64;
    for _ in 0..3 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    clear(&mut v);
    for _ in 0..WARM + 5 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    // review round 2 (slice 3): the away guard's exact edge. A packet 20 ms late (its age +20 ms, no
    // stamp jump), then a 40 ms forward stamp jump whose age lands EXACTLY as far off on the other
    // side: not further off, never a start; on a second try 1 ns further, a start
    // (review round 2: and with this box's offset moved by ±1 ms on the edge packet -- the previous
    // packet's age is read through the offset it was mapped through)
    for (further, off_move) in [
        (0_u64, 0_i64),
        (1, 0),
        (0, -1_000_000),
        (1, -1_000_000),
        (0, 1_000_000),
        (1, 1_000_000),
    ] {
        take(&mut v, &mut k, off, shift, early - 20_000_000, false);
        let s = state_after(&v);
        let prev_dev = audio_stamp_age_ns(s.prev_arrival_ns, s.prev_raw_ns, s.prev_off_ns)
            .wrapping_sub(s.nominal_age_ns);
        shift += 40_000_000;
        let raw = (WALL + k * PACKET).wrapping_add(shift as u64);
        let edge_off = off + off_move;
        let now = raw
            .wrapping_add(edge_off as u64)
            .wrapping_add(s.nominal_age_ns as u64)
            .wrapping_sub(prev_dev as u64)
            .wrapping_sub(further);
        assert_eq!(
            audio_step_relabel_pending_starts(
                &s,
                true,
                edge_off,
                raw,
                PACKET,
                now,
                WALL_STEP_MIN_NS
            ),
            further == 1,
            "the edge row must sit on the away guard's edge"
        );
        v.push((true, edge_off, raw, PACKET, now, false));
        k += 1;
        clear(&mut v);
        for _ in 0..WARM + 5 {
            take(&mut v, &mut k, off, shift, early, false);
        }
    }
    // review round 2 (slice 3): inside a pending a BACKWARD stamp move just under one packet (one
    // packet − 50 ns) folds like the skew hold's -- backward a slot starts at one packet (a duplicated
    // slot) -- so this box's step then misses the held offset by exactly that fold
    let jump = relabel_stamp_jump(682_474_000);
    shift += jump;
    early += (682_474_000 - jump) as u64;
    for _ in 0..3 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    shift -= PACKET as i64 - 50;
    for _ in 0..3 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    off -= 682_474_000;
    for _ in 0..3 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    clear(&mut v);
    for _ in 0..WARM + 5 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    // review round 2 (ROZHODNUTÉ 5903945145): the away guard's far bound. The sender's box steps
    // +100 ms first and this box never follows (the pending times out, the age sits 100 ms off); the
    // sender's box then steps back so the age lands exactly one packet + the budget off (no start),
    // and on a second try 1 ns further (a start)
    let far = (PACKET + AUDIO_RELABEL_ARRIVAL_JITTER_NS) as i64;
    for lands in [far, far + 1] {
        shift += 100_000_000;
        for _ in 0..AUDIO_STEP_HOLD_MAX_NS.div_ceil(PACKET) + 3 {
            take(&mut v, &mut k, off, shift, early, false);
        }
        shift -= 100_000_000 - lands;
        for _ in 0..3 {
            take(&mut v, &mut k, off, shift, early, false);
        }
        clear(&mut v);
        for _ in 0..WARM + 5 {
            take(&mut v, &mut k, off, shift, early, false);
        }
    }
    // review round 2 (ROZHODNUTÉ 5903945145): this box steps +34 ms first, its packets alternate
    // 2 ms / 0 ms early, so the skew hold releases EARLY on the age test and the nominal tracks the
    // unmatched step for 60 s; the sender's one-slot follow (the − 66 ns grid position) then clears the
    // remembered step and never starts a pending
    off -= 34_000_000;
    take(&mut v, &mut k, off, shift, early, false);
    for i in 0..1801_u64 {
        let e = if i % 2 == 0 { early + 2_000_000 } else { early };
        take(&mut v, &mut k, off, shift, e, false);
    }
    shift += PACKET as i64 - 66;
    for i in 0..4_u64 {
        let e = if i % 2 == 0 { early } else { early + 2_000_000 };
        take(&mut v, &mut k, off, shift, e, false);
    }
    clear(&mut v);
    for _ in 0..WARM + 5 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    // review round 2 (ROZHODNUTÉ 5903945145): the stamps follow a 60 ms step to EXACTLY one packet
    // short (released, never remembered); then a 60 ms step that times out (remembered) and a 20 ms
    // stamp move of the follow's sign that is no whole slot (the memory stays)
    off -= 60_000_000;
    take(&mut v, &mut k, off, shift, early, false);
    shift += 60_000_000 - PACKET as i64;
    for _ in 0..3 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    clear(&mut v);
    for _ in 0..WARM + 5 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    off -= 60_000_000;
    for _ in 0..AUDIO_STEP_HOLD_MAX_NS.div_ceil(PACKET) + 3 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    shift += 20_000_000;
    for _ in 0..3 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    clear(&mut v);
    for _ in 0..WARM + 5 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    // a duplicated slot (the same stamp 3 ms later), a pause, a stamp leap: never pending
    let (dup_raw, dup_now) = {
        let l = v.last().expect("a packet");
        (l.2, l.4 + 3_000_000)
    };
    v.push((true, off, dup_raw, PACKET, dup_now, false));
    take(&mut v, &mut k, off, shift, early, false);
    k += 15;
    take(&mut v, &mut k, off, shift, early, false);
    k += 1;
    shift += 47_000_000;
    take(&mut v, &mut k, off, shift, early, false);
    for _ in 0..3 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    clear(&mut v);
    // a pending relabel's fingerprint on a packet that reset the timeline (the ingest did not
    // continue it): never a pending start
    for _ in 0..WARM + 5 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    shift += relabel_stamp_jump(2_500_000_000);
    take(&mut v, &mut k, off, shift, early, true);
    take(&mut v, &mut k, off, shift, early, false);
    clear(&mut v);
    // a pending relabel ended by a timeline reset, and one ended by leaving timecode mode
    for end_by_reset in [true, false] {
        for _ in 0..WARM + 5 {
            take(&mut v, &mut k, off, shift, early, false);
        }
        shift += relabel_stamp_jump(682_474_000);
        take(&mut v, &mut k, off, shift, early, false);
        take(&mut v, &mut k, off, shift, early, false);
        if end_by_reset {
            take(&mut v, &mut k, off, shift, early, true);
        }
        clear(&mut v);
    }
    // a pending relabel no receiver step follows: released at the bound (one packet past it)
    for _ in 0..WARM + 5 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    shift += relabel_stamp_jump(-682_474_000);
    for _ in 0..AUDIO_STEP_HOLD_MAX_NS.div_ceil(PACKET) + 3 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    clear(&mut v);
    // a receiver-first step whose sender never follows (held, then placed at the bound); the
    // sender's LATE follow brings the age back to the nominal: never a pending relabel
    for _ in 0..WARM + 5 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    off -= 682_474_000;
    for _ in 0..AUDIO_STEP_HOLD_MAX_NS.div_ceil(PACKET) + 3 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    shift += 682_474_000;
    for _ in 0..3 {
        take(&mut v, &mut k, off, shift, early, false);
    }
    v
}

#[test]
fn c_audio_relabel_pending_matches_the_rust_authority_1381() {
    let block = lift_block();
    for helper in [
        "static inline bool genlock_audio_relabel_pending(",
        "static inline bool genlock_audio_step_relabel_pending_starts(",
        "static inline int64_t genlock_audio_relabel_book_ns(",
        "static inline bool genlock_audio_step_unmatched_follow(",
        "static inline void genlock_audio_step_remember_unmatched(",
    ] {
        assert!(
            block.contains(helper),
            "issue 1381: `{helper}` is no longer inside the contiguous audio-pairing block"
        );
    }
    let p = PACKET;
    let m = WALL_STEP_MIN_NS;
    let pendings: Vec<(i64, u64, u64, i64)> = vec![
        (233_333_333, p - 26_666_667, p, m),
        (666_666_666, p - 15_807_334, p, m),
        (-1_500_000_000, p, p, m),
        (2_500_000_000, p, p, m),
        (666_666_666, p + 15_000_000, p, m),
        (666_666_666, p + 15_000_001, p, m),
        (-(p as i64), 3_000_000, p, m),
        (p as i64, p, p, m),
        (p as i64 + 1, p, p, m),
        (-(p as i64) - 1, 0, p, m),
        (3_000_000, p, p, m),
        (500_000_000, 533_333_333, p, m),
        (80_000_000, 66_666_666, p, m),
        (m, 1_000_000, 1_000_000, m),
        (m + 1, 1_000_000, 1_000_000, m),
        // slice 3: a forward jump down to one packet − 100 ns (one NDI unit), backward still over
        (p as i64 - 66, p, p, m),
        (p as i64 + 34, p, p, m),
        (p as i64 - 100, p, p, m),
        (p as i64 - 101, p, p, m),
        (-(p as i64 - 66), p, p, m),
        (p as i64 - 66, 2 * p, p, m),
        (p as i64 - 66, p + 15_000_000, p, m),
        (p as i64 - 66, p + 15_000_001, p, m),
        (3, 0, 50, 2),
        (-3, 0, 50, 2),
        (i64::MIN, 0, 1, 0),
        (i64::MIN, u64::MAX, u64::MAX, 0),
        (i64::MAX, u64::MAX, u64::MAX - 1, m),
        (5, 0, 1, i64::MIN),
    ];
    // ROZHODNUTÉ 5903945145: the remembered step's follow window (memory, remembered at, stamp jump,
    // packet, now) -- its size edge, the sign, a zero jump or memory, the expiry and saturation
    let far = (p + AUDIO_RELABEL_ARRIVAL_JITTER_NS) as i64;
    let w = AUDIO_STEP_NOMINAL_REANCHOR_NS;
    let follows: Vec<(i64, u64, i64, u64, u64)> = vec![
        (-34_000_000, 1_000, p as i64 - 66, p, 2_000),
        (-34_000_000, 1_000, -(p as i64 - 66), p, 2_000),
        (36_000_000, 1_000, -66_666_667, p, 2_000),
        (36_000_000, 1_000, 66_666_667, p, 2_000),
        (-60_000_000, 0, 60_000_000 + far, p, 5),
        (-60_000_000, 0, 60_000_000 + far + 1, p, 5),
        (-60_000_000, 0, 60_000_000 - far, p, 5),
        (-60_000_000, 0, 60_000_000 - far - 1, p, 5),
        (-34_000_000, 1_000, 0, p, 2_000),
        (36_000_000, 1_000, 0, p, 2_000),
        (-34_000_000, 1_000, -10_000_000, p, 2_000),
        (0, 1_000, 33_000_000, p, 2_000),
        (-34_000_000, 1_000, p as i64, p, 1_000 + w - 1),
        (-34_000_000, 1_000, p as i64, p, 1_000 + w),
        (-34_000_000, 5, p as i64, p, 3),
        (i64::MIN, 0, i64::MAX, u64::MAX, 1),
        (i64::MAX, 0, i64::MIN, u64::MAX - 1, 1),
    ];
    let books: Vec<(i64, bool, bool, bool)> = vec![
        (-15_807_333, true, true, true),
        (-26_666_667, true, true, true),
        (13_333_333, true, true, true),
        (-15_807_333, false, true, true),
        (-15_807_333, true, false, true),
        (-15_807_333, true, true, false),
        (i64::MIN, true, true, true),
        (i64::MAX, false, false, false),
    ];
    let b = |v: bool| u8::from(v);
    let mut body = String::new();
    for (sj, gap, pkt, min) in &pendings {
        body.push_str(&format!(
            "    printf(\"%d\\n\", genlock_audio_relabel_pending({}, {gap}ull, {pkt}ull, {}) ? 1 : 0);\n",
            i64_lit(*sj),
            i64_lit(*min)
        ));
    }
    for (u, at, sj, pkt, now) in &follows {
        body.push_str(&format!(
            "    printf(\"%d\\n\", genlock_audio_step_unmatched_follow({}, {at}ull, {}, {pkt}ull, {now}ull) ? 1 : 0);\n",
            i64_lit(*u),
            i64_lit(*sj)
        ));
    }
    for (mv, rl, ap, tc) in &books {
        body.push_str(&format!(
            "    printf(\"%lld\\n\", (long long)genlock_audio_relabel_book_ns({}, {}, {}, {}));\n",
            i64_lit(*mv),
            b(*rl),
            b(*ap),
            b(*tc)
        ));
    }
    let seq = pending_sequence();
    let tcs: Vec<String> = seq.iter().map(|p| b(p.0).to_string()).collect();
    let offs: Vec<String> = seq.iter().map(|p| i64_lit(p.1)).collect();
    let raws: Vec<String> = seq.iter().map(|p| format!("{}ull", p.2)).collect();
    let pkts: Vec<String> = seq.iter().map(|p| format!("{}ull", p.3)).collect();
    let nows: Vec<String> = seq.iter().map(|p| format!("{}ull", p.4)).collect();
    let resets: Vec<String> = seq.iter().map(|p| b(p.5).to_string()).collect();
    body.push_str(&format!(
        r#"    static const int tc[] = {{ {} }};
    static const int64_t off[] = {{ {} }};
    static const uint64_t raw[] = {{ {} }};
    static const uint64_t pkt[] = {{ {} }};
    static const uint64_t now[] = {{ {} }};
    static const int rst[] = {{ {} }};
    bool active = false, pending = false;
    int64_t prev_off = 0, nominal = 0, held = 0, step = 0;
    uint64_t prev_raw = 0, prev_pkt = 0, dev_since = 0, start = 0, prev_arrival = 0;
    uint32_t warm = 0;
    int64_t unmatched = 0;
    uint64_t unmatched_at = 0;
    for (size_t i = 0; i < sizeof(tc) / sizeof(tc[0]); i++) {{
        int64_t use = 0;
        const bool starts = genlock_audio_step_relabel_pending_starts(active, prev_off, prev_raw, prev_pkt,
                                                                      prev_arrival, nominal, unmatched,
                                                                      unmatched_at, tc[i] != 0, off[i], raw[i],
                                                                      pkt[i], now[i], {min}ll);
        const int release = genlock_audio_step_hold(&active, &prev_off, &prev_raw, &prev_pkt, &nominal, &dev_since,
                                                    &warm, &held, &start, &step, &prev_arrival, &pending,
                                                    &unmatched, &unmatched_at, tc[i] != 0, off[i], raw[i], pkt[i],
                                                    now[i], rst[i] != 0, {min}ll, &use);
        printf("%d %d %lld %d %d %lld %lld %llu %lld %llu\n", starts ? 1 : 0, release, (long long)use,
               active ? 1 : 0, pending ? 1 : 0, (long long)held, (long long)step, (unsigned long long)prev_arrival,
               (long long)unmatched, (unsigned long long)unmatched_at);
    }}
"#,
        tcs.join(", "),
        offs.join(", "),
        raws.join(", "),
        pkts.join(", "),
        nows.join(", "),
        resets.join(", "),
        min = WALL_STEP_MIN_NS
    ));
    let out = run_lines(&compile(&block, &body, "relabel_pending_1381"));
    let mut want: Vec<String> = pendings
        .iter()
        .map(|&(sj, gap, pkt, min)| u8::from(audio_relabel_pending(sj, gap, pkt, min)).to_string())
        .collect();
    for &(u, at, sj, pkt, now) in &follows {
        let s = AudioStepHold {
            unmatched_ns: u,
            unmatched_at_ns: at,
            ..AudioStepHold::default()
        };
        want.push(u8::from(audio_step_unmatched_follow(&s, sj, pkt, now)).to_string());
    }
    want.extend(
        books
            .iter()
            .map(|&(mv, rl, ap, tc)| audio_relabel_book_ns(mv, rl, ap, tc).to_string()),
    );
    let mut s = AudioStepHold::default();
    let (mut starts_n, mut resolved, mut timed_out, mut reset) = (0, 0, 0, 0);
    let (mut remembered, mut followed) = (0, 0);
    for &(tc, off, raw, pkt, now, rst) in &seq {
        let starts =
            audio_step_relabel_pending_starts(&s, tc, off, raw, pkt, now, WALL_STEP_MIN_NS);
        let had_memory = s.unmatched_ns != 0;
        // the flag is kept after a release (the log's pending=): a running pending needs `active`
        let was_pending = s.active && s.relabel_pending;
        let (use_off, release) =
            audio_step_hold(&mut s, tc, off, raw, pkt, now, rst, WALL_STEP_MIN_NS);
        starts_n += usize::from(starts && s.active && s.relabel_pending);
        remembered += usize::from(!had_memory && s.unmatched_ns != 0);
        followed += usize::from(had_memory && s.unmatched_ns == 0 && tc);
        if was_pending {
            match release {
                AudioStepRelease::RelabelPending => resolved += 1,
                AudioStepRelease::Timeout => timed_out += 1,
                AudioStepRelease::Reset => reset += 1,
                _ => {}
            }
        }
        want.push(format!(
            "{} {} {use_off} {} {} {} {} {} {} {}",
            u8::from(starts),
            release as u8,
            u8::from(s.active),
            u8::from(s.relabel_pending),
            s.held_off_ns,
            s.step_ns,
            s.prev_arrival_ns,
            s.unmatched_ns,
            s.unmatched_at_ns
        ));
    }
    assert_eq!(out.len(), want.len(), "issue 1381: line count");
    for (i, (c, r)) in out.iter().zip(&want).enumerate() {
        assert_eq!(
            c, r,
            "issue 1381: the C pending relabel diverged from the Rust authority at line {i}"
        );
    }
    // the script must reach every pending path, or the gate proves less than it says
    assert!(
        starts_n >= 14 && resolved >= 11 && timed_out >= 1 && reset >= 2,
        "issue 1381: the script reaches {starts_n} pending starts, {resolved} resolved, {timed_out} \
         timed out, {reset} reset"
    );
    // ROZHODNUTÉ 5903945145: an unmatched step is remembered, and its follow clears it
    assert!(
        remembered >= 1 && followed >= 1,
        "issue 1381: the script reaches {remembered} remembered unmatched steps, {followed} followed"
    );
}
