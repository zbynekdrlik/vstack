use super::*;

#[test]
fn channels_map_one_to_one_mono_to_both_and_the_rest_silent() {
    let mut out = VecDeque::new();
    map_channels(&[1.0, 2.0, 3.0, 4.0], 2, 2, &mut out);
    assert_eq!(out, [1.0, 2.0, 3.0, 4.0]);
    out.clear();
    map_channels(&[1.0, 2.0], 1, 3, &mut out);
    assert_eq!(out, [1.0, 1.0, 0.0, 2.0, 2.0, 0.0]);
    out.clear();
    map_channels(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0], 3, 2, &mut out);
    assert_eq!(out, [1.0, 2.0, 4.0, 5.0]);
    out.clear();
    map_channels(&[1.0, 2.0, 3.0, 4.0], 2, 4, &mut out);
    assert_eq!(out, [1.0, 2.0, 0.0, 0.0, 3.0, 4.0, 0.0, 0.0]);
    out.clear();
    map_channels(&[1.0], 0, 2, &mut out);
    map_channels(&[1.0], 1, 0, &mut out);
    assert!(out.is_empty());
}

fn queue(channels: u16) -> Queue {
    let q = Queue::default();
    q.channels.store(channels, Ordering::Relaxed);
    q
}

#[test]
fn the_queue_measures_moves_and_fills() {
    let c = Counters::default();
    let q = queue(2);
    // 480 stereo frames at 48 kHz = 10 ms.
    let src: Vec<f32> = (0..960).map(|i| i as f32).collect();
    assert_eq!(q.push(&src, 2, 48_000, &c), 0);
    assert_eq!(q.queued(), Duration::from_millis(10));
    q.apply(Align::Pad(Duration::from_millis(5)));
    assert_eq!(q.queued(), Duration::from_millis(15));
    q.apply(Align::Keep);
    assert_eq!(q.queued(), Duration::from_millis(15));
    // The padding went in front and comes out first.
    let mut out = [9f32; 4];
    assert!(!q.fill(&mut out));
    assert_eq!(out, [0.0; 4]);
    q.clear();
    q.push(&src, 2, 48_000, &c);
    assert!(!q.fill(&mut out));
    assert_eq!(out, [0.0, 1.0, 2.0, 3.0]);
    // Draining past the end fills silence and reports it.
    let mut rest = vec![9f32; 960];
    assert!(q.fill(&mut rest));
    assert_eq!(rest[955], 959.0);
    assert_eq!(rest[956..], [0.0; 4]);
    let mut ints = [7i16; 2];
    assert!(q.fill(&mut ints));
    assert_eq!(ints, [0, 0]);
}

#[test]
fn a_drop_stops_at_the_floor() {
    // The floor: the largest source frame queued + the largest device callback + FLOOR_MARGIN.
    // Right after a push the queue must last until the next push and one callback more, so
    // moving the sound never empties it (vstack#51, cam1: drained to nothing, 5 underruns/s).
    let c = Counters::default();
    let q = queue(2);
    let ten_ms = vec![0f32; 960];
    for _ in 0..20 {
        q.push(&ten_ms, 2, 48_000, &c);
    }
    let mut chunk = vec![0f32; 480]; // a 5 ms callback
    q.fill(&mut chunk);
    assert_eq!(q.queued(), Duration::from_millis(195));
    assert!(q.apply(Align::Drop(Duration::from_secs(1))));
    assert_eq!(q.queued(), Duration::from_millis(10 + 5) + FLOOR_MARGIN);
    assert!(
        !q.apply(Align::Drop(Duration::from_millis(5))),
        "at the floor nothing moves"
    );
    // A shorter drop above the floor takes exactly what it asks for.
    for _ in 0..5 {
        q.push(&ten_ms, 2, 48_000, &c);
    }
    assert!(q.apply(Align::Drop(Duration::from_millis(30))));
    assert_eq!(
        q.queued(),
        Duration::from_millis(10 + 5 + 20) + FLOOR_MARGIN
    );
    // A new stream (clear) forgets the old sizes: a 1 s frame no longer holds the floor up.
    q.push(&vec![0f32; 96_000], 2, 48_000, &c);
    q.clear();
    for _ in 0..20 {
        q.push(&ten_ms, 2, 48_000, &c);
    }
    q.apply(Align::Drop(Duration::from_secs(1)));
    assert_eq!(q.queued(), Duration::from_millis(10) + FLOOR_MARGIN);
}

#[test]
fn the_queue_is_bounded_and_a_rate_change_empties_it() {
    let c = Counters::default();
    let q = queue(1);
    let second = vec![0.5f32; 48_000];
    assert_eq!(q.push(&second, 1, 48_000, &c), 0);
    assert_eq!(c.audio_overruns.load(Ordering::Relaxed), 0);
    assert_eq!(q.push(&second[..480], 1, 48_000, &c), 480);
    assert_eq!(c.audio_overruns.load(Ordering::Relaxed), 1);
    assert_eq!(q.queued(), Duration::from_secs(1));
    // A new rate empties and closes the queue: the old-rate stream must not play it.
    assert_eq!(q.push(&second[..441], 1, 44_100, &c), 0);
    assert_eq!(q.rate.load(Ordering::Relaxed), 44_100);
    assert_eq!(q.channels.load(Ordering::Relaxed), 0);
    q.channels.store(1, Ordering::Relaxed);
    assert_eq!(q.queued(), Duration::ZERO);
    // Once the output reopens at the new rate, its frames queue.
    q.push(&second[..441], 1, 44_100, &c);
    assert_eq!(q.queued(), Duration::from_millis(10));
}

#[test]
fn the_queue_reserves_its_bound_and_a_margin() {
    assert_eq!(Queue::margin(48_000, 2), 9_600);
    let q = queue(2);
    q.reserve_for(48_000, 2);
    let cap = q.lock().capacity();
    assert!(
        (96_000 + 9_600..2 * (96_000 + 9_600)).contains(&cap),
        "{cap}"
    );
}

#[test]
fn padding_takes_its_room_under_the_final_lock() {
    let c = Counters::default();
    let q = queue(1);
    q.push(&vec![0.0; 47_520], 1, 48_000, &c); // 990 ms
    q.apply(Align::Pad(Duration::from_millis(500)));
    assert_eq!(q.queued(), Duration::from_secs(1), "only the 10 ms of room");
}

#[test]
fn without_a_device_only_the_rate_is_noted() {
    let c = Counters::default();
    let q = queue(0);
    assert_eq!(q.push(&[1.0; 96], 2, 48_000, &c), 0);
    assert_eq!(q.rate.load(Ordering::Relaxed), 48_000);
    assert_eq!(q.queued(), Duration::ZERO);
    q.channels.store(2, Ordering::Relaxed);
    assert_eq!(q.queued(), Duration::ZERO, "nothing was queued");
}

#[test]
fn the_audio_delay_is_the_queue_plus_the_device() {
    let c = Counters::default();
    let q = queue(2);
    q.push(&[0.0; 960], 2, 48_000, &c);
    q.device_delay_us.store(25_000, Ordering::Relaxed);
    assert_eq!(audio_delay_us(&q, std::time::Instant::now()), 35_000);
}

#[test]
fn the_bound_counts_frames_of_every_channel() {
    assert_eq!(Queue::max_samples(48_000, 2), 96_000);
    assert_eq!(Queue::max_samples(44_100, 3), 132_300);
    let c = Counters::default();
    let q = queue(2);
    let second: Vec<f32> = vec![0.25; 96_000];
    assert_eq!(q.push(&second, 2, 48_000, &c), 0);
    // 100 more stereo frames: 100 frames (200 samples) go.
    assert_eq!(q.push(&second[..200], 2, 48_000, &c), 100);
    assert_eq!(q.queued(), Duration::from_secs(1));
}

#[test]
fn padding_never_grows_the_queue_past_its_bound() {
    let c = Counters::default();
    let q = queue(2);
    q.push(&[0.0; 960], 2, 48_000, &c);
    q.apply(Align::Pad(Duration::from_secs(5)));
    assert_eq!(q.queued(), Duration::from_secs(1));
}

#[test]
fn an_underrun_counts_only_once_the_device_played() {
    let c = Counters::default();
    let q = queue(2);
    q.note_fill(true, &c);
    assert_eq!(
        c.audio_underruns.load(Ordering::Relaxed),
        0,
        "not started yet"
    );
    assert!(!q.playing.load(Ordering::Relaxed));
    // a full fill marks it playing (under the samples lock, vstack#67 review 5)
    q.push(&[0.5; 960], 2, 48_000, &c);
    let mut out = vec![0.0f32; 960];
    let short = q.fill(&mut out);
    assert!(!short);
    q.note_fill(short, &c);
    assert!(q.playing.load(Ordering::Relaxed));
    q.note_fill(true, &c);
    q.note_fill(true, &c);
    assert_eq!(c.audio_underruns.load(Ordering::Relaxed), 2);
}

#[test]
fn the_device_buffer_follows_the_latency() {
    assert_eq!(buffer_frames(48_000, 60), 2_880);
    assert_eq!(buffer_frames(44_100, 100), 4_410);
    assert_eq!(buffer_frames(48_000, 1), 64, "at least 64 frames");
}

#[test]
fn clear_empties_the_queue() {
    let c = Counters::default();
    let q = queue(1);
    q.push(&[0.5; 480], 1, 48_000, &c);
    q.clear();
    assert_eq!(q.queued(), Duration::ZERO);
}

#[test]
fn the_callback_thread_takes_the_normal_nice_level() {
    // Run on a thread of its own at the unit's nice 19, as the service's threads are.
    let r = std::thread::spawn(|| {
        let tid = unsafe { libc::gettid() } as libc::id_t;
        assert_eq!(unsafe { libc::setpriority(libc::PRIO_PROCESS, tid, 19) }, 0);
        let r = raise_priority();
        let nice = unsafe { libc::getpriority(libc::PRIO_PROCESS, tid) };
        (r, nice)
    })
    .join()
    .unwrap();
    // Unprivileged (CI, this account): EACCES and the level stays; root (a box): nice 0.
    // Allowed: root, or an RLIMIT_NICE that reaches nice 0 (the limit is 20 - nice).
    let mut lim = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    unsafe { libc::getrlimit(libc::RLIMIT_NICE, &mut lim) };
    if unsafe { libc::geteuid() } == 0 || lim.rlim_cur >= (20 - AUDIO_NICE) as libc::rlim_t {
        assert_eq!(r, (0, AUDIO_NICE));
    } else {
        assert_eq!(r, (libc::EACCES as i64, 19));
    }
}

#[test]
fn the_priority_is_set_once_per_stream() {
    let q = queue(2);
    q.raise_priority_once();
    assert!(q.priority_set.load(Ordering::Relaxed));
    // A later callback leaves the first result alone.
    q.priority_result.store(99, Ordering::Relaxed);
    q.raise_priority_once();
    assert_eq!(q.priority_result.load(Ordering::Relaxed), 99);
}

#[test]
fn a_frame_mapped_for_a_reopened_device_is_not_queued() {
    // A push maps for the channel count it read, then commits under the lock: a device reopened
    // with another count in between makes the commit refuse the frame.
    let c = Counters::default();
    let q = queue(6);
    let mapped: VecDeque<f32> = vec![1.0; 960].into();
    assert_eq!(
        q.commit(mapped.clone(), 2, 48_000, &c),
        480,
        "the frame is lost ..."
    );
    assert_eq!(
        c.audio_reopen_drops.load(Ordering::Relaxed),
        1,
        "... and counted"
    );
    assert_eq!(
        c.audio_overruns.load(Ordering::Relaxed),
        0,
        "not as an overrun"
    );
    assert_eq!(q.queued(), Duration::ZERO);
    assert_eq!(
        q.commit(mapped.clone(), 0, 48_000, &c),
        0,
        "no device when mapped"
    );
    q.channels.store(2, Ordering::Relaxed);
    q.rate.store(48_000, Ordering::Relaxed);
    assert_eq!(q.commit(mapped, 2, 48_000, &c), 0);
    assert_eq!(q.queued(), Duration::from_millis(10));
}

#[test]
fn a_move_reports_whether_anything_moved() {
    let c = Counters::default();
    let q = queue(2);
    assert!(
        !q.apply(Align::Drop(Duration::from_millis(5))),
        "nothing queued to drop"
    );
    assert!(!q.apply(Align::Keep));
    for _ in 0..10 {
        q.push(&[0.0; 960], 2, 48_000, &c);
    }
    assert!(q.apply(Align::Drop(Duration::from_millis(5))));
    assert!(q.apply(Align::Pad(Duration::from_millis(5))));
    q.push(&vec![0.0; 96_000], 2, 48_000, &c);
    assert!(
        !q.apply(Align::Pad(Duration::from_millis(5))),
        "a full queue has no room"
    );
}

#[test]
fn a_frame_longer_than_the_bound_keeps_its_newest_part_without_growing_the_queue() {
    let c = Counters::default();
    let q = queue(1);
    q.reserve_for(48_000, 1);
    let cap = q.lock().capacity();
    q.push(&[0.0; 4_800], 1, 48_000, &c);
    // 2 s in one frame: the old 100 ms and the frame's first second go.
    let long: Vec<f32> = (0..96_000).map(|i| i as f32).collect();
    assert_eq!(q.push(&long, 1, 48_000, &c), 4_800 + 48_000);
    assert_eq!(c.audio_overruns.load(Ordering::Relaxed), 1);
    assert_eq!(q.queued(), Duration::from_secs(1));
    let mut first = [0f32; 1];
    q.fill(&mut first);
    assert_eq!(first[0], 48_000.0, "the newest second remains");
    assert_eq!(q.lock().capacity(), cap, "never reallocated");
}

#[test]
fn padding_for_a_reopened_device_is_not_applied() {
    let c = Counters::default();
    let q = queue(2);
    q.push(&[0.0; 960], 2, 48_000, &c);
    // Allocated for 2 channels, but the device now has 6: nothing lands.
    q.channels.store(6, Ordering::Relaxed);
    assert!(!q.pad_into(VecDeque::new(), 480, 2, 48_000, 96_000));
    q.channels.store(2, Ordering::Relaxed);
    assert_eq!(q.queued(), Duration::from_millis(10));
    // Sized for another rate (the stream reopened at 44.1 kHz): nothing lands either.
    assert!(!q.pad_into(VecDeque::new(), 480, 2, 44_100, 96_000));
    assert_eq!(q.queued(), Duration::from_millis(10));
    // For the same count and rate it lands, in front.
    assert!(q.pad_into(VecDeque::new(), 480, 2, 48_000, 96_000));
    assert_eq!(q.queued(), Duration::from_millis(15));
}

#[test]
fn a_stream_opens_the_queue_only_at_the_current_rate() {
    let q = queue(0);
    q.rate.store(48_000, Ordering::Relaxed);
    assert!(!q.open_at(44_100, 2), "the source moved on to 48 kHz");
    assert_eq!(q.channels.load(Ordering::Relaxed), 0);
    assert!(q.open_at(48_000, 2));
    assert_eq!(q.channels.load(Ordering::Relaxed), 2);
}

#[test]
fn a_window_max_forgets_a_value_two_windows_old() {
    let mut w = WindowMax::default();
    w.note(500);
    for _ in 1..SIZE_WINDOW {
        w.note(10);
    }
    // a whole window: 500 is now the previous window's, still counted
    assert_eq!(w.get(), 500);
    for _ in 0..SIZE_WINDOW - 1 {
        w.note(20);
    }
    assert_eq!(w.get(), 500, "one short of the second window");
    w.note(20);
    assert_eq!(w.get(), 20);
}

#[test]
fn the_floor_follows_the_gap_and_a_frame_past_the_bound_is_cut() {
    let c = Counters::default();
    let q = queue(1);
    q.push(&[0.0; 480], 1, 48_000, &c); // a 10 ms frame
    let mut out = [0f32; 480];
    for _ in 0..3 {
        q.fill(&mut out); // 30 ms taken before the next push
    }
    q.push(&[0.0; 480], 1, 48_000, &c);
    assert_eq!(q.floor_samples(48_000, 1), 1_440 + 480 + 960);
    // a 2 s frame counts only as the 1 s the queue can hold
    q.clear();
    q.push(&vec![0.0; 96_000], 1, 48_000, &c);
    assert_eq!(q.floor_samples(48_000, 1), 48_000 + 960);
}

#[test]
fn a_new_source_rate_counts_no_underrun_while_the_output_rebuilds() {
    // vstack#67 review 6: a rate change closes the queue; the callbacks before the output
    // rebuilds at the new rate are no underruns
    let c = Counters::default();
    let q = queue(2);
    q.push(&[0.5; 960], 2, 48_000, &c);
    let mut out = vec![0.0f32; 960];
    let short = q.fill(&mut out);
    q.note_fill(short, &c);
    assert!(q.playing.load(Ordering::Relaxed));
    q.push(&[0.5; 882], 2, 44_100, &c);
    let short = q.fill(&mut out);
    assert!(short);
    q.note_fill(short, &c);
    assert_eq!(c.audio_underruns.load(Ordering::Relaxed), 0);
}

/// vstack#73 ask 3: each underrun is logged with how long no sound had been pushed, so a log
/// tells an arrival gap from a slow drain. The callback only notes it; the output thread logs.
#[test]
fn an_underrun_notes_how_long_no_sound_was_pushed() {
    let c = Counters::default();
    let q = queue(2);
    q.push(&[0.5; 960], 2, 48_000, &c);
    let mut out = vec![0.0f32; 960];
    let short = q.fill(&mut out);
    q.note_fill(short, &c);
    assert_eq!(q.take_underrun(), None, "no underrun yet");
    for _ in 0..3 {
        let short = q.fill(&mut out);
        q.note_fill(short, &c);
    }
    // 4 callbacks of 10 ms taken since the push, the last 3 short
    assert_eq!(
        q.take_underrun(),
        Some(Underrun {
            count: 3,
            since_push: Duration::from_millis(40),
        })
    );
    assert_eq!(q.take_underrun(), None, "taken once");
    q.push(&[0.5; 960], 2, 48_000, &c);
    q.fill(&mut out);
    let short = q.fill(&mut out);
    q.note_fill(short, &c);
    assert_eq!(
        q.take_underrun(),
        Some(Underrun {
            count: 1,
            since_push: Duration::from_millis(20),
        }),
        "the gap counts from the last push"
    );
}

#[test]
fn the_underrun_line_names_the_gap_what_the_queue_needs_and_the_device() {
    let u = Underrun {
        count: 2,
        since_push: Duration::from_millis(87),
    };
    assert_eq!(
        underrun_line(u, Duration::from_millis(63), Duration::from_micros(61_500)),
        "audio: 2 underrun(s) since the last such line; at the latest one the device had taken 87 ms since the last push (needed in the queue to play on: 63 ms, device delay 61 ms)"
    );
}

/// vstack#73 review: the gap is measured when the underrun happens, so a close (0 channels)
/// before the output thread looks does not turn it into 0 ms; a cleared queue (a new stream)
/// drops the old stream's count.
#[test]
fn an_underrun_keeps_its_gap_through_a_close_and_a_clear_forgets_it() {
    let c = Counters::default();
    let q = queue(2);
    q.push(&[0.5; 960], 2, 48_000, &c);
    let mut out = vec![0.0f32; 960];
    for _ in 0..3 {
        let short = q.fill(&mut out);
        q.note_fill(short, &c);
    }
    q.channels.store(0, Ordering::Relaxed);
    assert_eq!(
        q.take_underrun().map(|u| u.since_push),
        Some(Duration::from_millis(30))
    );
    q.channels.store(2, Ordering::Relaxed);
    q.fill(&mut out);
    q.note_fill(true, &c);
    assert!(q.take_underrun().is_some());
    q.fill(&mut out);
    q.note_fill(true, &c);
    q.clear();
    assert_eq!(q.take_underrun(), None);
}

#[test]
fn underruns_are_taken_for_a_line_at_most_once_per_period_and_add_up_meanwhile() {
    let c = Counters::default();
    let q = queue(2);
    q.push(&[0.5; 960], 2, 48_000, &c);
    let mut out = vec![0.0f32; 960];
    q.fill(&mut out);
    q.note_fill(false, &c);
    let t = std::time::Instant::now();
    let mut last = None;
    assert_eq!(q.underrun_to_log(&mut last, t), None, "nothing to log");
    assert_eq!(last, None, "no line, no period started");
    q.fill(&mut out);
    q.note_fill(true, &c);
    assert_eq!(q.underrun_to_log(&mut last, t).map(|u| u.count), Some(1));
    assert_eq!(last, Some(t));
    q.note_fill(true, &c);
    let soon = t + UNDERRUN_LOG_EVERY - Duration::from_millis(1);
    assert_eq!(q.underrun_to_log(&mut last, soon), None, "not due yet");
    q.note_fill(true, &c);
    let later = t + UNDERRUN_LOG_EVERY;
    assert_eq!(
        q.underrun_to_log(&mut last, later).map(|u| u.count),
        Some(2),
        "both since the line before"
    );
    assert_eq!(last, Some(later));
}

#[test]
fn an_underrun_line_is_due_at_most_once_per_period() {
    let t = std::time::Instant::now();
    assert!(underrun_log_due(None, t), "the first one at once");
    assert!(!underrun_log_due(
        Some(t),
        t + UNDERRUN_LOG_EVERY - Duration::from_millis(1)
    ));
    assert!(underrun_log_due(Some(t), t + UNDERRUN_LOG_EVERY));
}

#[test]
fn the_logged_floor_is_at_the_streams_own_rate() {
    let c = Counters::default();
    let q = queue(2);
    q.push(&vec![0.0; 9_600], 2, 48_000, &c); // a 100 ms frame
    let mut out = vec![0f32; 960];
    q.fill(&mut out);
    // 100 ms frame + 10 ms callback + 20 ms margin
    assert_eq!(q.floor_duration(48_000, 2), Duration::from_millis(130));
    // a new source rate noted while the 48 kHz stream still plays: still read at 48 kHz
    q.rate.store(44_100, Ordering::Relaxed);
    assert_eq!(q.floor_duration(48_000, 2), Duration::from_millis(130));
    assert_eq!(q.floor_duration(0, 2), Duration::ZERO);
    assert_eq!(q.floor_duration(48_000, 0), Duration::ZERO);
}

/// vstack#77: after the timestamp clock steps back, cpal's non-decreasing `playback` makes a
/// callback read the step as its delay (+3795 s on besiedka). Such a reading is refused; a real
/// one, up to what the device can hold, is taken as it is.
#[test]
fn a_delay_longer_than_the_device_can_hold_is_refused() {
    let ms = Duration::from_millis;
    assert_eq!(plausible_delay(ms(60), 60), Some(ms(60)));
    assert_eq!(plausible_delay(ms(0), 60), Some(ms(0)));
    assert_eq!(
        plausible_delay(ms(1000), 60),
        Some(ms(1000)),
        "1 s is the floor"
    );
    assert_eq!(plausible_delay(ms(1001), 60), None);
    assert_eq!(plausible_delay(Duration::from_secs(3795), 60), None);
    // a long buffer: 8 buffers
    assert_eq!(max_device_delay(250), ms(2000));
    assert_eq!(plausible_delay(ms(2000), 250), Some(ms(2000)));
    assert_eq!(plausible_delay(ms(2001), 250), None);
    assert_eq!(max_device_delay(0), ms(1000));
}

/// vstack#77: a callback's reading is stored when the device can hold it; a refused one leaves
/// the last delay, is kept for the log and asks for a reopen.
#[test]
fn a_refused_delay_is_kept_for_the_log_and_asks_for_a_reopen() {
    let q = Queue::default();
    assert!(q.note_device_delay(Duration::from_millis(60), 60));
    assert_eq!(q.device_delay_us.load(Ordering::Relaxed), 60_000);
    assert!(!q.note_device_delay(Duration::from_secs(3795), 60));
    assert_eq!(
        q.device_delay_us.load(Ordering::Relaxed),
        60_000,
        "not stored"
    );
    assert_eq!(q.refused_delay_us.load(Ordering::Relaxed), 3_795_000_000);
    assert_eq!(
        refused_line(Duration::from_secs(3795), 60),
        "audio: the device's timestamps jumped (a delay of 3795.0 s read, at most 1000 ms possible): reopening the stream"
    );
}

/// vstack#77: the callback's decision: a delay the device can hold is stored and the stream
/// plays on; one it cannot hold marks the stream failed (reopened by the output thread).
#[test]
fn a_refused_delay_marks_the_stream_failed_and_a_real_one_does_not() {
    let q = Queue::default();
    let failed = AtomicBool::new(false);
    take_device_delay(&q, Duration::from_millis(120), 60, &failed);
    assert!(!failed.load(Ordering::Relaxed));
    assert_eq!(q.device_delay_us.load(Ordering::Relaxed), 120_000);
    take_device_delay(&q, Duration::from_secs(3795), 60, &failed);
    assert!(failed.load(Ordering::Relaxed), "reopened");
    assert_eq!(q.device_delay_us.load(Ordering::Relaxed), 120_000);
}

/// vstack#77: a lasting jump reopened every RETRY (each stream refused before STABLE) logs
/// once; a jump after a stream that played past STABLE logs again; no refusal logs nothing.
#[test]
fn a_refused_delay_is_logged_once_until_a_stream_plays_on() {
    let mut logged = false;
    assert_eq!(refused_to_log(0, 60, false, &mut logged), None);
    assert!(!logged);
    let line = refused_to_log(3_795_000_000, 60, false, &mut logged).expect("the first");
    assert!(line.contains("3795.0 s"), "{line}");
    assert!(logged);
    assert_eq!(
        refused_to_log(3_793_000_000, 60, false, &mut logged),
        None,
        "not again"
    );
    // the stream that played past STABLE and was then refused: a new jump, logged
    assert!(refused_to_log(5_000_000, 60, true, &mut logged).is_some());
    assert!(logged);
    // a stream that played on with no refusal clears it too
    assert_eq!(refused_to_log(0, 60, true, &mut logged), None);
    assert!(!logged);
}

/// The cam1 box test of 16.12.2026 replayed (vstack#51): 1024-sample NDI audio frames, each up
/// to `late_ms` late, against a device that takes a whole `latency_ms` per callback. Returns the
/// underruns after the first `settle_ms` and the silent callbacks before the first sound.
fn replay(latency_ms: u64, late_ms: u64, settle_ms: u64) -> (u64, u64) {
    let c = Counters::default();
    let q = queue(2);
    let t0 = std::time::Instant::now();
    let frame = vec![0.5f32; 2_048];
    let mut out = vec![0f32; buffer_frames(48_000, latency_ms as u32) as usize * 2];
    q.expect_chunk(out.len()); // as `open_stream`
    let (mut pushed, mut next_callback_us) = (0u64, 0u64);
    let (mut settled, mut silent, mut heard) = (0, 0, false);
    // a fixed spread of lateness (LCG), never reordering frames
    let (mut seed, mut arrival_us) = (7u64, 0u64);
    for us in (0..120_000_000u64).step_by(250) {
        if us >= arrival_us {
            q.push(&frame, 2, 48_000, &c);
            pushed += 1;
            seed = (seed * 1_103_515_245 + 12_345) % (1 << 31);
            let late = (seed >> 8) % (late_ms * 1_000 + 1);
            arrival_us = (pushed * 1_024 * 1_000_000 / 48_000 + late).max(us);
        }
        if us >= next_callback_us {
            next_callback_us += latency_ms * 1_000;
            q.play(&mut out, t0 + Duration::from_micros(us), &c);
            heard |= out[0] != 0.0;
            silent += u64::from(!heard);
        }
        if us == settle_ms * 1_000 {
            settled = c.audio_underruns.load(Ordering::Relaxed);
        }
    }
    (c.audio_underruns.load(Ordering::Relaxed) - settled, silent)
}

#[test]
fn jittered_frames_never_underrun_at_any_latency() {
    for latency_ms in [20, 30, 40, 50, 60] {
        let (underruns, silent) = replay(latency_ms, 18, 0);
        assert_eq!(underruns, 0, "latency_ms {latency_ms}");
        assert!(
            silent * latency_ms <= 200,
            "latency_ms {latency_ms}: the sound starts within 200 ms, not {silent} callbacks"
        );
    }
}

#[test]
fn the_sound_starts_only_with_a_callback_a_frame_and_the_margin_queued() {
    let c = Counters::default();
    let q = queue(2);
    let t = std::time::Instant::now();
    let ten_ms = vec![0.5f32; 960];
    let mut out = vec![9f32; 1_920]; // a 20 ms callback
                                     // 20 ms callback + 10 ms frame + 20 ms margin = 50 ms
    for _ in 0..4 {
        q.push(&ten_ms, 2, 48_000, &c);
    }
    q.play(&mut out, t, &c);
    assert!(out.iter().all(|s| *s == 0.0), "silence at 40 ms");
    assert_eq!(q.queued(), Duration::from_millis(40), "nothing taken");
    q.push(&ten_ms, 2, 48_000, &c);
    q.play(&mut out, t, &c);
    assert!(out.iter().all(|s| *s == 0.5), "plays at 50 ms");
    assert_eq!(q.queued(), Duration::from_millis(30));
    assert_eq!(c.audio_underruns.load(Ordering::Relaxed), 0);
}

#[test]
fn after_an_underrun_the_queue_fills_again_before_it_plays() {
    let c = Counters::default();
    let q = queue(2);
    let t = std::time::Instant::now();
    let ten_ms = vec![0.5f32; 960];
    let mut out = vec![0f32; 1_920];
    for _ in 0..5 {
        q.push(&ten_ms, 2, 48_000, &c);
    }
    for _ in 0..3 {
        q.play(&mut out, t, &c); // 20 + 20 + the last 10 ms: short
    }
    assert_eq!(c.audio_underruns.load(Ordering::Relaxed), 1);
    assert_eq!(out[959], 0.5, "what was left still plays");
    assert_eq!(out[960], 0.0);
    // filling again: silent, and no further underrun counted
    q.push(&ten_ms, 2, 48_000, &c);
    q.push(&ten_ms, 2, 48_000, &c);
    for _ in 0..3 {
        q.play(&mut out, t, &c);
        assert!(out.iter().all(|s| *s == 0.0));
    }
    assert_eq!(q.queued(), Duration::from_millis(20));
    assert_eq!(c.audio_underruns.load(Ordering::Relaxed), 1);
    // a 60 ms gap seen twice + the margin: plays again at 80 ms
    for _ in 0..5 {
        q.push(&ten_ms, 2, 48_000, &c);
    }
    q.play(&mut out, t, &c);
    assert!(out.iter().all(|s| *s == 0.0), "70 ms is not enough");
    q.push(&ten_ms, 2, 48_000, &c);
    q.play(&mut out, t, &c);
    assert!(out.iter().all(|s| *s == 0.5));
}

#[test]
fn outages_never_hold_the_next_start_back() {
    // one 5 s outage must not leave the sound (and with lip_sync the picture) later for good
    let c = Counters::default();
    let q = queue(2);
    let t = std::time::Instant::now();
    let ten_ms = vec![0.5f32; 960];
    let mut out = vec![0f32; 1_920];
    let mut restart = || {
        for _ in 0..250 {
            q.play(&mut out, t, &c);
        }
        let mut frames = 0;
        while out[0] == 0.0 {
            assert!(frames < 100, "never plays again");
            q.push(&ten_ms, 2, 48_000, &c);
            frames += 1;
            q.play(&mut out, t, &c);
        }
        frames
    };
    assert_eq!(restart(), 5, "the first start: 20 + 10 + 20 ms");
    assert_eq!(restart(), 5, "a one-off outage adds nothing");
    assert_eq!(restart(), 5, "nor does a repeated one");
}

#[test]
fn the_audio_delay_counts_the_callback_written_and_falls_as_it_plays() {
    let c = Counters::default();
    let q = queue(2);
    let t = std::time::Instant::now();
    for _ in 0..5 {
        q.push(&[0.5; 960], 2, 48_000, &c);
    }
    let mut out = vec![0f32; 1_920];
    q.device_delay_us.store(20_000, Ordering::Relaxed);
    q.play(&mut out, t, &c);
    // 30 ms queued + 20 ms in the device before the callback + its own 20 ms
    assert_eq!(audio_delay_us(&q, t), 70_000);
    assert_eq!(audio_delay_us(&q, t + Duration::from_millis(15)), 55_000);
    // a push at the moment the next callback is due reads the same total less the time played
    assert_eq!(
        audio_delay_us(&q, t + Duration::from_secs(1)),
        30_000,
        "never below the queue itself"
    );
}

#[test]
fn the_sound_starts_at_its_level_and_drops_what_came_above_it() {
    // checked once per callback, the queue can be almost a callback past the level: the oldest
    // goes, so the delay does not depend on the callback's phase
    let c = Counters::default();
    let q = queue(2);
    let t = std::time::Instant::now();
    for i in 1..=8 {
        q.push(&[i as f32; 960], 2, 48_000, &c); // 10 ms each, 80 ms
    }
    let mut out = vec![0f32; 1_920]; // level 20 + 10 + 20 = 50 ms
    q.play(&mut out, t, &c);
    assert_eq!((out[0], out[1_919]), (4.0, 5.0), "the oldest 30 ms went");
    assert_eq!(q.queued(), Duration::from_millis(30));
}

#[test]
fn the_start_level_takes_the_callback_the_frame_the_gap_and_the_margin() {
    let c = Counters::default();
    let q = queue(2);
    let mut out = vec![0f32; 1_920]; // 20 ms
                                     // callbacks before the first push are the wait for the source, not a gap
    for _ in 0..4 {
        q.play(&mut out, std::time::Instant::now(), &c);
    }
    q.push(&[0.5; 960], 2, 48_000, &c);
    let ms = |q: &Queue, chunk| q.start_samples(chunk, 48_000, 2) / 96;
    assert_eq!(ms(&q, 1_920), 50);
    // the callbacks while filling count into the floor
    assert_eq!(q.floor_duration(48_000, 2), Duration::from_millis(50));
    // a new source forgets the old one's frame
    q.forget_sizes();
    assert_eq!(ms(&q, 1_920), 40);
    // a 2 s frame: never more than the queue can hold
    q.push(&vec![0.5; 192_000], 2, 48_000, &c);
    assert_eq!(ms(&q, 1_920), 1_000);
}

#[test]
fn the_bound_leaves_room_for_the_longest_callback() {
    let q = queue(2);
    assert_eq!(q.bound(48_000, 2), 96_000);
    q.expect_chunk(96_000); // latency_ms 1000
    assert_eq!(q.bound(48_000, 2), 2 * 96_000 + 9_600);
    q.reserve_for(48_000, 2);
    assert!(q.lock().capacity() >= 2 * 96_000 + 2 * 9_600);
}

#[test]
fn jittered_frames_never_underrun_at_the_shortest_and_longest_latency() {
    for latency_ms in [5, 10, 500, 1_000] {
        let (underruns, silent) = replay(latency_ms, 12, 0);
        assert_eq!(underruns, 0, "latency_ms {latency_ms}");
        assert!(silent <= 3 + 100 / latency_ms, "{latency_ms}: {silent}");
    }
}

#[test]
fn sound_left_while_filling_plays_once_the_source_pauses() {
    // a piece too short to start on is neither thrown away nor kept until the next one comes
    let c = Counters::default();
    let q = queue(2);
    let t = std::time::Instant::now();
    let mut out = vec![0f32; 1_920];
    for _ in 0..3 {
        q.push(&[0.5; 960], 2, 48_000, &c); // 30 ms, the level is 50
    }
    for _ in 0..11 {
        q.play(&mut out, t, &c); // 220 ms without a push
        assert!(out.iter().all(|s| *s == 0.0));
    }
    q.play(&mut out, t, &c);
    assert!(out.iter().all(|s| *s == 0.5));
    q.play(&mut out, t, &c);
    assert_eq!((out[959], out[960]), (0.5, 0.0), "the last 10 ms");
    assert_eq!(q.queued(), Duration::ZERO);
}

#[test]
fn only_a_burst_gap_up_to_the_cap_raises_the_start() {
    for (gap_ms, level_ms) in [(200, 220), (220, 50)] {
        let c = Counters::default();
        let q = queue(2);
        let mut out = vec![0f32; 1_920];
        q.push(&[0.5; 960], 2, 48_000, &c);
        for _ in 0..2 {
            for _ in 0..gap_ms / 20 {
                q.fill(&mut out);
            }
            q.push(&[0.5; 960], 2, 48_000, &c);
        }
        assert_eq!(q.start_samples(1_920, 48_000, 2) / 96, level_ms, "{gap_ms}");
    }
}

/// `on_ms` of sound every `period_ms` for 60 s, pushed as 10 ms frames: as it plays (`burst`
/// false) or all at once (`burst`, then a sound as long as the period). The share (%) played.
fn share_played(on_ms: u64, period_ms: u64, burst: bool) -> u64 {
    let c = Counters::default();
    let q = queue(2);
    let t0 = std::time::Instant::now();
    let mut out = vec![0f32; 1_920]; // 20 ms
    let (mut sent, mut played) = (0u64, 0u64);
    for ms in (0..60_000u64).step_by(10) {
        let at = ms % period_ms;
        let frames = match burst {
            true if at == 0 => on_ms / 10,
            false if at < on_ms => 1,
            _ => 0,
        };
        for _ in 0..frames {
            q.push(&[0.5; 960], 2, 48_000, &c);
            sent += 960;
        }
        if ms % 20 == 0 {
            q.play(&mut out, t0 + Duration::from_millis(ms), &c);
            played += out.iter().filter(|s| **s != 0.0).count() as u64;
        }
    }
    played * 100 / sent
}

#[test]
fn short_sounds_with_pauses_and_long_bursts_still_play() {
    // a gated talk source, and a source whose bursts are further apart than START_GAP_MAX
    for (on, period, burst) in [
        (100, 400, false),
        (150, 500, false),
        (200, 600, false),
        (260, 260, true),
        (320, 320, true),
        (500, 500, true),
    ] {
        let share = share_played(on, period, burst);
        assert!(share >= 97, "{on}/{period} ms, burst {burst}: {share} %");
    }
}

#[test]
fn the_bound_keeps_the_devices_callback_through_a_clear() {
    let q = queue(2);
    q.expect_chunk(96_000);
    q.clear();
    assert_eq!(q.bound(48_000, 2), 2 * 96_000 + 9_600);
    q.expect_chunk(960); // reopened at a shorter latency
    assert_eq!(q.bound(48_000, 2), 96_000);
}

#[test]
fn the_start_drops_its_excess_at_a_callback_past_the_gap_cap_too() {
    // latency_ms 300: every gap between pushes is one callback, longer than START_GAP_MAX
    let c = Counters::default();
    let q = queue(2);
    let t = std::time::Instant::now();
    let mut out = vec![0f32; 28_800];
    q.expect_chunk(out.len());
    q.push(&[0.5; 960], 2, 48_000, &c);
    for _ in 0..2 {
        q.play(&mut out, t, &c);
        q.push(&[0.5; 960], 2, 48_000, &c);
    }
    for _ in 0..50 {
        q.push(&[0.5; 960], 2, 48_000, &c); // 530 ms queued, the level is 330
    }
    q.play(&mut out, t, &c);
    assert!(out.iter().all(|s| *s == 0.5));
    assert_eq!(q.queued(), Duration::from_millis(30));
}

#[test]
fn the_least_a_callback_left_is_kept_until_taken() {
    let q = Queue::default();
    let c = Counters::default();
    q.channels.store(1, Ordering::Relaxed);
    q.push(&vec![0.1; 4_800], 1, 48_000, &c); // 100 ms
    q.playing.store(true, Ordering::Relaxed);
    assert_eq!(q.take_low(), None, "nothing played yet");
    let mut out = vec![0f32; 960]; // 20 ms
    let now = std::time::Instant::now();
    q.play(&mut out, now, &c);
    q.play(&mut out, now, &c);
    q.push(&vec![0.1; 4_800], 1, 48_000, &c);
    q.play(&mut out, now, &c);
    assert_eq!(q.take_low(), Some(Duration::from_millis(60)));
    assert_eq!(q.take_low(), None);
}
