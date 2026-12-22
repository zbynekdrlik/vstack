use super::*;
use crate::audio::UNDERRUN_LOG_EVERY;

const MS: i64 = 10_000;
/// 22.12.2026 in the SDK's 100 ns units since 1970.
const T0: i64 = 17_979_000_000_000_000;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// A mono 48 kHz frame `length_ms` long, submitted at `stamp`.
fn frame(length_ms: u32, stamp: i64) -> ReceivedAudio {
    ReceivedAudio {
        sample_rate: 48_000,
        channels: 1,
        samples_per_channel: 48 * length_ms,
        timecode_100ns: 0,
        timestamp_100ns: stamp,
        interleaved_f32: Vec::new(),
    }
}

/// The pause before the second of two frames `lengths` long that arrive `arrivals_ms` apart.
fn second(lengths: (u32, u32), arrivals_ms: u64, stamps: (i64, i64)) -> Option<Pause> {
    let t = Instant::now();
    let mut a = Arrivals::default();
    assert_eq!(
        a.note(&frame(lengths.0, stamps.0), t, || 0),
        None,
        "the first"
    );
    a.note(&frame(lengths.1, stamps.1), t + ms(arrivals_ms), || 0)
}

#[test]
fn frames_in_time_jitter_and_bursts_of_two_are_no_pause() {
    // the limit: twice the frame's length (a burst of two) and 10 ms
    for (length, last_good) in [(20, 50), (21, 52), (33, 76)] {
        for good in [0, length as u64, last_good] {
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
        assert_eq!(second(lengths, 210, (T0, T0)), None, "{lengths:?}");
        let p = second(lengths, 211, (T0, T0)).unwrap();
        assert_eq!(p.frame, ms(100), "{lengths:?}");
    }
}

#[test]
fn a_pause_carries_both_lengths_and_every_frame_is_the_next_ones_predecessor() {
    let t = Instant::now();
    let mut a = Arrivals::default();
    a.note(&frame(20, T0), t, || 0);
    a.note(&frame(20, T0 + 20 * MS), t + ms(20), || 0);
    assert_eq!(
        a.note(&frame(20, T0 + 460 * MS), t + ms(462), || 0),
        Some(Pause {
            arrivals: ms(442),
            sender: Some(ms(440)),
            frame: ms(20),
            dropped: 0,
        })
    );
    assert_eq!(a.note(&frame(20, T0 + 480 * MS), t + ms(482), || 0), None);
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
            frame: ms(20),
            dropped: 0,
        }
        .cause()
    };
    assert_eq!(cause(440, 440), Cause::Sender);
    assert_eq!(cause(440, 20), Cause::Way);
    // the frame before was late itself: the sender's gap is the longer one
    assert_eq!(cause(100, 440), Cause::Sender);
    // the sender's side is in time up to the limit an arrival has (50 ms)
    assert_eq!(cause(440, 50), Cause::Way);
    assert_eq!(cause(440, 51), Cause::Both);
    // the way may add what an arrival may be late (30 ms)
    assert_eq!(cause(440, 410), Cause::Sender);
    assert_eq!(cause(440, 409), Cause::Both);
    // neither alone is a pause, together they are
    assert_eq!(cause(60, 40), Cause::Both);
}

#[test]
fn the_line_names_both_lengths_and_what_follows() {
    let line = |count, sender| {
        pause_line(
            count,
            &Pause {
                arrivals: ms(440),
                sender,
                frame: ms(20),
                dropped: 0,
            },
        )
    };
    assert_eq!(
        line(1, Some(ms(438))),
        "audio: 1 pause(s) in the sound since the last such line, the longest: 440 ms between two arrivals, 438 ms between the sender's stamps (a frame is 20 ms): the sender paused"
    );
    assert_eq!(
        line(3, Some(ms(21))),
        "audio: 3 pause(s) in the sound since the last such line, the longest: 440 ms between two arrivals, 21 ms between the sender's stamps (a frame is 20 ms): the sender did not pause, the sound came late on the way or in vdisplay"
    );
    assert_eq!(
        line(1, Some(ms(200))),
        "audio: 1 pause(s) in the sound since the last such line, the longest: 440 ms between two arrivals, 200 ms between the sender's stamps (a frame is 20 ms): a part is the sender's, the rest came on the way or in vdisplay"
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
        frame: ms(20),
        dropped: 0,
    };
    let t = Instant::now();
    let mut log = PauseLog::default();
    assert_eq!(log.to_log(t), None, "nothing to log");
    log.note(pause(80, 80));
    assert_eq!(log.to_log(t), Some(pause_line(1, &pause(80, 80))));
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
        Some(pause_line(4, &pause(300, 20))),
        "the first of the longest"
    );
    // the count and the longest start over, and the period runs from this line
    log.note(pause(70, 70));
    assert_eq!(log.to_log(due + UNDERRUN_LOG_EVERY - ms(1)), None);
    assert_eq!(
        log.to_log(due + UNDERRUN_LOG_EVERY),
        Some(pause_line(1, &pause(70, 70)))
    );
}

#[test]
fn the_dropped_frames_are_asked_for_at_the_first_frame_and_at_a_pause_only() {
    let t = Instant::now();
    let mut a = Arrivals::default();
    let never = || panic!("asked for a frame in time");
    // 5 were thrown away before the first frame: none of this sound's
    assert_eq!(a.note(&frame(20, T0), t, || 5), None);
    assert_eq!(a.note(&frame(20, T0 + 20 * MS), t + ms(20), never), None);
    let p = a
        .note(&frame(20, T0 + 460 * MS), t + ms(460), || 7)
        .unwrap();
    assert_eq!(p.dropped, 2);
    // the next pause counts from this one
    let p = a
        .note(&frame(20, T0 + 900 * MS), t + ms(900), || 7)
        .unwrap();
    assert_eq!(p.dropped, 0);
    let p = a.note(&frame(20, T0 + 1400 * MS), t + ms(1400), || 8);
    assert_eq!(p.unwrap().dropped, 1);
    // a count that went backwards is no loss
    let p = a.note(&frame(20, T0 + 1900 * MS), t + ms(1900), || 0);
    assert_eq!(p.unwrap().dropped, 0);
}

/// Thrown-away frames leave a gap in the stamps that the sender did not make.
#[test]
fn a_pause_with_frames_thrown_away_is_never_the_senders() {
    for sender in [Some(ms(440)), Some(ms(200)), Some(ms(20)), None] {
        let p = Pause {
            arrivals: ms(440),
            sender,
            frame: ms(20),
            dropped: 1,
        };
        assert_eq!(p.cause(), Cause::Way, "{sender:?}");
    }
    let p = Pause {
        arrivals: ms(440),
        sender: Some(ms(438)),
        frame: ms(20),
        dropped: 3,
    };
    assert_eq!(
        pause_line(2, &p),
        "audio: 2 pause(s) in the sound since the last such line, the longest: 440 ms between two arrivals, 438 ms between the sender's stamps (a frame is 20 ms): 3 sound frame(s) were thrown away because vdisplay took them too late"
    );
}
