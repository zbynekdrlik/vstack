//! vstack#139: the sound and the number of receivers of a sender, over the stand-in SDK.

use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

fn sound(channels: u32, planes: &[f32]) -> SentSound<'_> {
    SentSound {
        sample_rate: 48_000,
        channels,
        planes,
        timecode_100ns: 17_000_000_123,
    }
}

#[test]
fn sound_reaches_the_sdk_as_planes_with_the_callers_time() {
    let s = fake_sender(60, 1, false);
    take_calls();
    let planes = [0.5, -0.25, 1.5, 0.0, 0.125, -1.0];
    assert!(s.handle().send_sound(&sound(2, &planes)).unwrap());
    let data: Vec<u8> = planes.iter().flat_map(|v: &f32| v.to_ne_bytes()).collect();
    assert_eq!(
        take_calls(),
        [Call::SendAudio(SentAudio {
            sender: SENDER,
            sample_rate: 48_000,
            channels: 2,
            samples: 3,
            timecode: 17_000_000_123,
            fourcc: NDILIB_FOURCC_AUDIO_FLTP,
            stride: 12,
            metadata_null: true,
            timestamp: 0,
            data,
        })]
    );
}

#[test]
fn the_receiver_gets_the_sent_samples_back() {
    let s = fake_sender(60, 1, false);
    take_calls();
    s.handle()
        .send_sound(&sound(2, &[0.1, 0.2, 0.3, -0.1, -0.2, -0.3]))
        .unwrap();
    let Some(Call::SendAudio(sent)) = take_calls().pop() else {
        panic!("no sound sent");
    };
    with_fake(|f| {
        f.audio = Some(AudioScript {
            sample_rate: sent.sample_rate,
            channels: sent.channels,
            samples: sent.samples,
            fourcc: sent.fourcc,
            stride: sent.stride,
            timecode: sent.timecode,
            timestamp: sent.timestamp,
            data: Some(sent.data),
        })
    });
    let got = fake_receiver(RECEIVER).capture(5).unwrap();
    assert_eq!(
        got,
        Some(Received::Audio(ReceivedAudio {
            sample_rate: 48_000,
            channels: 2,
            samples_per_channel: 3,
            timecode_100ns: 17_000_000_123,
            timestamp_100ns: 0,
            interleaved_f32: vec![0.1, -0.1, 0.2, -0.2, 0.3, -0.3],
        }))
    );
}

#[test]
fn sound_of_an_unreadable_shape_is_an_error_and_is_not_sent() {
    let s = fake_sender(60, 1, false);
    let h = s.handle();
    take_calls();
    let too_long = vec![0.0; MAX_AUDIO_SAMPLES + 1];
    let too_wide = vec![0.0; MAX_AUDIO_CHANNELS + 1];
    let too_much = vec![0.0; MAX_AUDIO_FRAME_SAMPLES + 64];
    for (channels, planes) in [
        (0, &[0.0; 4][..]),
        (2, &[]),
        (2, &[0.0; 3]),
        (1, &too_long),
        (MAX_AUDIO_CHANNELS as u32 + 1, &too_wide),
        (64, &too_much),
    ] {
        let err = h.send_sound(&sound(channels, planes)).unwrap_err();
        assert!(err.to_string().contains("not sendable"), "{err}");
    }
    for sample_rate in [0, u32::MAX] {
        let s = SentSound {
            sample_rate,
            ..sound(1, &[0.0])
        };
        assert!(h.send_sound(&s).is_err(), "{sample_rate} Hz");
    }
    assert_eq!(take_calls(), []);
}

#[test]
fn sound_at_each_limit_is_sent() {
    let s = fake_sender(60, 1, false);
    let h = s.handle();
    for (channels, samples) in [
        (1, MAX_AUDIO_SAMPLES),
        (MAX_AUDIO_CHANNELS, 1),
        (32, MAX_AUDIO_FRAME_SAMPLES / 32),
    ] {
        let planes = vec![0.0; channels * samples];
        assert!(h.send_sound(&sound(channels as u32, &planes)).unwrap());
    }
}

#[test]
fn sound_does_not_wait_for_a_blocking_picture() {
    let mut s = fake_sender(60, 1, false);
    let h = s.handle();
    with_fake(|f| f.send_block = Duration::from_millis(500));
    let picture_done = Arc::new(AtomicBool::new(false));
    let done = Arc::clone(&picture_done);
    let (sending, started) = mpsc::channel();
    let sound_thread = std::thread::spawn(move || {
        started.recv().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        let sent = h.send_sound(&sound(1, &[0.0; 8])).unwrap();
        (sent, h.receivers(), done.load(Ordering::SeqCst))
    });
    sending.send(()).unwrap();
    s.send_frame_data_with_timecode(&[0; 4], 2, 1, fourcc(b"UYVY"), 4, 0)
        .unwrap();
    picture_done.store(true, Ordering::SeqCst);
    // 0 receivers: the other thread has its own stand-in
    assert_eq!(sound_thread.join().unwrap(), (true, 0, false));
}

#[test]
fn sound_during_a_re_announce_is_left_out_without_waiting() {
    let s = fake_sender(60, 1, false);
    let h = s.handle();
    with_fake(|f| f.connections = 3);
    take_calls();
    let announcing = s.instance.exclusive();
    assert!(!h.send_sound(&sound(1, &[0.0])).unwrap());
    assert_eq!(h.receivers(), 0);
    assert_eq!(take_calls(), []);
    drop(announcing);
    assert!(h.send_sound(&sound(1, &[0.0])).unwrap());
    assert_eq!(h.receivers(), 3);
}

#[test]
fn a_re_announce_waits_for_a_call_in_flight_and_the_handle_follows_it() {
    let mut s = fake_sender(60, 1, false);
    let h = s.handle();
    with_fake(|f| f.create_result = NEW_SENDER);
    let ended = Arc::new(AtomicBool::new(false));
    let (locked, wait) = mpsc::channel();
    let (instance, flag) = (Arc::clone(&s.instance), Arc::clone(&ended));
    let in_flight = std::thread::spawn(move || {
        let _call = instance.shared();
        locked.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        flag.store(true, Ordering::SeqCst);
    });
    wait.recv().unwrap();
    s.reannounce_now(sig(&["10.77.9.70"])).unwrap();
    assert!(ended.load(Ordering::SeqCst), "destroyed under a call");
    in_flight.join().unwrap();
    take_calls();
    h.receivers();
    assert_eq!(
        take_calls(),
        [Call::SendConnections {
            sender: NEW_SENDER,
            timeout_ms: 0,
        }]
    );
}

#[test]
fn the_receivers_are_the_sdks_count_asked_without_waiting() {
    let s = fake_sender(60, 1, false);
    let h = s.handle();
    take_calls();
    for (connections, expected) in [(0, 0), (2, 2), (-1, 0)] {
        with_fake(|f| f.connections = connections);
        assert_eq!(h.receivers(), expected);
        assert_eq!(
            take_calls(),
            [Call::SendConnections {
                sender: SENDER,
                timeout_ms: 0,
            }]
        );
    }
}

#[test]
fn a_handle_that_outlives_its_sender_sends_nothing() {
    let s = fake_sender(60, 1, false);
    let h = s.handle().clone();
    with_fake(|f| f.connections = 1);
    take_calls();
    drop(s);
    assert_eq!(take_calls(), [Call::SendDestroy(SENDER)], "the source ends");
    assert!(!h.send_sound(&sound(1, &[0.0])).unwrap());
    assert_eq!(h.receivers(), 0);
    assert_eq!(take_calls(), []);
    drop(h);
    assert_eq!(take_calls(), [Call::LibDestroy]);
}

/// vstack#154: a sender that goes on from another library.
#[test]
fn another_library_takes_the_source_over_once_the_old_one_let_go() {
    let mut s = fake_sender(60, 1, false);
    s.set_external_pacing(true);
    let old = s.handle();
    with_fake(|f| (f.create_result, f.connections) = (NEW_SENDER, 1));
    s.reannounce.mark_down();
    take_calls();
    s.change_lib(fake_lib()).unwrap();
    assert_eq!(take_calls(), [Call::SendDestroy(SENDER), create_call()]);
    assert_eq!(*s.instance.shared() as usize, NEW_SENDER);
    assert!(s.external_pacing);
    assert_eq!(s.handle().receivers(), 1);
    // announced on the network as it is now: the next look has nothing to do again
    let now = current_network_signature();
    assert_eq!(s.reannounce.announced(), &now);
    assert!(!s.reannounce.should_reannounce(&now));
    assert_eq!(old.receivers(), 0, "its sender ended");
}

#[test]
fn a_library_that_makes_no_sender_leaves_the_source_with_the_old_one() {
    unsafe extern "C" fn none(_: *const NDIlib_send_create_t) -> *mut c_void {
        ptr::null_mut()
    }
    let mut broken = fake_lib();
    broken.send_create = none;
    let mut s = fake_sender(60, 1, false);
    let handle = s.handle();
    with_fake(|f| (f.create_result, f.connections) = (NEW_SENDER, 1));
    take_calls();
    s.change_lib(broken).unwrap_err();
    assert_eq!(
        take_calls(),
        [Call::SendDestroy(SENDER), create_call(), Call::LibDestroy]
    );
    assert_eq!(handle.receivers(), 1, "the old library sends again");
    assert!(!s.reannounce.saw_down());
}

#[test]
fn a_source_that_neither_library_makes_is_made_at_the_next_look() {
    let mut s = fake_sender(60, 1, false);
    with_fake(|f| f.create_result = 0);
    // the camera's status keeps this text: it says what stays true once the source is there again
    let why = s.change_lib(fake_lib()).unwrap_err().to_string();
    assert_eq!(why, "it made no NDI sender");
    assert!(s.instance.shared().is_null());
    with_fake(|f| f.create_result = NEW_SENDER);
    overdue(&mut s);
    // on the same network as before
    assert!(s.maybe_reannounce_with(|| sig(&["10.77.9.62"])).unwrap());
    assert_eq!(*s.instance.shared() as usize, NEW_SENDER);
}

/// Without nstack's file on the machine nothing ends.
#[test]
fn a_library_that_is_not_there_does_not_end_the_source() {
    let mut s = fake_sender(60, 1, false);
    take_calls();
    s.change_library(NdiLibrary::Nstack).unwrap_err();
    assert_eq!(take_calls(), []);
}
