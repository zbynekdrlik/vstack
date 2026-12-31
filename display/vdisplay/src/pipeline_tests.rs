use super::*;

fn frame(tag: u8) -> ReceivedFrame {
    ReceivedFrame {
        width: 1,
        height: 1,
        fourcc: 0,
        stride: 4,
        data: vec![tag; 4],
        timecode_100ns: 0,
    }
}

#[test]
fn the_newest_frame_wins_and_a_replaced_one_is_counted() {
    let s = Shared::<ReceivedFrame>::default();
    let c = Counters::default();
    let t = Instant::now();
    let dropped = || c.video_dropped.load(Ordering::Relaxed);
    s.offer(frame(1), t, &c);
    assert_eq!(dropped(), 0);
    s.offer(frame(2), t, &c);
    assert_eq!(dropped(), 1, "frame 1 was never shown");
    let (got, at, due) = s.take(Duration::ZERO, &c).unwrap();
    assert_eq!((got.data[0], at, due), (2, t, t));
    assert!(s.take(Duration::from_millis(1), &c).is_none());
    s.offer(frame(3), t, &c);
    assert_eq!(dropped(), 1, "nothing was waiting");
}

#[test]
fn take_wakes_when_a_frame_is_offered() {
    let s = Arc::new(Shared::<ReceivedFrame>::default());
    let s2 = s.clone();
    let offer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        s2.offer(frame(9), Instant::now(), &Counters::default());
    });
    let got = s
        .take(Duration::from_secs(5), &Counters::default())
        .expect("woken by the offer");
    assert_eq!(got.0.data[0], 9);
    offer.join().unwrap();
}

#[test]
fn a_held_picture_waits_for_its_due_time_and_keeps_its_order() {
    let s = Shared::<ReceivedFrame>::default();
    let c = Counters::default();
    assert!(s.set_hold(Duration::from_millis(60)));
    assert!(!s.set_hold(Duration::from_millis(60)), "no change");
    // the wait is slewed: here it is already there
    s.hold_us.store(60_000, Ordering::Relaxed);
    let t = Instant::now();
    // Two frames; the second is due so long after the first that a slow machine's late wake-up
    // does not make both due.
    for i in 0..2u8 {
        s.offer(frame(i), t + Duration::from_secs(5 * i as u64), &c);
    }
    // The first one comes out 60 ms after it arrived, not before.
    let (got, at, due) = s.take(Duration::from_secs(5), &c).unwrap();
    assert_eq!(
        (got.data[0], at, due),
        (0, t, t + Duration::from_millis(60))
    );
    assert!(Instant::now() >= due);
    assert!(Instant::now() < t + Duration::from_secs(5));
    s.clear();
    // Two inside a long wait: none dropped. A shorter one makes both due: the older is dropped.
    s.hold_us.store(60_000_000, Ordering::Relaxed);
    let now = Instant::now();
    for i in 1..3u8 {
        s.offer(frame(i), now, &c);
    }
    assert_eq!(c.video_dropped.load(Ordering::Relaxed), 0);
    s.hold_us.store(0, Ordering::Relaxed);
    let (got, _, _) = s.take(Duration::ZERO, &c).unwrap();
    assert_eq!(got.data[0], 2);
    assert_eq!(c.video_dropped.load(Ordering::Relaxed), 1);
}

#[test]
fn the_wait_moves_one_step_per_frame_shown() {
    assert_eq!(slew(0, 95_000), HOLD_STEP_US);
    assert_eq!(slew(93_000, 95_000), 95_000);
    assert_eq!(slew(95_000, 0), 95_000 - HOLD_STEP_US);
    assert_eq!(slew(2_000, 0), 0);
    assert_eq!(slew(7, 7), 7);
    let s = Shared::<ReceivedFrame>::default();
    let c = Counters::default();
    s.set_hold(Duration::from_millis(10));
    let t = Instant::now() - Duration::from_secs(1); // every frame due at once
    for n in 1..=4i64 {
        s.offer(frame(n as u8), t, &c);
        let (_, _, due) = s.take(Duration::ZERO, &c).unwrap();
        // shown with the wait before its step, then the step
        assert_eq!(
            due,
            t + Duration::from_micros(((n - 1) * HOLD_STEP_US).min(10_000) as u64)
        );
        let now = (n * HOLD_STEP_US).min(10_000);
        assert_eq!(s.hold_us.load(Ordering::Relaxed), now);
        assert_eq!(c.picture_hold_us.load(Ordering::Relaxed), now);
    }
    // no source: no wait at once
    s.reset_hold(&c);
    assert_eq!(s.hold_us.load(Ordering::Relaxed), 0);
    assert_eq!(s.hold_target_us.load(Ordering::Relaxed), 0);
    assert_eq!(c.picture_hold_us.load(Ordering::Relaxed), 0);
}

#[test]
fn the_hold_and_the_frames_held_are_bounded() {
    let s = Shared::<ReceivedFrame>::default();
    let c = Counters::default();
    s.set_hold(Duration::from_secs(5));
    assert_eq!(
        s.hold_target_us.load(Ordering::Relaxed),
        MAX_PICTURE_HOLD.as_micros() as i64
    );
    s.hold_us.store(300_000, Ordering::Relaxed);
    let t = Instant::now() + Duration::from_secs(60); // none due during the test
    for i in 0..MAX_HELD_FRAMES + 3 {
        s.offer(frame(i as u8), t, &c);
    }
    assert_eq!(c.video_dropped.load(Ordering::Relaxed), 3);
    assert!(s.take(Duration::from_millis(5), &c).is_none());
}

#[test]
fn the_bytes_held_are_bounded_and_the_newest_frame_stays() {
    let s = Shared::<ReceivedFrame>::default();
    let c = Counters::default();
    s.hold_us.store(300_000, Ordering::Relaxed);
    let sized = |tag: u8, len: usize| ReceivedFrame {
        data: vec![tag; len],
        ..frame(tag)
    };
    let t = Instant::now() + Duration::from_secs(60);
    for i in 0..4u8 {
        s.offer(sized(i, MAX_HELD_BYTES / 4), t, &c);
    }
    assert_eq!(
        c.video_dropped.load(Ordering::Relaxed),
        0,
        "exactly the bound"
    );
    // half the bound more: the two oldest go, the bound holds again
    s.offer(sized(4, MAX_HELD_BYTES / 2), t, &c);
    assert_eq!(c.video_dropped.load(Ordering::Relaxed), 2);
    // one frame larger than the whole bound is still shown
    s.hold_us.store(0, Ordering::Relaxed);
    s.offer(sized(9, MAX_HELD_BYTES + 1), Instant::now(), &c);
    let (got, _, _) = s.take(Duration::ZERO, &c).unwrap();
    assert_eq!(got.data[0], 9);
}

/// CPU time of the calling thread.
fn thread_cpu() -> Duration {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) },
        0
    );
    Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
}

#[test]
fn waiting_for_a_held_frame_sleeps_until_it_is_due() {
    let s = Shared::<ReceivedFrame>::default();
    let c = Counters::default();
    s.hold_us.store(150_000, Ordering::Relaxed);
    let t = Instant::now();
    s.offer(frame(1), t, &c);
    let cpu = thread_cpu();
    let (got, _, due) = s.take(Duration::from_secs(1), &c).unwrap();
    let spent = thread_cpu() - cpu;
    assert_eq!((got.data[0], due), (1, t + Duration::from_millis(150)));
    assert!(Instant::now() >= due);
    // a wait, never a spin until the due time
    // (~30 µs on dev1; a loop re-checking until due burns ~13 ms over these 150 ms)
    assert!(spent < Duration::from_millis(3), "{spent:?} of CPU");
}

#[test]
fn the_video_delay_starts_at_the_first_frame_then_smooths() {
    let s = Shared::<ReceivedFrame>::default();
    s.note_delay(Duration::from_millis(30));
    assert_eq!(s.video_delay_us.load(Ordering::Relaxed), 30_000);
    s.note_delay(Duration::from_millis(40));
    assert_eq!(s.video_delay_us.load(Ordering::Relaxed), 31_000);
}

fn found(names: &[(&str, Option<&str>)]) -> Vec<DiscoveredSource> {
    names
        .iter()
        .map(|(n, a)| DiscoveredSource {
            name: n.to_string(),
            address: a.map(str::to_string),
        })
        .collect()
}

#[test]
fn a_configured_source_is_taken_only_by_its_exact_name() {
    let f = found(&[
        ("STRIH-SNV (program)", None),
        ("STRIH-SNV (interkom)", None),
    ]);
    assert_eq!(
        pick_source(Some("STRIH-SNV (program)"), &f, None, false).as_deref(),
        Some("STRIH-SNV (program)")
    );
    assert_eq!(
        pick_source(Some("STRIH-SNV"), &f, None, true),
        None,
        "no substring"
    );
}

#[test]
fn no_configured_source_follows_the_fleet_default() {
    let f = found(&[
        ("STRIH-PP (interkom)", Some("10.77.9.20:5961")),
        ("CAM-2 (usb)", None),
    ]);
    // The single strih interkom output only after the whole find window ...
    assert_eq!(pick_source(None, &f, None, false), None);
    assert_eq!(
        pick_source(None, &f, None, true).as_deref(),
        Some("STRIH-PP (interkom)")
    );
    // ... or on sight when it is published from the IP strih.lan resolves to.
    let ip: IpAddr = "10.77.9.20".parse().unwrap();
    assert_eq!(
        pick_source(None, &f, Some(ip), false).as_deref(),
        Some("STRIH-PP (interkom)")
    );
    // The baked default name wins on sight.
    let f = found(&[
        (DEFAULT_PREVIEW_SOURCE, None),
        ("STRIH-PP (interkom)", None),
    ]);
    assert_eq!(
        pick_source(None, &f, None, false).as_deref(),
        Some(DEFAULT_PREVIEW_SOURCE)
    );
}

#[test]
fn silence_is_longer_than_the_limit() {
    let t = Instant::now();
    assert!(!silent(t, t + SOURCE_SILENT));
    assert!(silent(t, t + SOURCE_SILENT + Duration::from_millis(1)));
    assert!(
        !silent(t + Duration::from_secs(1), t),
        "a clock read before never counts"
    );
}

#[test]
fn a_presented_frame_counts_and_feeds_the_delay() {
    let s = Shared::<ReceivedFrame>::default();
    let c = Counters::default();
    let t = Instant::now();
    s.presented(t, t, t + Duration::from_millis(33), &c);
    assert_eq!(c.video_presented.load(Ordering::Relaxed), 1);
    assert_eq!(s.video_delay_us.load(Ordering::Relaxed), 33_000);
}

/// A picture whose own path takes `path_us` (or none shown: NO_DELAY), not held.
fn pic(path_us: i64) -> Shared<ReceivedFrame> {
    let s = Shared::<ReceivedFrame>::default();
    s.video_delay_us.store(path_us, Ordering::Relaxed);
    s
}

fn sound(rate: u32, samples: Vec<f32>) -> ReceivedAudio {
    ReceivedAudio {
        sample_rate: rate,
        channels: 2,
        samples_per_channel: (samples.len() / 2) as u32,
        timecode_100ns: 0,
        timestamp_100ns: 0,
        interleaved_f32: samples,
    }
}

fn stereo_queue() -> Queue {
    let q = Queue::default();
    q.channels.store(2, Ordering::Relaxed);
    q
}

fn first(q: &Queue) -> f32 {
    let mut out = [0f32; 1];
    q.fill(&mut out);
    out[0]
}

#[test]
fn ndi_sound_is_gained_queued_counted_and_aligned() {
    let t = Instant::now();
    let mut cfg = AudioSettings {
        sync: AudioSync::LipSync,
        gain_db: 20.0,
        limiter_ceiling_dbfs: None,
        ..Default::default()
    };
    let mut path = AudioPath::new(cfg.clone(), t);
    let q = stereo_queue();
    let c = Counters::default();
    // 10 ms of sound against a 10 ms picture delay: kept as it is.
    path.on_audio(sound(48_000, vec![0.01; 960]), t, &q, &c, &pic(10_000));
    assert_eq!(c.audio_frames.load(Ordering::Relaxed), 1);
    assert_eq!(q.queued(), Duration::from_millis(10));
    assert_eq!(c.av_offset_us.load(Ordering::Relaxed), 0);
    assert!((first(&q) - 0.1).abs() < 1e-6, "+20 dB");
    // A picture 200 ms late (lip_sync): the sound is padded to it once ALIGN_CONFIRM frames in a row lay
    // early (10 x 10 ms queued, still far under 200 ms), not on the first one.
    q.clear();
    for n in 1..ALIGN_CONFIRM {
        path.on_audio(sound(48_000, vec![0.01; 960]), t, &q, &c, &pic(200_000));
        assert_eq!(q.queued(), Duration::from_millis(10 * n as u64));
    }
    assert_eq!(c.av_corrections.load(Ordering::Relaxed), 0);
    path.on_audio(sound(48_000, vec![0.01; 960]), t, &q, &c, &pic(200_000));
    assert_eq!(q.queued(), Duration::from_millis(200));
    assert_eq!(c.av_corrections.load(Ordering::Relaxed), 1);
    assert_eq!(c.av_offset_us.load(Ordering::Relaxed), 0);
    // A new config takes effect on the next frame.
    q.clear();
    cfg.gain_db = 0.0;
    path.set_config(cfg.clone());
    path.on_audio(sound(48_000, vec![0.01; 960]), t, &q, &c, &pic(10_000));
    assert!((first(&q) - 0.01).abs() < 1e-7, "unity gain now");
    // The sound off: nothing reaches the queue.
    q.clear();
    cfg.source = AudioSource::Off;
    path.set_config(cfg);
    path.on_audio(sound(48_000, vec![0.01; 960]), t, &q, &c, &pic(10_000));
    assert_eq!(q.queued(), Duration::ZERO);
    assert_eq!(
        c.audio_frames.load(Ordering::Relaxed),
        2 + ALIGN_CONFIRM as u64
    );
}

#[test]
fn the_limiter_reduction_is_published_once_a_period() {
    let t = Instant::now();
    let cfg = AudioSettings::default(); // ceiling -1 dBFS
    let mut path = AudioPath::new(cfg, t);
    let q = stereo_queue();
    let c = Counters::default();
    // A full-scale burst: ~1 dB of reduction, not yet published.
    path.on_audio(sound(48_000, vec![1.0; 96]), t, &q, &c, &pic(0));
    assert_eq!(c.limiter_reduction_mdb.load(Ordering::Relaxed), 0);
    // One period later it is.
    path.on_audio(
        sound(48_000, vec![0.0; 96]),
        t + REDUCTION_PERIOD,
        &q,
        &c,
        &pic(0),
    );
    assert_eq!(c.limiter_reduction_mdb.load(Ordering::Relaxed), -1000);
}

#[test]
fn a_new_rate_builds_a_new_processor() {
    let t = Instant::now();
    let cfg = AudioSettings::default();
    let mut path = AudioPath::new(cfg, t);
    let q = stereo_queue();
    let c = Counters::default();
    // A burst drives the 48 kHz limiter down ...
    path.on_audio(sound(48_000, vec![1.0; 96]), t, &q, &c, &pic(0));
    // ... a 44.1 kHz frame starts a fresh one (that frame closes the queue until the output
    // reopens at the new rate, as run_output does) ...
    path.on_audio(sound(44_100, vec![0.5; 96]), t, &q, &c, &pic(0));
    assert_eq!(q.channels.load(Ordering::Relaxed), 0);
    q.channels.store(2, Ordering::Relaxed);
    // ... so a quiet sample passes untouched: the 48 kHz one would still hold ~-1 dB.
    path.on_audio(sound(44_100, vec![0.5; 96]), t, &q, &c, &pic(0));
    assert_eq!(first(&q), 0.5);
}

#[test]
fn without_a_presented_picture_the_sound_is_never_cut() {
    // No frame reached the screen yet (no HDMI sink, KMS still retrying): nothing is measured,
    // so the sound must play as it comes, never trimmed to a zero picture delay.
    let shared = Shared::<ReceivedFrame>::default();
    let t = Instant::now();
    let mut path = AudioPath::new(AudioSettings::default(), t);
    let q = stereo_queue();
    let c = Counters::default();
    for _ in 0..10 {
        let video = shared.video_delay_us.load(Ordering::Relaxed);
        path.on_audio(sound(48_000, vec![0.0; 960]), t, &q, &c, &pic(video));
    }
    assert_eq!(q.queued(), Duration::from_millis(100));
}

#[test]
fn a_lost_picture_forgets_its_delay() {
    let s = Shared::<ReceivedFrame>::default();
    s.note_delay(Duration::from_millis(30));
    s.picture_lost(&Counters::default());
    assert_eq!(s.video_delay_us.load(Ordering::Relaxed), NO_DELAY);
    // The next shown frame starts the measure afresh, not smoothed against the lost one.
    s.note_delay(Duration::from_millis(50));
    assert_eq!(s.video_delay_us.load(Ordering::Relaxed), 50_000);
}

#[test]
fn a_streak_on_one_side_moves_the_sound_and_jitter_does_not() {
    let t = Instant::now();
    let mut path = AudioPath::new(AudioSettings::default(), t);
    let q = stereo_queue();
    let c = Counters::default();
    let frame = || sound(48_000, vec![0.0; 960]); // 10 ms each
                                                  // Alternating early / in tolerance: the streak restarts, nothing moves.
    for i in 0..40 {
        q.clear();
        let video = if i % 2 == 0 { 100_000 } else { 10_000 };
        path.on_audio(frame(), t, &q, &c, &pic(video));
    }
    assert_eq!(c.av_corrections.load(Ordering::Relaxed), 0);
    // Alternating early / late: a side change restarts the streak too.
    for i in 0..40 {
        q.clear();
        if i % 2 == 0 {
            path.on_audio(frame(), t, &q, &c, &pic(100_000));
        } else {
            q.push(&vec![0.0; 9_600], 2, 48_000, &c);
            path.on_audio(frame(), t, &q, &c, &pic(10_000));
        }
    }
    assert_eq!(c.av_corrections.load(Ordering::Relaxed), 0);
    // Late on ALIGN_CONFIRM frames in a row: the sound is dropped back to the picture. (A frame
    // with no picture first: the last loop left a streak of one.)
    path.on_audio(frame(), t, &q, &c, &pic(NO_DELAY));
    q.clear();
    for _ in 0..100 {
        q.push(&vec![0.0; 960], 2, 48_000, &c); // 1 s queued in 10 ms frames
    }
    for _ in 0..ALIGN_CONFIRM {
        path.on_audio(frame(), t, &q, &c, &pic(10_000));
    }
    assert_eq!(c.av_corrections.load(Ordering::Relaxed), 1);
    // Down to the floor (one 10 ms frame + the margin), never to nothing.
    assert_eq!(q.queued(), Duration::from_millis(10) + audio::FLOOR_MARGIN);
    // No picture: the streak is forgotten.
    for _ in 0..100 {
        q.push(&vec![0.0; 960], 2, 48_000, &c);
    }
    for _ in 0..ALIGN_CONFIRM - 1 {
        path.on_audio(frame(), t, &q, &c, &pic(10_000));
    }
    path.on_audio(frame(), t, &q, &c, &pic(NO_DELAY));
    path.on_audio(frame(), t, &q, &c, &pic(10_000));
    assert_eq!(c.av_corrections.load(Ordering::Relaxed), 1);
}

#[test]
fn without_a_playing_device_the_sound_is_never_moved() {
    let t = Instant::now();
    let mut path = AudioPath::new(AudioSettings::default(), t);
    let q = Queue::default(); // 0 channels: no device open
    q.device_delay_us.store(500_000, Ordering::Relaxed);
    let c = Counters::default();
    for _ in 0..2 * ALIGN_CONFIRM {
        path.on_audio(sound(48_000, vec![0.0; 960]), t, &q, &c, &pic(10_000));
    }
    assert_eq!(c.av_corrections.load(Ordering::Relaxed), 0);
    assert_eq!(c.av_offset_us.load(Ordering::Relaxed), 0);
}

#[test]
fn the_connected_source_is_named_and_cleared() {
    let c = Counters::default();
    assert_eq!(c.source(), None);
    c.set_source(Some("CAM-2 (usb)".into()));
    assert_eq!(c.source().as_deref(), Some("CAM-2 (usb)"));
    c.set_source(None);
    assert_eq!(c.source(), None);
}

/// cam1's shape (vstack#51 finding "first box run"): Resolume sends 1600-sample (33.3 ms) stereo
/// frames at 30/s, the device takes 480-frame (10 ms) callbacks, its own delay is 60 ms, the
/// picture's arrival-to-flip 25 ms. The sound is late by the device alone, so the aligner asks
/// for a drop on every streak; it must never drain the queue into an underrun.
#[test]
fn late_sound_on_a_box_never_underruns() {
    let t = Instant::now();
    let mut path = AudioPath::new(AudioSettings::default(), t);
    let q = stereo_queue();
    q.device_delay_us.store(60_000, Ordering::Relaxed);
    let c = Counters::default();
    let picture = pic(25_000);
    let mut out = vec![0f32; 960];
    // 10 s on a 1 ms grid: a frame every 33.3 ms from 0, a callback every 10 ms from 35 ms.
    let mut next_frame = 0u64;
    let mut frames = 0u64;
    for ms in 0..10_000u64 {
        let now_us = ms * 1000;
        while next_frame <= now_us {
            path.on_audio(sound(48_000, vec![0.0; 3_200]), t, &q, &c, &picture);
            frames += 1;
            next_frame = frames * 100_000 / 3;
        }
        if ms >= 35 && (ms - 35) % 10 == 0 {
            let short = q.fill(&mut out);
            q.note_fill(short, &c);
        }
    }
    assert_eq!(c.audio_underruns.load(Ordering::Relaxed), 0);
    assert!(
        c.av_corrections.load(Ordering::Relaxed) <= 2,
        "{} corrections: the sound keeps being moved",
        c.av_corrections.load(Ordering::Relaxed)
    );
}

fn mv(drop_ms: u64, pad_ms: u64, hold_us: i64) -> Move {
    Move {
        drop: Duration::from_micros(drop_ms * 1000),
        pad: Duration::from_micros(pad_ms * 1000),
        hold_us,
    }
}

#[test]
fn the_plan_keeps_what_is_inside_the_tolerance() {
    use AudioSync::*;
    for sync in [LowestLatency, LipSync] {
        // sound 20 ms late, 20 ms above its floor: both exactly the tolerance, kept
        assert_eq!(plan(sync, 45_000, 50_000, 30_000, 25_000, 0), mv(0, 0, 0));
        // 20 ms early with the picture waiting 30 ms: kept too
        assert_eq!(
            plan(sync, 35_000, 30_000, 30_000, 25_000, 30_000),
            mv(0, 0, 30_000)
        );
    }
    assert!(mv(0, 0, 5).is_keep(5));
    assert!(!mv(0, 0, 5).is_keep(6));
    assert!(!mv(1, 0, 5).is_keep(5));
    assert!(!mv(0, 1, 5).is_keep(5));
}

#[test]
fn a_late_sound_at_its_floor_makes_the_picture_wait() {
    use AudioSync::*;
    for sync in [LowestLatency, LipSync] {
        // cam1: 60 ms queued at the floor + 60 ms device, picture path 25 ms
        assert_eq!(
            plan(sync, 120_000, 60_000, 60_000, 25_000, 0),
            mv(0, 0, 95_000)
        );
        // 1 µs past the tolerance moves
        assert_eq!(
            plan(sync, 45_001, 30_000, 30_000, 25_000, 0),
            mv(0, 0, 20_001)
        );
        // never past MAX_PICTURE_HOLD
        assert_eq!(
            plan(sync, 600_000, 60_000, 60_000, 25_000, 0),
            mv(0, 0, MAX_PICTURE_HOLD.as_micros() as i64)
        );
    }
}

#[test]
fn the_lowest_latency_keeps_the_queue_at_its_floor_and_never_pads() {
    use AudioSync::*;
    // 80 ms above the floor, already in sync through a 95 ms wait: the excess goes and the
    // picture waits less with it
    assert_eq!(
        plan(LowestLatency, 200_000, 140_000, 60_000, 25_000, 175_000),
        mv(80, 0, 95_000)
    );
    // 20 ms above it: kept; 20.001 ms: trimmed
    assert_eq!(
        plan(LowestLatency, 80_000, 80_000, 60_000, 80_000, 0),
        mv(0, 0, 0)
    );
    assert_eq!(
        plan(LowestLatency, 80_001, 80_001, 60_000, 60_001, 0),
        Move {
            drop: Duration::from_micros(20_001),
            pad: Duration::ZERO,
            hold_us: 0,
        }
    );
    // a slower picture (200 ms path): the sound is never padded, a wait is dropped
    assert_eq!(
        plan(LowestLatency, 80_000, 20_000, 20_000, 200_000, 0),
        mv(0, 0, 0)
    );
    assert_eq!(
        plan(LowestLatency, 80_000, 20_000, 20_000, 200_000, 50_000),
        mv(0, 0, 0)
    );
}

#[test]
fn lip_sync_drops_only_to_the_floor_and_pads_a_slower_picture() {
    use AudioSync::*;
    // 175 ms late, 80 ms above the floor: those 80 go, the picture waits for the rest
    assert_eq!(
        plan(LipSync, 200_000, 140_000, 60_000, 25_000, 0),
        mv(80, 0, 95_000)
    );
    // in sync above the floor: kept (lip_sync does not chase the lowest latency)
    assert_eq!(
        plan(LipSync, 200_000, 140_000, 60_000, 25_000, 175_000),
        mv(0, 0, 175_000)
    );
    // a slower picture: its wait goes first, then the sound is padded to it
    assert_eq!(
        plan(LipSync, 80_000, 20_000, 20_000, 200_000, 50_000),
        mv(0, 120, 0)
    );
    // early by exactly the tolerance once the wait is gone: not padded
    assert_eq!(
        plan(LipSync, 80_000, 20_000, 20_000, 100_000, 50_000),
        mv(0, 0, 0)
    );
}

/// The cam1 replay with the picture as one: the sound stays at its floor and the picture waits
/// for it, so they play together and the status reports both delays.
#[test]
fn on_cam1_the_picture_waits_and_they_play_together() {
    let t = Instant::now();
    let mut path = AudioPath::new(AudioSettings::default(), t);
    let q = stereo_queue();
    q.device_delay_us.store(60_000, Ordering::Relaxed);
    let c = Counters::default();
    let picture = pic(25_000);
    let mut out = vec![0f32; 960];
    let mut next_frame = 0u64;
    let mut frames = 0u64;
    for ms in 0..10_000u64 {
        while next_frame <= ms * 1000 {
            path.on_audio(sound(48_000, vec![0.0; 3_200]), t, &q, &c, &picture);
            // one picture shown per frame: its wait takes one step (what Shared::take does)
            let now = picture.hold_us.load(Ordering::Relaxed);
            let step = slew(now, picture.hold_target_us.load(Ordering::Relaxed));
            picture.hold_us.store(step, Ordering::Relaxed);
            c.picture_hold_us.store(step, Ordering::Relaxed);
            frames += 1;
            next_frame = frames * 100_000 / 3;
        }
        if ms >= 35 && (ms - 35) % 10 == 0 {
            let short = q.fill(&mut out);
            q.note_fill(short, &c);
        }
    }
    assert_eq!(c.audio_underruns.load(Ordering::Relaxed), 0);
    let hold = picture.hold_us.load(Ordering::Relaxed);
    assert!((50_000..=150_000).contains(&hold), "hold {hold}");
    assert_eq!(c.picture_hold_us.load(Ordering::Relaxed), hold);
    let offset = c.av_offset_us.load(Ordering::Relaxed);
    assert!(offset.abs() <= audio::ALIGN_TOLERANCE_US, "offset {offset}");
    let sound = c.sound_delay_us.load(Ordering::Relaxed);
    assert_eq!(offset, sound - 25_000 - hold);
    // the queue at its floor (63.3 ms) at most a frame above, plus the 60 ms device
    assert!((60_000..=160_000).contains(&sound), "sound {sound}");
    assert!(c.av_corrections.load(Ordering::Relaxed) <= 3);
}

#[test]
fn a_held_picture_reports_its_whole_delay_and_a_lost_one_none() {
    let s = Shared::<ReceivedFrame>::default();
    let c = Counters::default();
    let t = Instant::now();
    // arrived at t, due 40 ms later (its wait), flipped 15 ms after that
    s.presented(
        t,
        t + Duration::from_millis(40),
        t + Duration::from_millis(55),
        &c,
    );
    assert_eq!(s.video_delay_us.load(Ordering::Relaxed), 15_000);
    assert_eq!(c.picture_delay_us.load(Ordering::Relaxed), 55_000);
    s.picture_lost(&c);
    assert_eq!(c.picture_delay_us.load(Ordering::Relaxed), 0);
}

#[test]
fn without_ndi_sound_or_a_device_the_picture_waits_for_nothing() {
    let t = Instant::now();
    let c = Counters::default();
    let picture = pic(25_000);
    let waiting = |c: &Counters| {
        picture.set_hold(Duration::from_millis(90));
        c.sound_delay_us.store(5, Ordering::Relaxed);
        c.av_offset_us.store(7, Ordering::Relaxed);
    };
    let nothing = |c: &Counters| {
        assert_eq!(picture.hold_target_us.load(Ordering::Relaxed), 0);
        assert_eq!(c.sound_delay_us.load(Ordering::Relaxed), 0);
        assert_eq!(c.av_offset_us.load(Ordering::Relaxed), 0);
    };
    // a device stopped (0 channels)
    waiting(&c);
    let mut path = AudioPath::new(AudioSettings::default(), t);
    path.on_audio(
        sound(48_000, vec![0.0; 960]),
        t,
        &Queue::default(),
        &c,
        &picture,
    );
    nothing(&c);
    // the sound off
    waiting(&c);
    let off = AudioSettings {
        source: AudioSource::Off,
        ..Default::default()
    };
    let mut path = AudioPath::new(off, t);
    path.on_audio(
        sound(48_000, vec![0.0; 960]),
        t,
        &stereo_queue(),
        &c,
        &picture,
    );
    nothing(&c);
}

/// NDI audio in bursts (two 33.3 ms frames together every 66.7 ms): the floor follows the
/// measured gap between pushes, so a drop right after a burst never runs the queue dry.
#[test]
fn bursts_of_two_frames_never_underrun() {
    let t = Instant::now();
    let mut path = AudioPath::new(AudioSettings::default(), t);
    let q = stereo_queue();
    q.device_delay_us.store(60_000, Ordering::Relaxed);
    let c = Counters::default();
    let picture = pic(25_000);
    let mut out = vec![0f32; 960];
    let mut bursts = 0u64;
    let mut next = 0u64;
    for ms in 0..10_000u64 {
        if ms * 1000 >= next {
            for _ in 0..2 {
                path.on_audio(sound(48_000, vec![0.0; 3_200]), t, &q, &c, &picture);
            }
            bursts += 1;
            next = bursts * 200_000 / 3;
        }
        if ms >= 70 && (ms - 70) % 10 == 0 {
            let short = q.fill(&mut out);
            q.note_fill(short, &c);
        }
    }
    assert_eq!(c.audio_underruns.load(Ordering::Relaxed), 0);
    // the floor holds a whole burst's gap (66.7 ms, in whole callbacks: 70 ms) + a callback + margin
    assert_eq!(q.floor_samples(48_000, 2), (6_720 + 960 + 1_920));
}

#[test]
fn a_new_source_forgets_the_old_sizes() {
    let c = Counters::default();
    let q = stereo_queue();
    q.push(&vec![0.0; 9_600], 2, 48_000, &c); // a 100 ms frame
    let mut out = vec![0f32; 960];
    q.fill(&mut out);
    assert_eq!(q.floor_samples(48_000, 2), 9_600 + 960 + 1_920);
    q.forget_sizes();
    assert_eq!(q.floor_samples(48_000, 2), 1_920);
    // the sound the device took before the forget is not a gap of the new source
    q.fill(&mut out);
    q.forget_sizes();
    q.push(&vec![0.0; 960], 2, 48_000, &c);
    assert_eq!(q.floor_samples(48_000, 2), 960 + 1_920);
}

#[test]
fn samples_without_a_rate_or_channels_are_no_time() {
    assert_eq!(samples_us(96_000, 48_000, 2), 1_000_000);
    assert_eq!(samples_us(96_000, 0, 2), 0);
    assert_eq!(samples_us(96_000, 48_000, 0), 0);
}

/// A picture that waits 30 ms already: frames alternating late and early against path + hold
/// (both needing a move) never make a streak; ten on one side do.
#[test]
fn a_streak_is_on_one_side_of_the_held_picture() {
    let t = Instant::now();
    let cfg = AudioSettings {
        sync: AudioSync::LipSync,
        ..Default::default()
    };
    let mut path = AudioPath::new(cfg, t);
    let q = stereo_queue();
    let c = Counters::default();
    let held = || {
        let p = pic(10_000);
        p.set_hold(Duration::from_millis(30));
        p
    };
    for i in 0..40 {
        q.clear();
        if i % 2 == 0 {
            // 110 ms queued against 40 ms: late
            q.push(&vec![0.0; 9_600], 2, 48_000, &c);
        }
        // else 10 ms against 40 ms: early
        path.on_audio(sound(48_000, vec![0.0; 960]), t, &q, &c, &held());
    }
    assert_eq!(c.av_corrections.load(Ordering::Relaxed), 0);
    for _ in 0..ALIGN_CONFIRM {
        q.clear();
        path.on_audio(sound(48_000, vec![0.0; 960]), t, &q, &c, &held());
    }
    assert_eq!(c.av_corrections.load(Ordering::Relaxed), 1);
}

/// lowest_latency: a frame whose move is a drop (the sound earlier) and one whose move is a
/// shorter wait (the picture earlier, so the sound later against it) lie on opposite sides:
/// alternating, they never make a streak.
#[test]
fn a_drop_and_a_shorter_wait_are_opposite_sides() {
    let t = Instant::now();
    let mut path = AudioPath::new(AudioSettings::default(), t);
    let q = stereo_queue();
    let c = Counters::default();
    let waiting = |path_us: i64, hold_ms: u64| {
        let p = pic(path_us);
        p.set_hold(Duration::from_millis(hold_ms));
        p
    };
    for i in 0..40 {
        q.clear();
        if i % 2 == 0 {
            // 110 ms queued, its floor 30 ms, the picture 30 ms: 80 ms to drop, nothing else
            for _ in 0..10 {
                q.push(&[0.0; 960], 2, 48_000, &c);
            }
            path.on_audio(
                sound(48_000, vec![0.0; 960]),
                t,
                &q,
                &c,
                &waiting(30_000, 0),
            );
        } else {
            // 10 ms of sound against a 10 ms path waiting 50 ms: the wait goes
            path.on_audio(
                sound(48_000, vec![0.0; 960]),
                t,
                &q,
                &c,
                &waiting(10_000, 50),
            );
        }
    }
    assert_eq!(c.av_corrections.load(Ordering::Relaxed), 0);
}

/// vstack#51: a copied frame is drawn as what it carries (the trait the delay line and the
/// screen read every frame through).
#[test]
fn a_copied_frame_is_drawn_as_it_is() {
    let f = ReceivedFrame {
        width: 3,
        height: 2,
        fourcc: u32::from_le_bytes(*b"BGRX"),
        stride: 16,
        data: vec![9; 32],
        timecode_100ns: 0,
    };
    assert_eq!(VideoFrame::fourcc(&f), u32::from_le_bytes(*b"BGRX"));
    let p = f.picture();
    assert_eq!((p.width, p.height, p.stride), (3, 2, 16));
    assert_eq!(p.data, &[9; 32][..]);
}

/// vstack#51: a source that goes lets its held frames go (each lent frame keeps its receiver
/// connected); the delay line works on after.
#[test]
fn clear_lets_every_held_frame_go() {
    let s = Shared::<ReceivedFrame>::default();
    let c = Counters::default();
    s.set_hold(Duration::from_millis(100));
    s.hold_us.store(100_000, Ordering::Relaxed);
    let t = Instant::now();
    s.offer(frame(1), t, &c);
    s.offer(frame(2), t, &c);
    s.clear();
    // with no wait left a held frame would be due at once: none is
    s.reset_hold(&c);
    assert!(s.take(Duration::from_millis(1), &c).is_none());
    s.offer(frame(3), Instant::now(), &c);
    let (f, _, _) = s
        .take(Duration::from_millis(50), &c)
        .expect("a frame after clear");
    assert_eq!(f.data[0], 3);
    assert_eq!(c.totals().video_dropped, 0, "cleared frames are not drops");
}

/// vstack#51: the receiver asks for UYVY only while the output scans out packed YUV, in the library's own
/// form (vstack#170) until a source gave what this program does not draw, and takes the stream
/// `video.bandwidth` names; the input starts on BGRX until an output says otherwise.
#[test]
fn the_receiver_asks_for_what_the_output_scans_out_and_the_stream_configured() {
    let mut v = VideoSettings::default();
    let bgrx = RecvOptions {
        library: NdiLibrary::Nstack,
        ..RecvOptions::default()
    };
    assert_eq!(recv_options(&v, false, false), bgrx);
    assert_eq!(recv_options(&v, false, true), bgrx);
    assert_eq!(
        recv_options(&v, true, false),
        RecvOptions {
            color: RecvColor::UyvyUyva,
            bandwidth: RecvBandwidth::Highest,
            library: NdiLibrary::Nstack,
        }
    );
    v.bandwidth = VideoBandwidth::Preview;
    assert_eq!(
        recv_options(&v, false, false),
        RecvOptions {
            color: RecvColor::BgrxBgra,
            bandwidth: RecvBandwidth::Lowest,
            library: NdiLibrary::Nstack,
        }
    );
    assert_eq!(
        recv_options(&v, true, true),
        RecvOptions {
            color: RecvColor::UyvyBgra,
            bandwidth: RecvBandwidth::Lowest,
            library: NdiLibrary::Nstack,
        }
    );
}

/// vstack#51: the input learns the screen's format once, at the first open or failure; a
/// failure never forgets a known format (a flapping sink does not reconnect the input).
#[test]
fn the_output_kind_is_unknown_until_an_open_and_kept_across_failures() {
    let s = Shared::<ReceivedFrame>::default();
    assert_eq!(s.output(), OutputKind::Unknown);
    let t = Instant::now();
    assert_eq!(
        s.wait_output(Duration::from_millis(60)),
        OutputKind::Unknown
    );
    assert!(
        t.elapsed() >= Duration::from_millis(60),
        "waited the whole time"
    );
    // no output at all: the input asks for BGRX as before, and stops waiting
    s.output_failed();
    assert_eq!(s.output(), OutputKind::Rgb);
    s.output_opened(true);
    assert_eq!(s.output(), OutputKind::Yuv);
    s.output_failed();
    assert_eq!(
        s.output(),
        OutputKind::Yuv,
        "a failure keeps the known format"
    );
    s.output_opened(false);
    assert_eq!(s.output(), OutputKind::Rgb);
    let t = Instant::now();
    assert_eq!(s.wait_output(Duration::from_secs(30)), OutputKind::Rgb);
    assert!(
        t.elapsed() < Duration::from_secs(1),
        "a known format is returned at once"
    );
    // an open on another thread ends the wait
    let s = Arc::new(Shared::<ReceivedFrame>::default());
    let opener = {
        let s = Arc::clone(&s);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            s.output_opened(true);
        })
    };
    let t = Instant::now();
    assert_eq!(s.wait_output(Duration::from_secs(30)), OutputKind::Yuv);
    assert!(t.elapsed() < Duration::from_secs(10));
    opener.join().unwrap();
}

/// A screen that records each flip, fails one buffer's, and stops the run after `stop_after`.
struct FakeScreen {
    flips: std::sync::Mutex<Vec<usize>>,
    fail_idx: Option<usize>,
    stop_after: usize,
    running: Arc<AtomicBool>,
    refresh: Option<(Instant, Duration)>,
    /// The flipping thread's policy and priority at each flip.
    ran_at: std::sync::Mutex<Vec<Option<(u32, u32)>>>,
}

impl crate::present::Screen for FakeScreen {
    fn label(&self) -> &str {
        "fake HDMI-A-1 1920x1080@60"
    }
    fn flip_to(&self, idx: usize) -> anyhow::Result<()> {
        if self.fail_idx == Some(idx) {
            anyhow::bail!("page flip not completed");
        }
        let ran_at = rig_core::affinity::thread_policy(0);
        self.ran_at.lock().unwrap().push(ran_at);
        let mut f = self.flips.lock().unwrap();
        f.push(idx);
        if f.len() >= self.stop_after {
            self.running.store(false, Ordering::Relaxed);
        }
        Ok(())
    }
    fn refresh(&self) -> Option<(Instant, Duration)> {
        self.refresh
    }
}

fn fake_screen(fail_idx: Option<usize>, stop_after: usize) -> FakeScreen {
    FakeScreen {
        flips: Default::default(),
        fail_idx,
        stop_after,
        running: Arc::new(AtomicBool::new(true)),
        refresh: None,
        ran_at: Default::default(),
    }
}

/// Run `flip_frames` with `config` live, bounded: after `GUARD` a watchdog stops it (the run
/// flag off and a picture change sent), so a broken loop ends as a failed assertion, never a hang.
fn run_flip(
    screen: &FakeScreen,
    pool: &Arc<Pool>,
    want: &ScreenConfig,
    config: ScreenConfig,
    shared: &Shared,
    c: &Counters,
) -> bool {
    run_flip_held(screen, pool, want, config, shared, c).0
}

/// [`run_flip`], with the buffer still scanned out when it returned.
fn run_flip_held(
    screen: &FakeScreen,
    pool: &Arc<Pool>,
    want: &ScreenConfig,
    config: ScreenConfig,
    shared: &Shared,
    c: &Counters,
) -> (bool, Option<Drawn>) {
    const GUARD: Duration = Duration::from_secs(3);
    let (tx, rx) = watch::channel(config);
    let running = screen.running.clone();
    let done = Arc::new(AtomicBool::new(false));
    let d = done.clone();
    let guard = std::thread::spawn(move || {
        let start = Instant::now();
        while !d.load(Ordering::Relaxed) && start.elapsed() < GUARD {
            std::thread::sleep(Duration::from_millis(5));
        }
        if !d.load(Ordering::Relaxed) {
            running.store(false, Ordering::Relaxed);
            let mut changed = ScreenConfig::default();
            changed.output.card = "watchdog".into();
            let _ = tx.send(changed);
        }
    });
    let mut console = crate::console::Console::default();
    let out = flip_frames(
        screen,
        100,
        pool,
        want,
        &rx,
        shared,
        c,
        &screen.running,
        &mut console,
    );
    done.store(true, Ordering::Relaxed);
    guard.join().unwrap();
    out
}

/// Offer drawn buffers `idxs` of `pool` (arrived in the past: due at once with no wait).
fn offer_drawn(shared: &Shared, pool: &Arc<Pool>, idxs: &[usize], c: &Counters) {
    for &i in idxs {
        let mut d = Drawn::new(i, 100, pool);
        d.draw = Duration::from_micros(800);
        shared.offer(d, Instant::now() - Duration::from_millis(5), c);
    }
}

/// vstack#213: beside a capture the flips waited for the JPEG XS encoder (SCHED_FIFO 5), and a
/// wall left out 8 pictures a second. They run one above it, under the intercom's sound (10), and
/// the thread is an ordinary one again after them: it opens outputs and starts the drawer.
#[test]
fn the_flips_run_ahead_of_the_jpeg_xs_encoder() {
    let (ran_at, after) = std::thread::spawn(|| {
        let screen = fake_screen(None, 1);
        let pool = Pool::new(3, 6);
        assert_eq!(pool.acquire(), crate::present::Acquire::Free(1));
        let (shared, c) = (Shared::default(), Counters::default());
        offer_drawn(&shared, &pool, &[1], &c);
        let want = ScreenConfig::default();
        run_flip(&screen, &pool, &want, want.clone(), &shared, &c);
        let ran_at = screen.ran_at.lock().unwrap().clone();
        (ran_at, rig_core::affinity::thread_policy(0))
    })
    .join()
    .unwrap();
    // may this process run a thread at that priority? Tried on a thread of its own
    let may = std::thread::spawn(|| rig_core::affinity::set_current_thread_fifo_reset_on_fork(6))
        .join()
        .unwrap();
    assert!(
        may || std::env::var_os("CI").is_none(),
        "the CI's jobs give it"
    );
    let ordinary = Some((libc::SCHED_OTHER as u32, 0));
    let want = if may {
        Some((libc::SCHED_FIFO as u32, 6))
    } else {
        ordinary
    };
    assert_eq!(ran_at, [want]);
    assert_eq!(after, ordinary, "after the flips");
}

#[test]
fn the_flip_thread_presents_each_due_buffer_and_frees_the_one_it_replaces() {
    let screen = fake_screen(None, 2);
    let pool = Pool::new(3, 6);
    // buffers 1 and 2 drawn, 0 on screen
    assert_eq!(pool.acquire(), crate::present::Acquire::Free(1));
    assert_eq!(pool.acquire(), crate::present::Acquire::Free(2));
    let shared = Arc::new(Shared::default());
    let c = Arc::new(Counters::default());
    let want = ScreenConfig::default();
    let (sh, cc, p) = (shared.clone(), c.clone(), pool.clone());
    let feeder = std::thread::spawn(move || {
        offer_drawn(&sh, &p, &[1], &cc);
        std::thread::sleep(Duration::from_millis(30));
        offer_drawn(&sh, &p, &[2], &cc);
    });
    let failed = run_flip(&screen, &pool, &want, ScreenConfig::default(), &shared, &c);
    feeder.join().unwrap();
    assert!(!failed);
    // no console check within its period
    assert!(c.console_error.lock().unwrap().is_none());
    assert_eq!(*screen.flips.lock().unwrap(), vec![1, 2]);
    let t = c.totals();
    assert_eq!((t.video_presented, t.video_dropped), (2, 0));
    // the last one on screen went back as the thread ended, with 0 and 1 before it
    assert_eq!(pool.free_count(), 3);
    assert!(shared.video_delay_us.load(Ordering::Relaxed) != NO_DELAY);
}

#[test]
fn a_failed_flip_counts_a_drop_and_asks_for_a_reopen() {
    let screen = fake_screen(Some(1), 10);
    let pool = Pool::new(2, 4);
    assert_eq!(pool.acquire(), crate::present::Acquire::Free(1));
    let shared = Shared::default();
    let c = Counters::default();
    offer_drawn(&shared, &pool, &[1], &c);
    let mut failed = false;
    let text = crate::present::tests_logged(|| {
        failed = run_flip(
            &screen,
            &pool,
            &ScreenConfig::default(),
            ScreenConfig::default(),
            &shared,
            &c,
        );
    });
    assert!(failed);
    assert!(
        text.contains(
            "video: fake HDMI-A-1 1920x1080@60: page flip not completed; reopening in 2s"
        ),
        "{text}"
    );
    assert_eq!(c.totals().video_dropped, 1);
    assert_eq!(c.totals().video_presented, 0);
    assert!(screen.flips.lock().unwrap().is_empty());
    assert_eq!(pool.free_count(), 2);
}

#[test]
fn a_buffer_of_an_earlier_output_is_never_flipped() {
    let screen = fake_screen(None, 1);
    let (old, pool) = (Pool::new(3, 4), Pool::new(3, 4));
    let shared = Arc::new(Shared::default());
    let c = Arc::new(Counters::default());
    offer_drawn(&shared, &old, &[2], &c);
    let (sh, cc, p) = (shared.clone(), c.clone(), pool.clone());
    let feeder = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(30));
        offer_drawn(&sh, &p, &[1], &cc);
    });
    assert!(!run_flip(
        &screen,
        &pool,
        &ScreenConfig::default(),
        ScreenConfig::default(),
        &shared,
        &c
    ));
    feeder.join().unwrap();
    assert_eq!(*screen.flips.lock().unwrap(), vec![1]);
    assert_eq!(c.totals().video_presented, 1);
}

#[test]
fn a_picture_change_ends_the_flip_thread() {
    let screen = fake_screen(None, 100);
    let pool = Pool::new(2, 4);
    let shared = Shared::default();
    let c = Counters::default();
    let want = ScreenConfig::default();
    let mut changed = ScreenConfig::default();
    changed.output.mode = "640x480@60".into();
    assert!(want.reconfigures_picture(&changed));
    let started = Instant::now();
    assert!(!run_flip(&screen, &pool, &want, changed, &shared, &c));
    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(screen.flips.lock().unwrap().is_empty());
}

/// A canvas for the drawer loop: every draw succeeds.
struct LoopCanvas;

impl crate::present::Canvas for LoopCanvas {
    fn format(&self) -> crate::kms::OutFormat {
        crate::kms::OutFormat::Xrgb8888
    }
    fn height(&self) -> usize {
        1080
    }
    fn buffer_bytes(&self) -> usize {
        100
    }
    fn add_buffer(&self) -> anyhow::Result<usize> {
        anyhow::bail!("not here")
    }
    fn draw_rows(
        &self,
        _idx: usize,
        _fourcc: u32,
        _pic: Picture<'_>,
        _rows: std::ops::Range<usize>,
        _maps: &mut crate::kms::ColumnMaps,
    ) -> bool {
        true
    }

    fn read(&self, _idx: usize, _kept: &mut Vec<u8>) -> bool {
        false
    }
    fn draw_aside(
        &self,
        fourcc: u32,
        pic: Picture<'_>,
        maps: &mut crate::kms::ColumnMaps,
        _live: &mut Vec<u8>,
    ) -> bool {
        self.draw_rows(0, fourcc, pic, 0..0, maps)
    }
    fn mix_rows(
        &self,
        _idx: usize,
        _rows: std::ops::Range<usize>,
        _fade: &crate::present::Fade,
    ) -> bool {
        true
    }
}

fn bgrx(tag: u8) -> ReceivedFrame {
    ReceivedFrame {
        width: 4,
        height: 2,
        fourcc: crate::kms::FOURCC_BGRX,
        stride: 16,
        data: vec![tag; 32],
        timecode_100ns: 0,
    }
}

#[test]
fn the_drawer_hands_each_arrival_to_the_delay_line_until_stopped() {
    let pool = Pool::new(2, 4);
    let shared = Arc::new(Shared::default());
    let arrivals = Arc::new(Mailbox::<ReceivedFrame>::default());
    let c = Arc::new(Counters::default());
    let stop = Arc::new(AtomicBool::new(false));
    let at = Instant::now();
    arrivals.put(bgrx(1), at, &c);
    let (p, sh, a, cc, st) = (
        pool.clone(),
        shared.clone(),
        arrivals.clone(),
        c.clone(),
        stop.clone(),
    );
    let drawer = std::thread::spawn(move || draw_frames(&LoopCanvas, &p, &a, &sh, &cc, &st));
    let (d, got_at, _) = shared
        .take(Duration::from_secs(5), &c)
        .expect("the drawn arrival");
    assert_eq!(d.idx, 1);
    assert_eq!(got_at, at);
    stop.store(true, Ordering::Relaxed);
    arrivals.wake();
    let started = Instant::now();
    drawer.join().unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
    // the mailbox is empty: its frame went to the canvas and back
    assert!(arrivals.take(Duration::ZERO).is_none());
}

#[test]
fn a_new_wait_for_the_sound_is_logged_with_its_parts() {
    // the cam1 case: a 60 ms device behind a 25 ms picture path, so the picture waits; then the
    // device grows to 100 ms and the wait moves again
    let t = Instant::now();
    let mut path = AudioPath::new(AudioSettings::default(), t);
    let q = stereo_queue();
    let c = Counters::default();
    let picture = pic(25_000);
    let mut targets = Vec::new();
    let text = crate::present::tests_logged(|| {
        for device_us in [60_000, 100_000] {
            q.device_delay_us.store(device_us, Ordering::Relaxed);
            for _ in 0..(ALIGN_CONFIRM * 2) {
                path.on_audio(sound(48_000, vec![0.0; 3_200]), t, &q, &c, &picture);
            }
            let target = picture.hold_target_us.load(Ordering::Relaxed);
            targets.push(target);
            // shown: the wait reached its target
            picture.hold_us.store(target, Ordering::Relaxed);
        }
    });
    // "sync: the picture's wait FROM -> TO ms (sound SOUND ms, picture path PATH ms, ..)"
    let lines: Vec<[i64; 4]> = text
        .lines()
        .filter(|l| l.contains("sync: the picture's wait"))
        .map(|l| {
            let n: Vec<i64> = l
                .split("wait ")
                .nth(1)
                .unwrap()
                .split(|ch: char| !ch.is_ascii_digit())
                .filter(|w| !w.is_empty())
                .map(|w| w.parse().unwrap())
                .collect();
            [n[0], n[1], n[2], n[3]]
        })
        .collect();
    assert_eq!(lines.len(), 2, "{text}");
    let (t1, t2) = (targets[0] / 1000, targets[1] / 1000);
    assert!(t1 > 0 && t2 > t1, "{targets:?}");
    assert_eq!(lines[0][..2], [0, t1], "{text}");
    assert_eq!(lines[1][..2], [t1, t2], "{text}");
    // the sound before the move: the device and the queue nothing drained (no callback runs
    // here): 60 ms + 10 frames of 33.3 ms, then 100 ms + the queue left at its floor and refilled
    assert_eq!([lines[0][2], lines[1][2]], [393, 486], "{text}");
    assert!(lines.iter().all(|l| l[3] == 25), "{text}");
    assert!(text.contains("LowestLatency"), "{text}");
}

#[test]
fn one_screen_gets_the_frame_itself_and_several_share_one() {
    let mut got: Vec<(usize, Frame<ReceivedFrame>)> = Vec::new();
    Frame::deal(frame(1), 1, |i, f| got.push((i, f)));
    assert!(
        matches!(got.as_slice(), [(0, Frame::One(_))]),
        "no Arc for one"
    );
    assert_eq!(got[0].1.picture().data, frame(1).data.as_slice());
    let uyvy = || ReceivedFrame {
        fourcc: u32::from_le_bytes(*b"UYVY"),
        ..frame(2)
    };
    let mut got: Vec<(usize, Frame<ReceivedFrame>)> = Vec::new();
    Frame::deal(uyvy(), 3, |i, f| got.push((i, f)));
    assert_eq!(got.iter().map(|g| g.0).collect::<Vec<_>>(), [0, 1, 2]);
    let shared: Vec<&Arc<ReceivedFrame>> = got
        .iter()
        .map(|g| match &g.1 {
            Frame::Shared(a) => a,
            Frame::One(_) => panic!("three screens share"),
        })
        .collect();
    assert!(Arc::ptr_eq(shared[0], shared[2]), "one buffer, no copy");
    assert_eq!(Arc::strong_count(shared[0]), 3);
    assert_eq!(got[1].1.fourcc(), uyvy().fourcc);
    assert_eq!(got[1].1.picture().data, uyvy().data.as_slice());
    let mut none = 0;
    Frame::deal(frame(3), 0, |_, _| none += 1);
    assert_eq!(none, 0);
}

#[test]
fn the_screens_that_leave_and_join_are_found_by_identity() {
    let (a, b, c) = (Arc::new(1), Arc::new(2), Arc::new(3));
    let same = Arc::new(1);
    let (left, joined) = changes(&[a.clone(), b.clone()], &[b.clone(), c.clone()]);
    assert_eq!(left, vec![0]);
    assert!(joined.len() == 1 && Arc::ptr_eq(&joined[0], &c));
    // an equal value is another screen
    let (left, joined) = changes(std::slice::from_ref(&a), std::slice::from_ref(&same));
    assert_eq!(left, vec![0]);
    assert!(Arc::ptr_eq(&joined[0], &same));
    let (left, joined) = changes(&[a.clone(), b.clone(), c.clone()], &[a.clone(), c.clone()]);
    assert_eq!((left, joined.len()), (vec![1], 0));
    let (left, joined) = changes::<i32>(&[], &[]);
    assert!(left.is_empty() && joined.is_empty());
}

fn sink(key: &str) -> Arc<Sink<ReceivedFrame>> {
    let (_tx, rx) = watch::channel(ScreenConfig::default());
    Arc::new(Sink {
        key: key.into(),
        owner: Owner::default(),
        config: rx,
        shared: Arc::new(Shared::default()),
        arrivals: Arc::new(Mailbox::default()),
        queue: Arc::default(),
        counters: Arc::new(Counters::default()),
    })
}

fn sink_of_frames(key: &str) -> Sink {
    let (_tx, rx) = watch::channel(ScreenConfig::default());
    Sink {
        key: key.into(),
        owner: Owner::default(),
        config: rx,
        shared: Arc::new(Shared::default()),
        arrivals: Arc::new(Mailbox::default()),
        queue: Arc::default(),
        counters: Arc::new(Counters::default()),
    }
}

#[test]
fn the_sinks_move_their_generation_on_each_change() {
    let s = Sinks::default();
    assert_eq!(s.get().0, 0);
    assert!(s.get().1.is_empty());
    let a = Arc::new(sink_of_frames("HDMI-A-1"));
    s.set(vec![a.clone()]);
    assert_eq!(s.generation(), 1);
    let (g, list) = s.get();
    assert!(g == 1 && list.len() == 1 && Arc::ptr_eq(&list[0], &a));
    s.set(vec![]);
    assert_eq!((s.generation(), s.get().1.len()), (2, 0));
}

#[test]
fn a_screen_is_cleared_only_by_the_receiver_showing_it() {
    let s = sink("HDMI-A-1");
    let opts = recv_options(&VideoSettings::default(), true, false);
    // given to receiver 7 by the supervisor, shown by it once it joins
    join(7, &s, "STRIH-SNV (program)", opts, VideoBandwidth::Preview);
    assert_eq!(s.counters.source(), None, "not given to 7 yet");
    assign(&s, 7);
    join(7, &s, "STRIH-SNV (program)", opts, VideoBandwidth::Preview);
    assert_eq!(s.counters.source().as_deref(), Some("STRIH-SNV (program)"));
    assert_eq!(
        s.counters.receive(),
        Some(("UYVY_UYVA", VideoBandwidth::Preview))
    );
    assert_eq!((s.owner.assigned(), s.owner.shown()), (7, 7));
    s.counters.av_offset_us.store(-1500, Ordering::Relaxed);
    s.counters.sound_delay_us.store(90_000, Ordering::Relaxed);
    s.counters
        .limiter_reduction_mdb
        .store(-3000, Ordering::Relaxed);
    s.shared.hold_us.store(40_000, Ordering::Relaxed);
    s.counters.set_ndi_frame(Some((1280, 720)));
    s.arrivals.put(frame(1), Instant::now(), &s.counters);
    // the screen moved to receiver 8: it shows its own source, and nothing of 7's stays
    assign(&s, 8);
    join(8, &s, "STRIH-SNV (interkom)", opts, VideoBandwidth::Full);
    assert_eq!(s.counters.source().as_deref(), Some("STRIH-SNV (interkom)"));
    assert_eq!(s.counters.av_offset_us.load(Ordering::Relaxed), 0);
    assert_eq!(s.shared.hold_us.load(Ordering::Relaxed), 0);
    assert_eq!(s.counters.ndi_frame(), None, "7's frame size went");
    assert!(
        s.arrivals.take(Duration::ZERO).is_none(),
        "7's picture went"
    );
    // 7 leaving later leaves 8's screen alone
    s.arrivals.put(frame(2), Instant::now(), &s.counters);
    s.counters.av_offset_us.store(-900, Ordering::Relaxed);
    leave(7, &s);
    assert_eq!(s.counters.source().as_deref(), Some("STRIH-SNV (interkom)"));
    assert_eq!(s.counters.av_offset_us.load(Ordering::Relaxed), -900);
    assert!(s.arrivals.take(Duration::ZERO).is_some());
    s.arrivals.put(frame(3), Instant::now(), &s.counters);
    s.counters.sound_delay_us.store(90_000, Ordering::Relaxed);
    s.counters
        .limiter_reduction_mdb
        .store(-3000, Ordering::Relaxed);
    s.shared.hold_us.store(40_000, Ordering::Relaxed);
    leave(8, &s);
    assert_eq!((s.counters.source(), s.counters.receive()), (None, None));
    assert_eq!(s.counters.av_offset_us.load(Ordering::Relaxed), 0);
    assert_eq!(s.counters.sound_delay_us.load(Ordering::Relaxed), 0);
    assert_eq!(s.counters.limiter_reduction_mdb.load(Ordering::Relaxed), 0);
    assert_eq!(s.shared.hold_us.load(Ordering::Relaxed), 0);
    assert!(s.arrivals.take(Duration::ZERO).is_none(), "its frames go");
    // still 8's: after a reconnect 8 shows it again
    assert_eq!((s.owner.assigned(), s.owner.shown()), (8, 0));
    join(8, &s, "STRIH-SNV (interkom)", opts, VideoBandwidth::Full);
    assert_eq!(s.owner.shown(), 8);
}

#[test]
fn a_screen_moved_to_another_receiver_is_never_left_reset() {
    // vstack#67 review: a PUT gives a screen to receiver 2, whose thread joins it while
    // receiver 1 is still leaving it. Whatever the order, the screen ends shown by 2 and its
    // status names 2's source. One leaving thread for every round: a thread per round would
    // map and unmap a stack each time, which other tests reading /proc/self/maps would see.
    const ROUNDS: usize = 20_000;
    let opts = recv_options(&VideoSettings::default(), false, false);
    let screens: Vec<Arc<Sink<ReceivedFrame>>> = (0..ROUNDS).map(|_| sink("HDMI-A-1")).collect();
    let go = Arc::new(std::sync::Barrier::new(2));
    let leaving = {
        let (screens, go) = (screens.clone(), go.clone());
        std::thread::spawn(move || {
            for s in &screens {
                go.wait();
                leave(1, s);
                go.wait();
            }
        })
    };
    for (round, s) in screens.iter().enumerate() {
        assign(s, 1);
        join(1, s, "F", opts, VideoBandwidth::Full);
        assign(s, 2);
        go.wait();
        join(2, s, "G", opts, VideoBandwidth::Full);
        go.wait();
        assert_eq!(s.owner.shown(), 2, "round {round}");
        assert_eq!(s.counters.source().as_deref(), Some("G"), "round {round}");
        assert!(s.counters.receive().is_some(), "round {round}");
    }
    leaving.join().unwrap();
}

#[test]
fn a_joining_screen_or_a_dark_one_never_moves_the_receivers_format() {
    // vstack#67 review: a screen whose output has not opened yet (Unknown) must not make the
    // receiver drop the YUV the playing screens take; nor may a screen whose output is down.
    use OutputKind::*;
    assert!(live_yuv(true, [(Yuv, false), (Unknown, false)]), "joining");
    assert!(
        !live_yuv(false, [(Rgb, false), (Unknown, false)]),
        "joining, kept RGB"
    );
    assert!(
        live_yuv(true, [(Yuv, false), (Rgb, true)]),
        "a dark screen is left out"
    );
    assert!(
        !live_yuv(true, [(Yuv, false), (Rgb, false)]),
        "a live RGB screen counts"
    );
    assert!(
        live_yuv(false, [(Yuv, false), (Yuv, false)]),
        "all YUV: switch to YUV"
    );
    assert!(
        live_yuv(true, [(Rgb, true)]),
        "none live: keep what it takes"
    );
    assert!(!live_yuv(false, std::iter::empty()), "none fed: keep");
}

#[test]
fn only_an_output_that_never_opened_is_out_of_a_shared_receivers_choice() {
    let s = Shared::<ReceivedFrame>::default();
    assert_eq!(
        s.live_output(),
        (OutputKind::Unknown, false),
        "still opening"
    );
    s.output_failed();
    assert_eq!(s.live_output(), (OutputKind::Rgb, true), "never opened");
    s.output_opened(true);
    assert_eq!(s.live_output(), (OutputKind::Yuv, false));
    // down after an open: its format is kept and still counts, so a flapping sink never
    // reconnects the screens it shares a source with
    s.output_failed();
    assert_eq!(s.live_output(), (OutputKind::Yuv, false));
}

fn fed_sink(key: &str) -> Arc<Sink<Frame<ReceivedFrame>>> {
    let (_tx, rx) = watch::channel(ScreenConfig::default());
    Arc::new(Sink {
        key: key.into(),
        owner: Owner::default(),
        config: rx,
        shared: Arc::new(Shared::default()),
        arrivals: Arc::new(Mailbox::default()),
        queue: Arc::default(),
        counters: Arc::new(Counters::default()),
    })
}

#[test]
fn a_screen_moved_away_and_back_before_its_receiver_looks_is_still_fed() {
    // vstack#67 review: two quick PUTs move screen S from receiver 1 (F) to 2 (G) and back.
    // F looks at its list only after both, so it still lists S and never joins it again; G
    // joins and leaves it meanwhile, in either order against the second PUT. S must stay F's.
    let opts = recv_options(&VideoSettings::default(), false, false);
    let f = Show {
        source: "F",
        options: opts,
        bandwidth: VideoBandwidth::Full,
    };
    for g_joins_before_the_move_back in [false, true] {
        let s = fed_sink("HDMI-A-1");
        assign(&s, 1);
        join(1, &s, "F", opts, VideoBandwidth::Full);
        assign(&s, 2);
        if g_joins_before_the_move_back {
            join(2, &s, "G", opts, VideoBandwidth::Full);
            assign(&s, 1);
        } else {
            assign(&s, 1);
            join(2, &s, "G", opts, VideoBandwidth::Full);
        }
        leave(2, &s);
        deliver_video(1, [&*s].into_iter(), &f, frame(1), Instant::now());
        let case = format!("G joined first: {g_joins_before_the_move_back}");
        assert!(
            s.arrivals.take(Duration::ZERO).is_some(),
            "{case}: still fed"
        );
        assert_eq!(s.counters.source().as_deref(), Some("F"), "{case}");
        assert!(s.counters.receive().is_some(), "{case}");
    }
}

#[test]
fn a_receiver_puts_nothing_into_a_screen_given_to_another() {
    // vstack#67 review: between the PUT that moves S to receiver 2 and the moment receiver 1
    // sees it, receiver 1 must not put a picture or sound into S, nor drop its picture's wait.
    let opts = recv_options(&VideoSettings::default(), false, false);
    let (f, g) = (
        Show {
            source: "F",
            options: opts,
            bandwidth: VideoBandwidth::Full,
        },
        Show {
            source: "G",
            options: opts,
            bandwidth: VideoBandwidth::Full,
        },
    );
    let (s, kept) = (fed_sink("HDMI-A-1"), fed_sink("HDMI-A-2"));
    for x in [&s, &kept] {
        assign(x, 1);
        join(1, x, "F", opts, VideoBandwidth::Full);
    }
    assign(&s, 2);
    let now = Instant::now();
    deliver_video(1, [&*s, &*kept].into_iter(), &f, frame(1), now);
    assert!(
        s.arrivals.take(Duration::ZERO).is_none(),
        "no picture into S"
    );
    // vstack#51: the frame size is noted for the screen fed only
    assert_eq!(s.counters.ndi_frame(), None);
    assert_eq!(kept.counters.ndi_frame().as_deref(), Some("1x1"));
    assert_eq!(s.counters.video_received.load(Ordering::Relaxed), 0);
    assert!(
        kept.arrivals.take(Duration::ZERO).is_some(),
        "its own screen is fed"
    );
    let mut fed = vec![Fed::new(s.clone(), now), Fed::new(kept.clone(), now)];
    deliver_audio(1, &mut fed, &f, sound(48_000, vec![0.0; 96]), now);
    assert_eq!(
        s.counters.audio_frames.load(Ordering::Relaxed),
        0,
        "no sound into S"
    );
    assert_eq!(kept.counters.audio_frames.load(Ordering::Relaxed), 1);
    s.shared.hold_target_us.store(40_000, Ordering::Relaxed);
    kept.shared.hold_target_us.store(40_000, Ordering::Relaxed);
    quiet(1, &fed, &f);
    assert_eq!(
        s.shared.hold_target_us.load(Ordering::Relaxed),
        40_000,
        "S's wait is G's"
    );
    assert_eq!(kept.shared.hold_target_us.load(Ordering::Relaxed), 0);
    // the receiver S was given to feeds it
    deliver_video(2, [&*s].into_iter(), &g, frame(2), now);
    assert!(s.arrivals.take(Duration::ZERO).is_some());
    assert_eq!(s.counters.source().as_deref(), Some("G"));
}

#[test]
fn a_first_connect_stops_waiting_at_the_first_rgb_screen() {
    // vstack#67 review: n screens still opening could hold a receiver's first connect n x wait
    let wait = Duration::from_millis(300);
    let (rgb, opening) = (
        Shared::<ReceivedFrame>::default(),
        Shared::<ReceivedFrame>::default(),
    );
    rgb.output_opened(false);
    let t = Instant::now();
    assert!(!first_yuv([&rgb, &opening, &opening], wait));
    assert!(
        t.elapsed() < wait,
        "waited {:?} for screens it did not need",
        t.elapsed()
    );
    let (yuv, failed) = (
        Shared::<ReceivedFrame>::default(),
        Shared::<ReceivedFrame>::default(),
    );
    yuv.output_opened(true);
    failed.output_failed();
    assert!(
        first_yuv([&yuv, &failed], wait),
        "a screen that never opened is left out"
    );
    assert!(!first_yuv([&yuv, &rgb], wait));
    assert!(!first_yuv([&failed], wait), "none in the choice: BGRX");
    let t = Instant::now();
    assert!(
        !first_yuv([&opening], Duration::from_millis(50)),
        "still opening: BGRX"
    );
    assert!(
        t.elapsed() >= Duration::from_millis(50),
        "it waits for a screen opening"
    );
}

#[test]
fn a_shared_source_sends_its_sound_to_every_screen_it_feeds() {
    let opts = recv_options(&VideoSettings::default(), false, false);
    let f = Show {
        source: "F",
        options: opts,
        bandwidth: VideoBandwidth::Full,
    };
    let screens: Vec<_> = ["HDMI-A-1", "HDMI-A-2", "HDMI-A-3"]
        .into_iter()
        .map(fed_sink)
        .collect();
    for s in &screens {
        assign(s, 1);
    }
    let now = Instant::now();
    let mut fed: Vec<_> = screens.iter().map(|s| Fed::new(s.clone(), now)).collect();
    deliver_audio(1, &mut fed, &f, sound(48_000, vec![0.25; 96]), now);
    for s in &screens {
        assert_eq!(
            s.counters.audio_frames.load(Ordering::Relaxed),
            1,
            "{}",
            s.key
        );
        assert_eq!(s.counters.source().as_deref(), Some("F"), "{}", s.key);
    }
}

#[test]
fn a_first_connect_waits_once_however_many_screens_are_still_opening() {
    // vstack#67 review: each screen still opening got its own wait, so n of them held the
    // first connect n x wait; one deadline for them all
    let wait = Duration::from_millis(150);
    let opening: Vec<_> = (0..3).map(|_| Shared::<ReceivedFrame>::default()).collect();
    let t = Instant::now();
    assert!(!first_yuv(opening.iter(), wait), "still opening: BGRX");
    let took = t.elapsed();
    assert!(took >= wait, "waited {took:?}, not the whole {wait:?}");
    assert!(
        took < wait * 2,
        "waited {took:?} for 3 screens: one wait is the bound"
    );
}

#[test]
fn a_screen_taken_back_from_another_receiver_gets_a_fresh_sound_path() {
    // vstack#67 review: S moved F -> G -> F before F looked keeps F's old sound path (its
    // alignment streak, its limiter), though G's take-over cleared S's wait and counters
    let opts = recv_options(&VideoSettings::default(), false, false);
    let f = Show {
        source: "F",
        options: opts,
        bandwidth: VideoBandwidth::Full,
    };
    let s = fed_sink("HDMI-A-1");
    assign(&s, 1);
    join(1, &s, "F", opts, VideoBandwidth::Full);
    let now = Instant::now();
    let mut fed = vec![Fed::new(s.clone(), now)];
    // a sound that is off leaves the path's state as it is: only a rebuild clears it
    let off = AudioSettings {
        source: AudioSource::Off,
        ..AudioSettings::default()
    };
    fed[0].current.audio = off.clone();
    fed[0].audio = AudioPath::new(off, now);
    fed[0].audio.streak = Some((1, 5));
    deliver_audio(1, &mut fed, &f, sound(48_000, vec![0.0; 96]), now);
    assert_eq!(fed[0].audio.streak, Some((1, 5)), "its own screen: kept");
    assign(&s, 2);
    join(2, &s, "G", opts, VideoBandwidth::Full);
    assign(&s, 1);
    deliver_audio(1, &mut fed, &f, sound(48_000, vec![0.0; 96]), now);
    assert_eq!(fed[0].audio.streak, None, "taken back: a fresh sound path");
    assert_eq!(s.counters.source().as_deref(), Some("F"));
}

#[test]
fn a_screen_taken_back_gets_a_fresh_sound_path_when_a_picture_comes_first() {
    // vstack#67 review 4: the take-back's first step was a picture, which dropped the "first"
    // flag, so the next sound kept F's stale streak and limiter
    let opts = recv_options(&VideoSettings::default(), false, false);
    let f = Show {
        source: "F",
        options: opts,
        bandwidth: VideoBandwidth::Full,
    };
    let s = fed_sink("HDMI-A-1");
    assign(&s, 1);
    join(1, &s, "F", opts, VideoBandwidth::Full);
    let now = Instant::now();
    let mut fed = vec![Fed::new(s.clone(), now)];
    let off = AudioSettings {
        source: AudioSource::Off,
        ..AudioSettings::default()
    };
    fed[0].current.audio = off.clone();
    fed[0].audio = AudioPath::new(off, now);
    deliver_audio(1, &mut fed, &f, sound(48_000, vec![0.0; 96]), now);
    fed[0].audio.streak = Some((1, 5));
    assign(&s, 2);
    join(2, &s, "G", opts, VideoBandwidth::Full);
    assign(&s, 1);
    deliver_video(1, [&*s].into_iter(), &f, frame(1), now);
    deliver_audio(1, &mut fed, &f, sound(48_000, vec![0.0; 96]), now);
    assert_eq!(fed[0].audio.streak, None, "taken back: a fresh sound path");
    // and only once: the screen's own next sound keeps its path
    fed[0].audio.streak = Some((1, 5));
    deliver_audio(1, &mut fed, &f, sound(48_000, vec![0.0; 96]), now);
    assert_eq!(fed[0].audio.streak, Some((1, 5)), "its own screen: kept");
    // a path built after the take-ups is fresh for the screen as it is now
    let mut late = vec![Fed::new(s.clone(), now)];
    late[0].current.audio = fed[0].current.audio.clone();
    late[0].audio = AudioPath::new(late[0].current.audio.clone(), now);
    late[0].audio.streak = Some((1, 5));
    deliver_audio(1, &mut late, &f, sound(48_000, vec![0.0; 96]), now);
    assert_eq!(late[0].audio.streak, Some((1, 5)), "built after: kept");
}

#[test]
fn a_cleared_queue_counts_no_underrun_until_it_plays_again() {
    // vstack#67 review 4: a move clears the queue; the gap before the new source's first
    // sound is no underrun
    let c = Counters::default();
    let q = Queue::default();
    q.channels.store(2, Ordering::Relaxed);
    q.push(&[0.5; 960], 2, 48_000, &c);
    let mut out = vec![0.0f32; 960];
    let short = q.fill(&mut out);
    q.note_fill(short, &c);
    assert!(q.playing.load(Ordering::Relaxed));
    q.clear();
    let before = c.audio_underruns.load(Ordering::Relaxed);
    let short = q.fill(&mut out);
    assert!(short);
    q.note_fill(short, &c);
    assert_eq!(c.audio_underruns.load(Ordering::Relaxed), before);
}

#[test]
fn a_screen_left_or_taken_over_plays_none_of_the_old_sources_queued_sound() {
    // vstack#67 review: the queued samples of the source a screen left played before the new one
    let opts = recv_options(&VideoSettings::default(), false, false);
    let c = Counters::default();
    for taken_over in [false, true] {
        let s = fed_sink("HDMI-A-1");
        s.queue.channels.store(2, Ordering::Relaxed);
        assign(&s, 1);
        join(1, &s, "F", opts, VideoBandwidth::Full);
        s.queue.push(&[0.5; 960], 2, 48_000, &c);
        s.queue.push(&[0.5; 960], 2, 48_000, &c);
        assert!(s.queue.queued() > Duration::ZERO);
        if taken_over {
            assign(&s, 2);
            join(2, &s, "G", opts, VideoBandwidth::Full);
        } else {
            leave(1, &s);
        }
        assert_eq!(s.queue.queued(), Duration::ZERO, "taken over: {taken_over}");
    }
}

/// vstack#79, ROZHODNUTÉ (owner 15.12.2026): a screen whose source leaves or is switched to one
/// that sends nothing keeps the old source's LAST frame on the output, never a black picture:
/// nothing new is offered until the new source sends one.
#[test]
fn a_screen_its_source_left_keeps_its_last_picture() {
    let s = sink("HDMI-A-1");
    let opts = recv_options(&VideoSettings::default(), false, false);
    assign(&s, 7);
    join(7, &s, "STRIH-SNV (2ME PGM)", opts, VideoBandwidth::Full);
    let pool = Pool::new(3, 4);
    let stop = Arc::new(AtomicBool::new(false));
    let (p, sh, a, cc, st) = (
        pool.clone(),
        s.shared.clone(),
        s.arrivals.clone(),
        s.counters.clone(),
        stop.clone(),
    );
    let drawer = std::thread::spawn(move || draw_frames(&LoopCanvas, &p, &a, &sh, &cc, &st));
    s.arrivals.put(bgrx(1), Instant::now(), &s.counters);
    let (shown, _, _) = s
        .shared
        .take(Duration::from_secs(5), &s.counters)
        .expect("the source's picture");
    // switched to a source that sends nothing: the last picture stays, nothing replaces it
    leave(7, &s);
    assign(&s, 8);
    join(
        8,
        &s,
        "RESOLUME-SNV (SP-program)",
        opts,
        VideoBandwidth::Full,
    );
    let next = s.shared.take(Duration::from_millis(500), &s.counters);
    stop.store(true, Ordering::Relaxed);
    s.arrivals.wake();
    drawer.join().unwrap();
    assert!(next.is_none(), "nothing replaces the last picture");
    drop(shown);
}

/// vstack#79 review (kept when black-on-leave was removed): the buffer still scanned out when
/// the flip side returns is handed back, not freed: the drawer, still running until it is
/// stopped and joined, must never draw into what the output shows.
#[test]
fn the_flip_side_hands_back_the_buffer_on_screen_unfreed() {
    let screen = fake_screen(None, 1);
    let pool = Pool::new(3, 6);
    assert_eq!(pool.acquire(), crate::present::Acquire::Free(1));
    let shared = Shared::default();
    let c = Counters::default();
    offer_drawn(&shared, &pool, &[1], &c);
    let want = ScreenConfig::default();
    let (failed, on_screen) = run_flip_held(&screen, &pool, &want, want.clone(), &shared, &c);
    assert!(!failed);
    assert_eq!(*screen.flips.lock().unwrap(), vec![1]);
    assert_eq!(on_screen.as_ref().map(|d| d.idx), Some(1), "handed back");
    assert_eq!(
        pool.free_count(),
        2,
        "0 freed when 1 replaced it, 1 not yet"
    );
    drop(on_screen);
    assert_eq!(pool.free_count(), 3, "freed by the caller");
}

/// vstack#73: after a 100 ms arrival gap, `lowest_latency` trims the queue back to its floor.
/// The trim drops the excess and cuts the picture's wait by as much, so the move's net effect on
/// the A/V offset is ~0; a streak keyed by that net's sign flipped on µs rounding and never
/// confirmed, and the queue stayed ~123 ms for good (the 14.12. simulation).
#[test]
fn after_an_arrival_gap_the_lowest_latency_trims_back_to_the_floor() {
    let t = Instant::now();
    let mut path = AudioPath::new(AudioSettings::default(), t);
    let q = stereo_queue();
    q.device_delay_us.store(60_000, Ordering::Relaxed);
    let c = Counters::default();
    let picture = pic(25_000);
    let mut out = vec![0f32; 960];
    let mut next_frame = 0u64;
    let mut frames = 0u64;
    let mut queued_before_gap = None;
    for ms in 0..30_000u64 {
        // the arrivals pause 100 ms at 5 s, then catch up (what came late arrives at once)
        let gap = (5_000..5_100).contains(&ms);
        while !gap && next_frame <= ms * 1000 {
            path.on_audio(sound(48_000, vec![0.0; 3_200]), t, &q, &c, &picture);
            let now = picture.hold_us.load(Ordering::Relaxed);
            let step = slew(now, picture.hold_target_us.load(Ordering::Relaxed));
            picture.hold_us.store(step, Ordering::Relaxed);
            c.picture_hold_us.store(step, Ordering::Relaxed);
            frames += 1;
            next_frame = frames * 100_000 / 3;
        }
        if ms == 4_999 {
            queued_before_gap = Some(q.queued().as_micros() as i64);
        }
        if ms >= 35 && (ms - 35) % 10 == 0 {
            let short = q.fill(&mut out);
            q.note_fill(short, &c);
        }
    }
    let before = queued_before_gap.expect("read at 5 s");
    let after = q.queued().as_micros() as i64;
    // back within a frame (33.3 ms) of where it played before the gap, not raised for good
    assert!(
        after <= before + 33_400,
        "queued {after} µs at 30 s, {before} µs before the gap"
    );
}

/// vstack#73: a move's side is the sound's own move when it moves, else the picture's wait's;
/// a trim (a drop with the wait cut by as much) is -1 however the sizes round.
#[test]
fn a_moves_side_is_the_sounds_move_else_the_waits() {
    let mv = |drop_us: u64, pad_us: u64, hold_us: i64| Move {
        drop: Duration::from_micros(drop_us),
        pad: Duration::from_micros(pad_us),
        hold_us,
    };
    assert_eq!(mv(30_000, 0, 70_000).side(100_000), -1, "a trim");
    assert_eq!(
        mv(30_000, 0, 130_000).side(100_000),
        -1,
        "a drop, a longer wait"
    );
    assert_eq!(mv(1, 0, 100_000).side(100_000), -1, "a drop alone");
    assert_eq!(mv(0, 20_000, 100_000).side(100_000), 1, "a pad");
    assert_eq!(mv(0, 1, 50_000).side(100_000), 1, "a pad, a shorter wait");
    assert_eq!(mv(0, 0, 130_000).side(100_000), -1, "a longer wait");
    assert_eq!(mv(0, 0, 70_000).side(100_000), 1, "a shorter wait");
    assert_eq!(mv(0, 0, 100_000).side(100_000), 0, "nothing");
    // the moves `plan` makes: a lowest_latency trim (80 ms dropped, the wait 175 -> 95 ms)
    let trim = plan(
        AudioSync::LowestLatency,
        200_000,
        140_000,
        60_000,
        25_000,
        175_000,
    );
    assert!(!trim.drop.is_zero() && trim.hold_us < 175_000, "{trim:?}");
    assert_eq!(trim.side(175_000), -1);
    // lip_sync: a late sound dropped to the floor, the picture then waits longer
    let late = plan(AudioSync::LipSync, 200_000, 150_000, 30_000, 25_000, 0);
    assert!(!late.drop.is_zero() && late.hold_us > 0, "{late:?}");
    assert_eq!(late.side(0), -1);
    // lip_sync: an early sound padded, the picture's wait cut to 0
    let early = plan(AudioSync::LipSync, 80_000, 20_000, 20_000, 200_000, 50_000);
    assert!(!early.pad.is_zero() && early.hold_us == 0, "{early:?}");
    assert_eq!(early.side(50_000), 1);
}

/// `secs` of sound into a device whose clock is `ppm` fast: 30 ms frames at 8 kHz, 20 ms
/// callbacks, on simulated time. Gives the counters and the moves the aligner made after the
/// first 10 s.
fn play_on_a_drifting_device(ppm: f64, secs: u64) -> (Counters, u64) {
    let t = Instant::now();
    let mut path = AudioPath::new(AudioSettings::default(), t);
    let q = stereo_queue();
    q.device_delay_us.store(20_000, Ordering::Relaxed);
    let c = Counters::default();
    let picture = pic(25_000);
    let mut out = vec![0f32; 2 * 160];
    let callback_us = 20_000.0 / (1.0 + ppm / 1e6);
    let mut callbacks = 0u64;
    let mut moves_at_10_s = 0;
    for frame in 0..secs * 1_000_000 / 30_000 {
        let at_us = frame * 30_000;
        // every callback before this frame arrives (the first one 7 ms in)
        loop {
            let due = 7_000.0 + callbacks as f64 * callback_us;
            if due >= at_us as f64 {
                break;
            }
            q.play(&mut out, t + Duration::from_micros(due as u64), &c);
            callbacks += 1;
        }
        let now = t + Duration::from_micros(at_us);
        path.on_audio(sound(8_000, vec![0.1; 2 * 240]), now, &q, &c, &picture);
        let hold = picture.hold_us.load(Ordering::Relaxed);
        let hold = slew(hold, picture.hold_target_us.load(Ordering::Relaxed));
        picture.hold_us.store(hold, Ordering::Relaxed);
        if at_us <= 10_000_000 {
            moves_at_10_s = c.av_corrections.load(Ordering::Relaxed);
        }
    }
    let moves = c.av_corrections.load(Ordering::Relaxed) - moves_at_10_s;
    (c, moves)
}

/// vstack#51, Besiedka 22.12.2026: the HDMI clock ran ~12 ppm faster than the source's, the
/// queue drained and ran dry about once an hour, whatever `latency_ms` was.
#[test]
fn a_faster_device_never_drains_the_queue() {
    let (c, moves) = play_on_a_drifting_device(200.0, 450);
    assert_eq!(c.audio_underruns.load(Ordering::Relaxed), 0);
    assert_eq!(moves, 0, "the sound keeps its delay, the picture its wait");
}

/// The other side: a slower device filled the queue until the aligner cut the sound.
#[test]
fn a_slower_device_never_fills_the_queue() {
    let (c, moves) = play_on_a_drifting_device(-200.0, 450);
    assert_eq!(c.audio_underruns.load(Ordering::Relaxed), 0);
    assert_eq!(moves, 0, "no sound is cut");
}

/// The rate found is in the status, and gone with the sound.
#[test]
fn the_sounds_rate_is_reported_while_it_plays() {
    let (c, _) = play_on_a_drifting_device(200.0, 150);
    let mppm = c.sound_rate_mppm.load(Ordering::Relaxed);
    assert!((180_000..=250_000).contains(&mppm), "{mppm}");
    no_sound(&pic(25_000), &c);
    assert_eq!(c.sound_rate_mppm.load(Ordering::Relaxed), 0);
}

/// A move by the aligner sets a new delay to keep: without it the rate would bring back what was
/// cut, and the aligner would cut it again.
#[test]
fn a_cut_delay_stays_cut() {
    let t = Instant::now();
    let mut path = AudioPath::new(AudioSettings::default(), t);
    let q = stereo_queue();
    let c = Counters::default();
    let picture = pic(25_000);
    let mut out = vec![0f32; 2 * 160];
    let mut after_cut = None;
    for n in 0..60 * 25u64 {
        let now = t + Duration::from_millis(40 * n);
        q.play(&mut out, now, &c);
        q.play(&mut out, now, &c);
        if n == 25 * 10 {
            // 200 ms arrive at once: the aligner cuts them back to the floor
            q.push(&vec![0.1; 2 * 1_600], 2, 8_000, &c);
        }
        path.on_audio(sound(8_000, vec![0.1; 2 * 320]), now, &q, &c, &picture);
        let hold = picture.hold_us.load(Ordering::Relaxed);
        let hold = slew(hold, picture.hold_target_us.load(Ordering::Relaxed));
        picture.hold_us.store(hold, Ordering::Relaxed);
        // once the burst has aged out of the floor (12 s later) the last cut is made
        if n == 800 {
            assert_eq!(c.audio_underruns.load(Ordering::Relaxed), 0);
            after_cut = Some((q.queued(), c.av_corrections.load(Ordering::Relaxed)));
        }
        if n >= 800 {
            let mppm = c.sound_rate_mppm.load(Ordering::Relaxed);
            assert!(mppm.abs() < 5_000, "{mppm} at frame {n}: steering back");
        }
    }
    let (queued, moves) = after_cut.expect("32 s played");
    assert_eq!(moves, 3, "one at the start, the burst's own, the cut");
    assert_eq!(c.av_corrections.load(Ordering::Relaxed), moves);
    let end = q.queued();
    assert!(
        end.abs_diff(queued) < Duration::from_millis(9),
        "{queued:?} then {end:?}"
    );
}

#[test]
fn a_failure_is_new_once_until_it_is_over() {
    let mut was = false;
    let seen = [false, true, true, false, true].map(|is| newly(&mut was, is));
    assert_eq!(seen, [false, true, false, false, true]);
}

/// A wall's drawn picture: its number, and its wait after its arrival.
struct Due(u8, Duration);

impl DelayItem for ReceivedFrame {
    fn bytes(&self) -> usize {
        self.data.len()
    }
    fn wait(&self) -> Duration {
        Duration::ZERO
    }
}

impl DelayItem for Due {
    fn bytes(&self) -> usize {
        1
    }
    fn wait(&self) -> Duration {
        self.1
    }
}

/// vstack#130, cam3: an output that missed one refresh showed every later picture of the wall a
/// refresh late, because each next one was due before the refresh the late one went in with.
#[test]
fn a_wall_s_picture_that_missed_its_refresh_is_left_out_for_the_next() {
    let ms = Duration::from_millis;
    let s = Shared::<Due>::default();
    let c = Counters::default();
    let t = Instant::now() - ms(100);
    let refreshed = Some(t + ms(72));
    let take = |timeout| s.take_after(refreshed, timeout, &c).map(|(f, ..)| f.0);
    // due 60 ms after t, before the refresh that showed the one before it, and in the future
    s.offer(Due(1, ms(60)), t, &c);
    s.offer(Due(2, ms(130)), t, &c);
    assert_eq!(take(ms(500)), Some(2));
    assert!(Instant::now() >= t + ms(130));
    assert_eq!(c.video_dropped.load(Ordering::Relaxed), 1);
    // with nothing newer waiting it is left out once, so a stream late for good still shows
    s.offer(Due(6, ms(60)), t, &c);
    assert_eq!(take(ms(1)), None);
    assert_eq!(c.video_dropped.load(Ordering::Relaxed), 2);
    s.offer(Due(3, ms(60)), t, &c);
    assert_eq!(take(ms(500)), Some(3));
    // one due at the refresh or after it is in time
    s.offer(Due(4, ms(72)), t, &c);
    s.offer(Due(5, ms(60_000)), t, &c);
    assert_eq!(take(ms(500)), Some(4));
    assert_eq!(take(ms(1)), None);
    assert_eq!(c.video_dropped.load(Ordering::Relaxed), 2);
}

#[test]
fn the_wait_for_the_sound_counts_before_a_picture_is_called_late() {
    let ms = Duration::from_millis;
    let s = Shared::<Due>::default();
    let c = Counters::default();
    s.hold_us.store(50_000, Ordering::Relaxed);
    s.hold_target_us.store(50_000, Ordering::Relaxed);
    let t = Instant::now() - ms(100);
    s.offer(Due(1, ms(0)), t, &c);
    let taken = s.take_after(Some(t + ms(40)), ms(1), &c);
    assert_eq!(taken.map(|(f, ..)| f.0), Some(1));
}

#[test]
fn a_copied_frame_is_stamped_with_its_timecode() {
    let f = || ReceivedFrame {
        timecode_100ns: 77,
        ..bgrx(1)
    };
    assert_eq!(f().stamp(), 77);
    assert_eq!(Frame::One(f()).stamp(), 77);
}

fn wall_config(ms: Option<u32>) -> ScreenConfig {
    let mut c = ScreenConfig::default();
    c.video.wall_reserve_ms = ms;
    c
}

fn seat(wall: &Arc<crate::wall::Wall>, rx: watch::Receiver<ScreenConfig>) -> Seat {
    Seat {
        wall: wall.clone(),
        key: "HDMI-A-1".into(),
        config: rx,
    }
}

#[test]
fn a_wall_s_picture_waits_for_the_reserve_and_not_for_the_sound() {
    let (tx, rx) = watch::channel(wall_config(Some(50)));
    let shared = Arc::new(Shared::seated(seat(&Arc::default(), rx)));
    // it played with sound before
    shared.hold_us.store(90_000, Ordering::Relaxed);
    shared.hold_target_us.store(90_000, Ordering::Relaxed);
    let pool = Pool::new(2, 4);
    let arrivals = Arc::new(Mailbox::<ReceivedFrame>::default());
    let c = Arc::new(Counters::default());
    let stop = Arc::new(AtomicBool::new(false));
    let (p, sh, a, cc, st) = (
        pool.clone(),
        shared.clone(),
        arrivals.clone(),
        c.clone(),
        stop.clone(),
    );
    let drawer = std::thread::spawn(move || draw_frames(&LoopCanvas, &p, &a, &sh, &cc, &st));
    let show_from = |timecode_100ns, at: Instant| {
        let f = ReceivedFrame {
            timecode_100ns,
            ..bgrx(1)
        };
        arrivals.put(f, at, &c);
        let (d, _, due) = shared.take(Duration::from_secs(5), &c).expect("drawn");
        (d.stamp, due.saturating_duration_since(at))
    };
    let show = |timecode_100ns| show_from(timecode_100ns, Instant::now());
    let first = show(17_000_000_000_000_000);
    assert_eq!(c.wall_late.load(Ordering::Relaxed), 0);
    // 60 ms on its way with a reserve of 50: too late
    show_from(0, Instant::now() - Duration::from_millis(60));
    assert_eq!(c.wall_late.load(Ordering::Relaxed), 1);
    tx.send(wall_config(None)).unwrap();
    let alone = show(17_000_000_000_166_667);
    // alone, the wait for the sound is its own and stays
    shared.hold_us.store(90_000, Ordering::Relaxed);
    let with_sound = show(17_000_000_000_333_334);
    stop.store(true, Ordering::Relaxed);
    arrivals.wake();
    drawer.join().unwrap();
    assert_eq!(first.0, 17_000_000_000_000_000);
    // to the nanosecond the clock's step is kept in
    assert!(first.1.abs_diff(Duration::from_millis(50)) < Duration::from_micros(1));
    assert_eq!(alone.1, Duration::ZERO, "it left the wall");
    assert_eq!(with_sound.1, Duration::from_millis(90));
}

#[test]
fn the_flip_thread_leaves_out_a_wall_s_late_picture_and_counts_one_apart() {
    let ms = Duration::from_millis;
    for (reserve, flipped, apart) in [(Some(50), vec![2], 1), (None, vec![1, 2], 0)] {
        let wall = Arc::<crate::wall::Wall>::default();
        let (_tx, rx) = watch::channel(wall_config(reserve));
        let shared = Shared::seated(seat(&wall, rx));
        let c = Counters::default();
        let now = Instant::now() + ms(20);
        let mut screen = fake_screen(None, flipped.len());
        screen.refresh = Some((now, ms(16)));
        // another output showed picture 2 a refresh earlier
        wall.shown(&"HDMI-A-2".into(), 2, now - ms(16), ms(16));
        let pool = Pool::new(3, 6);
        for (n, wait) in [(1usize, ms(0)), (2, ms(60))] {
            assert_eq!(pool.acquire(), crate::present::Acquire::Free(n));
            let mut d = Drawn::new(n, 100, &pool);
            (d.stamp, d.wait) = (n as i64, wait);
            shared.offer(d, Instant::now(), &c);
        }
        let want = ScreenConfig::default();
        run_flip(&screen, &pool, &want, ScreenConfig::default(), &shared, &c);
        assert_eq!(*screen.flips.lock().unwrap(), flipped);
        assert_eq!(c.wall_apart.load(Ordering::Relaxed), apart);
    }
}

#[test]
fn two_pictures_at_once_both_wait_on_a_wall() {
    let options = recv_options(&VideoSettings::default(), false, false);
    let show = Show {
        source: "F",
        options,
        bandwidth: VideoBandwidth::Full,
    };
    for (reserve, dropped) in [(Some(50), 0), (None, 1)] {
        let (_tx, rx) = watch::channel(wall_config(reserve));
        let mut s = fed_sink("HDMI-A-1");
        Arc::get_mut(&mut s).unwrap().config = rx;
        assign(&s, 1);
        for _ in 0..2 {
            deliver_video(1, [&*s].into_iter(), &show, frame(1), Instant::now());
        }
        assert_eq!(s.counters.video_dropped.load(Ordering::Relaxed), dropped);
    }
}

/// vstack#51: a pause counts on the screens that play the source's sound, by who made it.
#[test]
fn a_pause_in_the_sound_counts_on_the_screens_that_play_it() {
    let screens = [fed_sink("HDMI-A-1"), fed_sink("HDMI-A-2"), fed_sink("DP-1")];
    let now = Instant::now();
    let mut fed: Vec<_> = screens.iter().map(|s| Fed::new(s.clone(), now)).collect();
    // the first plays it, the second has its sound off, the third is another receiver's
    assign(&screens[0], 1);
    assign(&screens[1], 1);
    fed[1].current.audio.source = AudioSource::Off;
    assign(&screens[2], 2);
    let counted = |i: usize| {
        let t = screens[i].counters.totals();
        (t.audio_pauses_sender, t.audio_pauses_way)
    };
    for (cause, want) in [
        (Cause::Unknown, (0, 0)),
        (Cause::Sender, (1, 0)),
        (Cause::Way, (1, 1)),
        (Cause::Both, (2, 2)),
    ] {
        assert!(count_pause(1, &fed, cause), "{cause:?}: one plays it");
        assert_eq!(counted(0), want, "{cause:?}");
    }
    assert_eq!((counted(1), counted(2)), ((0, 0), (0, 0)));
    assert!(!count_pause(1, &fed[1..], Cause::Way), "none plays it");
}

/// A canvas of 4 x 2 pixels in normal memory, and the part of a picture it shows.
struct Memory(
    std::sync::Mutex<Vec<Vec<u8>>>,
    Option<vdisplay_config::Part>,
);

impl Memory {
    fn pixel(&self, idx: usize) -> u8 {
        self.0.lock().unwrap()[idx][0]
    }
}

impl crate::present::Canvas for Memory {
    fn format(&self) -> crate::kms::OutFormat {
        crate::kms::OutFormat::Xrgb8888
    }
    fn height(&self) -> usize {
        2
    }
    fn buffer_bytes(&self) -> usize {
        32
    }
    fn add_buffer(&self) -> anyhow::Result<usize> {
        let mut all = self.0.lock().unwrap();
        all.push(vec![0; 32]);
        Ok(all.len() - 1)
    }
    fn shown<'a>(&self, fourcc: u32, pic: Picture<'a>) -> Picture<'a> {
        pic.part(fourcc, self.1)
    }
    fn draw_rows(
        &self,
        idx: usize,
        fourcc: u32,
        pic: Picture<'_>,
        rows: std::ops::Range<usize>,
        maps: &mut crate::kms::ColumnMaps,
    ) -> bool {
        let dst = &mut self.0.lock().unwrap()[idx];
        let pic = self.shown(fourcc, pic);
        crate::draw::draw_frame_rows(fourcc, pic, self.format(), dst, 4, 2, 16, maps, rows)
    }
    fn read(&self, idx: usize, kept: &mut Vec<u8>) -> bool {
        kept.clone_from(&self.0.lock().unwrap()[idx]);
        true
    }
    fn draw_aside(
        &self,
        fourcc: u32,
        pic: Picture<'_>,
        maps: &mut crate::kms::ColumnMaps,
        live: &mut Vec<u8>,
    ) -> bool {
        live.resize(32, 0);
        let pic = self.shown(fourcc, pic);
        crate::draw::draw_frame(fourcc, pic, self.format(), live, 4, 2, 16, maps)
    }
    fn mix_rows(
        &self,
        idx: usize,
        rows: std::ops::Range<usize>,
        fade: &crate::present::Fade,
    ) -> bool {
        crate::comeback::mix_rows(fade, &mut self.0.lock().unwrap()[idx], 16, rows)
    }
}

/// Runs `test` beside a drawer on `canvas` for `shared`.
fn drawing(
    canvas: &Memory,
    shared: &Shared,
    c: &Counters,
    test: impl FnOnce(&Mailbox<ReceivedFrame>),
) {
    let pool = Pool::new(2, 6);
    let arrivals = Mailbox::<ReceivedFrame>::default();
    let stop = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| draw_frames(canvas, &pool, &arrivals, shared, c, &stop));
        // a failed test stops the drawer too
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| test(&arrivals)));
        stop.store(true, Ordering::Relaxed);
        arrivals.wake();
        if let Err(e) = done {
            std::panic::resume_unwind(e);
        }
    });
}

/// The next picture `shared` shows, as the flip thread takes it.
fn next_pixel(canvas: &Memory, shared: &Shared, c: &Counters, wait: u64) -> Option<u8> {
    let (d, ..) = shared.take(Duration::from_millis(wait), c)?;
    shared.on_screen.store(d.idx, Ordering::Release);
    Some(canvas.pixel(d.idx))
}

fn memory() -> Memory {
    Memory(std::sync::Mutex::new(vec![vec![0; 32]; 2]), None)
}

fn until(what: &str, is: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !is() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// vstack#148: after a loss the black pictures are left out, the first good one begins the fade
/// over the last picture, and after it the live one is shown as it is.
#[test]
fn a_lost_source_comes_back_through_a_fade() {
    let (_tx, rx) = watch::channel(wall_config(None));
    let shared = Shared::seated(seat(&Arc::default(), rx));
    let (canvas, c) = (memory(), Counters::default());
    drawing(&canvas, &shared, &c, |arrivals| {
        // the pictures' arrivals run ahead of the clock: the test waits for no loss
        let t = Instant::now();
        let show = |tag: u8, ms: u64| {
            arrivals.put(bgrx(tag), t + Duration::from_millis(ms), &c);
            next_pixel(&canvas, &shared, &c, ms + 2_000)
        };
        assert_eq!(show(200, 0), Some(200));
        assert!(!c.returning(Instant::now()), "it plays");
        arrivals.put(bgrx(0), t + Duration::from_millis(2_100), &c);
        until("it waits", || c.returning(Instant::now()));
        assert_eq!(
            show(100, 2_200),
            Some(200),
            "the fade begins at the kept one"
        );
        assert_eq!(show(100, 2_700), Some(150));
        assert_eq!(show(100, 3_200), Some(100));
        assert_eq!(show(0, 3_300), Some(0), "a black one in play is shown");
    });
    assert_eq!(c.video_dropped.load(Ordering::Relaxed), 0);
}

/// vstack#215: a screen that shows a part waits for a picture in its own part; one beside it
/// is no picture here.
#[test]
fn a_part_that_is_black_after_a_loss_is_waited_for() {
    let (_tx, rx) = watch::channel(wall_config(None));
    let shared = Shared::seated(seat(&Arc::default(), rx));
    let mut canvas = memory();
    canvas.1 = Some(vdisplay_config::Part {
        width: 4,
        height: 2,
        x: 4,
        y: 0,
    });
    // bright on the left, `tag` in the part on the right
    let half = |tag: u8| {
        let row = [[255; 16], [tag; 16]].concat();
        ReceivedFrame {
            width: 8,
            stride: 32,
            data: row.repeat(2),
            ..bgrx(0)
        }
    };
    let c = Counters::default();
    drawing(&canvas, &shared, &c, |arrivals| {
        let t = Instant::now();
        let at = |ms: u64| t + Duration::from_millis(ms);
        arrivals.put(half(200), t, &c);
        assert_eq!(next_pixel(&canvas, &shared, &c, 2_000), Some(200));
        arrivals.put(half(0), at(2_100), &c);
        until("it waits", || c.returning(Instant::now()));
        assert_eq!(next_pixel(&canvas, &shared, &c, 100), None);
        arrivals.put(half(100), at(2_200), &c);
        let first = next_pixel(&canvas, &shared, &c, 4_200);
        assert_eq!(first, Some(200), "the fade begins at the kept one");
    });
}

/// A sender that gives a still once, and then nothing: its fade ends all the same.
#[test]
fn a_still_that_comes_once_after_a_loss_is_shown() {
    let (_tx, rx) = watch::channel(wall_config(None));
    let shared = Shared::seated(seat(&Arc::default(), rx));
    let (canvas, c) = (memory(), Counters::default());
    drawing(&canvas, &shared, &c, |arrivals| {
        let now = Instant::now();
        arrivals.put(bgrx(200), now - Duration::from_millis(2_100), &c);
        assert_eq!(next_pixel(&canvas, &shared, &c, 2_000), Some(200));
        arrivals.put(bgrx(100), now, &c);
        // until it is left alone: a share of 254 of 256 reads 100 too, so that is not the end
        let (mut seen, mut last) = (vec![], now);
        while let Some(px) = next_pixel(&canvas, &shared, &c, 300) {
            seen.push(px);
            last = Instant::now();
            assert!(last - now < Duration::from_secs(5), "no end: {seen:?}");
        }
        assert_eq!((seen.first(), seen.last()), (Some(&200), Some(&100)));
        assert!(seen.is_sorted_by(|a, b| a >= b), "{seen:?}");
        assert!(seen.len() > 5, "{seen:?}");
        assert!(last - now >= Duration::from_secs(1), "{seen:?}");
    });
}

/// The screens of one wall share their way back: one waits until the other has pictures too.
#[test]
fn a_wall_s_screens_come_back_together() {
    let wall = Arc::default();
    let (_tx, rx) = watch::channel(wall_config(Some(50)));
    let shared = |key: &str| {
        let mut s = seat(&wall, rx.clone());
        s.key = key.into();
        Shared::seated(s)
    };
    let (a, b) = (shared("A"), shared("B"));
    let (on_a, on_b) = (memory(), memory());
    let (ca, cb) = (Counters::default(), Counters::default());
    drawing(&on_a, &a, &ca, |to_a| {
        drawing(&on_b, &b, &cb, |to_b| {
            let now = Instant::now();
            for (to, c) in [(to_a, &ca), (to_b, &cb)] {
                to.put(bgrx(200), now - Duration::from_millis(1_900), c);
            }
            assert_eq!(next_pixel(&on_a, &a, &ca, 2_000), Some(200));
            assert_eq!(next_pixel(&on_b, &b, &cb, 2_000), Some(200));
            // both are seen to be lost
            std::thread::sleep(Duration::from_millis(400));
            to_a.put(bgrx(100), Instant::now(), &ca);
            until("A waits for B", || ca.returning(Instant::now()));
            assert_eq!(next_pixel(&on_a, &a, &ca, 300), None);
            to_b.put(bgrx(0), Instant::now(), &cb);
            assert_eq!(next_pixel(&on_b, &b, &cb, 1_000), Some(200));
            assert!(next_pixel(&on_a, &a, &ca, 1_000).is_some());
        });
    });
}
