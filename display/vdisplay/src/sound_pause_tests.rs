use super::*;
use crate::audio::UNDERRUN_LOG_EVERY;

const MS: i64 = 10_000;
/// 22.12.2026 in the SDK's 100 ns units since 1970.
const T0: i64 = 17_979_000_000_000_000;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// The next sound frame, `length_ms` long, submitted at `stamp`.
fn note(a: &mut Arrivals, length_ms: u64, stamp: i64, at: Instant, dropped: i64) -> Option<Pause> {
    a.note(ms(length_ms), stamp, at, dropped)
}

/// The pause before the second of two frames `lengths` long that arrive `arrivals_ms` apart.
fn second(lengths: (u64, u64), arrivals_ms: u64, stamps: (i64, i64)) -> Option<Pause> {
    let t = Instant::now();
    let mut a = Arrivals::default();
    assert_eq!(note(&mut a, lengths.0, stamps.0, t, 0), None, "the first");
    note(&mut a, lengths.1, stamps.1, t + ms(arrivals_ms), 0)
}

#[test]
fn frames_in_time_and_small_jitter_are_no_pause() {
    // the limit: one and a half times the frame's length and 10 ms
    for (length, last_good) in [(20, 40), (21, 41), (33, 59)] {
        for good in [0, length, last_good] {
            let got = second((length, length), good, (T0, T0));
            assert_eq!(got, None, "{length} ms frames, {good} ms apart");
        }
        let got = second((length, length), last_good + 1, (T0, T0));
        assert!(got.is_some(), "{length} ms frames, {last_good} + 1 ms");
    }
}

#[test]
fn a_source_with_changing_frame_lengths_is_measured_by_the_longer_one() {
    for lengths in [(20, 100), (100, 20)] {
        assert_eq!(second(lengths, 160, (T0, T0)), None, "{lengths:?}");
        let p = second(lengths, 161, (T0, T0)).unwrap();
        assert_eq!(p.frame, ms(100), "{lengths:?}");
    }
}

#[test]
fn a_pause_carries_both_lengths_and_every_frame_is_the_next_ones_predecessor() {
    let t = Instant::now();
    let mut a = Arrivals::default();
    note(&mut a, 20, T0, t, 0);
    note(&mut a, 20, T0 + 20 * MS, t + ms(20), 0);
    assert_eq!(
        note(&mut a, 20, T0 + 460 * MS, t + ms(462), 0),
        Some(Pause {
            arrivals: ms(442),
            sender: Some(ms(440)),
            stamp: Some((T0 + 460 * MS) * 100),
            frame: ms(20),
            dropped: 0,
        })
    );
    assert_eq!(note(&mut a, 20, T0 + 480 * MS, t + ms(482), 0), None);
}

#[test]
fn a_missing_or_backward_stamp_leaves_the_senders_side_unknown() {
    let undefined = i64::MAX; // NDIlib_recv_timestamp_undefined
    for stamps in [
        (undefined, T0),
        (T0, undefined),
        (undefined, undefined),
        (0, T0),
        (T0, 0),
        (T0, T0 - 1),
    ] {
        let p = second((20, 20), 440, stamps).unwrap();
        assert_eq!((p.arrivals, p.sender), (ms(440), None), "{stamps:?}");
        assert_eq!(p.cause(), Cause::Unknown, "{stamps:?}");
    }
    let p = second((20, 20), 440, (T0, T0)).unwrap();
    assert_eq!(p.sender, Some(Duration::ZERO), "the same stamp is known");
}

#[test]
fn the_stamps_say_who_paused() {
    let cause = |arrivals, sender| {
        Pause {
            arrivals: ms(arrivals),
            sender: Some(ms(sender)),
            stamp: None,
            frame: ms(20),
            dropped: 0,
        }
        .cause()
    };
    assert_eq!(cause(440, 440), Cause::Sender);
    assert_eq!(cause(440, 20), Cause::Way);
    // the frame before was late itself: the sender's gap is the longer one
    assert_eq!(cause(100, 440), Cause::Sender);
    // the sender's side is in time up to the limit an arrival has (40 ms)
    assert_eq!(cause(440, 40), Cause::Way);
    assert_eq!(cause(440, 41), Cause::Both);
    // the way may add what an arrival may be late (20 ms)
    assert_eq!(cause(440, 420), Cause::Sender);
    assert_eq!(cause(440, 419), Cause::Both);
    // neither alone is a pause, together they are
    assert_eq!(cause(50, 35), Cause::Both);
}

#[test]
fn the_line_names_both_lengths_and_what_follows() {
    let line = |count, sender| {
        pause_line(
            Kind::Sound,
            count,
            &Pause {
                arrivals: ms(440),
                sender,
                stamp: None,
                frame: ms(20),
                dropped: 0,
            },
        )
    };
    assert_eq!(
        line(1, Some(ms(438))),
        "audio: 1 pause(s) in the sound since the last such line, the longest: 440 ms between two arrivals, 438 ms between the sender's stamps (a frame is 20 ms): the sender's stamps pause too: the sender paused, or a frame was lost on the way"
    );
    assert_eq!(
        line(3, Some(ms(21))),
        "audio: 3 pause(s) in the sound since the last such line, the longest: 440 ms between two arrivals, 21 ms between the sender's stamps (a frame is 20 ms): the sender's stamps do not pause: the sound came late after the sender handed it to NDI (its machine, the way, or vdisplay)"
    );
    assert_eq!(
        line(1, Some(ms(200))),
        "audio: 1 pause(s) in the sound since the last such line, the longest: 440 ms between two arrivals, 200 ms between the sender's stamps (a frame is 20 ms): the sender's stamps pause for a part of it: the sender paused or a frame was lost on the way, and the rest came late after the sender handed it to NDI (its machine, the way, or vdisplay)"
    );
    assert_eq!(
        line(1, None),
        "audio: 1 pause(s) in the sound since the last such line, the longest: 440 ms between two arrivals, unknown between the sender's stamps (a frame is 20 ms): whether the sender paused is unknown, a stamp is missing or they go backwards"
    );
}

#[test]
fn pauses_are_logged_at_most_once_per_period_with_the_longest_and_their_number() {
    let pause = |arrivals, sender| Pause {
        arrivals: ms(arrivals),
        sender: Some(ms(sender)),
        stamp: None,
        frame: ms(20),
        dropped: 0,
    };
    let t = Instant::now();
    let mut log = PauseLog::default();
    assert_eq!(log.to_log(t), None, "nothing to log");
    log.note(pause(80, 80));
    assert_eq!(
        log.to_log(t),
        Some(pause_line(Kind::Sound, 1, &pause(80, 80)))
    );
    assert_eq!(log.to_log(t + UNDERRUN_LOG_EVERY), None, "nothing since");
    for p in [pause(100, 100), pause(300, 20), pause(300, 300)] {
        log.note(p);
    }
    log.note(pause(90, 90));
    let soon = t + UNDERRUN_LOG_EVERY - ms(1);
    assert_eq!(log.to_log(soon), None, "not due yet");
    let due = t + UNDERRUN_LOG_EVERY;
    assert_eq!(
        log.to_log(due),
        Some(pause_line(Kind::Sound, 4, &pause(300, 20))),
        "the first of the longest"
    );
    // the count and the longest start over, and the period runs from this line
    log.note(pause(70, 70));
    assert_eq!(log.to_log(due + UNDERRUN_LOG_EVERY - ms(1)), None);
    assert_eq!(
        log.to_log(due + UNDERRUN_LOG_EVERY),
        Some(pause_line(Kind::Sound, 1, &pause(70, 70)))
    );
}

/// The count is compared with the one at the frame before: what was thrown away earlier, with no
/// pause, is not laid on a pause of the sender hours later.
#[test]
fn only_the_frames_thrown_away_in_the_pause_itself_count() {
    let t = Instant::now();
    let mut a = Arrivals::default();
    // 5 before the first frame, 7 more at a frame in time
    assert_eq!(note(&mut a, 20, T0, t, 5), None);
    assert_eq!(note(&mut a, 20, T0 + 20 * MS, t + ms(20), 12), None);
    let p = note(&mut a, 20, T0 + 343 * MS, t + ms(343), 12).unwrap();
    assert_eq!((p.dropped, p.cause()), (0, Cause::Sender));
    let p = note(&mut a, 20, T0 + 700 * MS, t + ms(700), 14).unwrap();
    assert_eq!(p.dropped, 2);
    // a count that went backwards is no loss
    let p = note(&mut a, 20, T0 + 1200 * MS, t + ms(1200), 0).unwrap();
    assert_eq!(p.dropped, 0);
}

/// Each thrown-away frame is one frame's length of the stamps' gap (seen with the real SDK: 24
/// frames of 33.3 ms, 833 ms between the stamps). What is left of the gap is the sender's own.
#[test]
fn frames_thrown_away_explain_only_their_own_length_of_the_senders_gap() {
    let pause = |arrivals, sender, dropped| Pause {
        arrivals: ms(arrivals),
        sender,
        stamp: None,
        frame: ms(20),
        dropped,
    };
    for (sender, dropped, want) in [
        // one frame's length left, then the limit of 40 ms, then more
        (Some(ms(440)), 21, Cause::Way),
        (Some(ms(440)), 20, Cause::Way),
        (Some(ms(440)), 19, Cause::Both),
        (Some(ms(440)), 1, Cause::Both),
        // the thrown-away frames' length is more than the whole gap
        (Some(ms(440)), u32::MAX, Cause::Way),
        (None, 1, Cause::Way),
    ] {
        let p = pause(440, sender, dropped);
        assert_eq!(p.cause(), want, "{sender:?}, {dropped} thrown away");
    }
    let start = "audio: 2 pause(s) in the sound since the last such line, the longest: 440 ms between two arrivals, 438 ms between the sender's stamps (a frame is 20 ms): ";
    assert_eq!(
        pause_line(Kind::Sound, 2, &pause(440, Some(ms(438)), 21)),
        format!("{start}21 sound frame(s) were thrown away because vdisplay took them too late")
    );
    assert_eq!(
        pause_line(Kind::Sound, 2, &pause(440, Some(ms(438)), 3)),
        format!("{start}3 sound frame(s) were thrown away because vdisplay took them too late, and the sender's stamps pause for longer than those: the sender paused too, or a frame was lost on the way")
    );
}

/// Just over the limit no side reaches it alone: the one with the clearly larger share made it.
#[test]
fn a_short_pause_is_the_larger_shares() {
    let cause = |stamps_ms: i64| {
        second((33, 33), 62, (T0, T0 + stamps_ms * MS))
            .unwrap()
            .cause()
    };
    // 29 ms over the frame's length, at the sender: 3, 14, 15, 26
    assert_eq!(cause(36), Cause::Way);
    assert_eq!(cause(47), Cause::Way);
    assert_eq!(cause(48), Cause::Sender);
    assert_eq!(cause(59), Cause::Sender);
}

/// zbynekdrlik/songplayer#416: the sender finds the pause in its own log by the stamps.
#[test]
fn the_line_names_the_two_stamps_and_what_paused() {
    // 23.12.2026 06:54:12.176 UTC
    let to = 1_798_008_852_176_000_000;
    let p = Pause {
        arrivals: ms(440),
        sender: Some(ms(12_430)),
        stamp: Some(to),
        frame: ms(33),
        dropped: 0,
    };
    let line = |kind, p: &Pause| pause_line(kind, 1, p);
    let apart = "the longest: 440 ms between two arrivals, 12430 ms between the sender's stamps, 06:53:59.746 to 06:54:12.176 UTC (a frame is 33 ms): ";
    let sound = line(Kind::Sound, &p);
    let start = "audio: 1 pause(s) in the sound since the last such line, ";
    assert!(sound.starts_with(&format!("{start}{apart}")), "{sound}");
    let pictures = line(Kind::Pictures, &p);
    let start = "video: 1 pause(s) in the pictures since the last such line, ";
    assert!(
        pictures.starts_with(&format!("{start}{apart}")),
        "{pictures}"
    );
    let late = Pause {
        sender: Some(ms(33)),
        ..p
    };
    let late = line(Kind::Pictures, &late);
    assert!(late.contains("the pictures came late after"), "{late}");
    let thrown_away = line(Kind::Pictures, &Pause { dropped: 9, ..p });
    assert!(thrown_away.contains("9 picture(s) were"), "{thrown_away}");
}

#[test]
fn a_source_that_sends_fewer_pictures_than_it_names_does_not_pause() {
    let t = Instant::now();
    let pause = |arrivals| Pause {
        arrivals,
        sender: None,
        stamp: None,
        frame: ms(16),
        dropped: 0,
    };
    let line = |kind, arrivals| {
        let mut log = PauseLog::new(kind);
        log.note(pause(arrivals));
        log.to_log(t)
    };
    assert_eq!(line(Kind::Pictures, PICTURES_APART), None);
    assert!(line(Kind::Pictures, PICTURES_APART + ms(1)).is_some());
    assert!(line(Kind::Sound, ms(43)).is_some());
}

#[test]
fn a_sound_frame_lasts_its_samples() {
    assert_eq!(sound_length(1600, 48_000), Duration::from_micros(33_333));
    assert_eq!(sound_length(960, 48_000), ms(20));
    assert_eq!(sound_length(48, 0), Duration::from_secs(48), "no rate");
}
