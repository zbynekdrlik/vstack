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

fn picture(form: PictureForm, width: u32, height: u32, pixels: &[u8]) -> SentPicture<'_> {
    SentPicture {
        form,
        width,
        height,
        pixels,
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

/// vstack#200: both libraries take these forms, and what they need not convert costs nobody anything.
#[test]
fn a_picture_reaches_the_library_as_it_is() {
    let mut s = fake_sender(30, 1, false);
    take_calls();
    let (uyvy, nv12) = (pattern(16, 3, 1), pattern(12, 53, 7));
    for (form, pixels) in [(PictureForm::Uyvy, &uyvy), (PictureForm::Nv12, &nv12)] {
        s.send_picture(&picture(form, 4, 2, pixels)).unwrap();
    }
    let sent = sent_frames(&take_calls());
    let seen = |s: &Sent| (s.fourcc, s.line_stride, s.timecode, (s.xres, s.yres));
    assert_eq!(
        sent.iter().map(seen).collect::<Vec<_>>(),
        [
            (NDILIBD_FOURCC_UYVY, 8, 17_000_000_123, (4, 2)),
            (NDILIBD_FOURCC_NV12, 4, 17_000_000_123, (4, 2)),
        ]
    );
    assert_eq!((&sent[0].data, &sent[1].data), (&uyvy, &nv12));
    assert_eq!(s.frame_count(), 2);

    *s.instance.exclusive() = ptr::null_mut();
    s.send_picture(&picture(PictureForm::Uyvy, 4, 2, &uyvy))
        .unwrap();
    assert_eq!(take_calls(), [], "there is no sender");
}

/// The library reads what the size says.
#[test]
fn a_picture_of_a_wrong_length_never_reaches_the_library() {
    let mut s = fake_sender(30, 1, false);
    take_calls();
    use PictureForm::{Nv12, Uyvy};
    for (form, width, height, length) in [
        (Uyvy, 4, 2, 15),
        (Uyvy, 4, 2, 17),
        (Uyvy, 0, 2, 0),
        (Uyvy, 4, 0, 0),
        (Uyvy, 3, 2, 12),
        (Nv12, 4, 2, 16),
        (Nv12, 4, 3, 18),
        (Nv12, 4, 3, 12),
    ] {
        let pixels = vec![0; length];
        let refused = s.send_picture(&picture(form, width, height, &pixels));
        let why = refused.unwrap_err().to_string();
        let what = format!("{length} bytes for {width}x{height} in {form:?}");
        assert!(why.ends_with(&what), "{why}");
    }
    assert_eq!(take_calls(), []);
}

#[test]
fn the_bytes_of_a_picture_follow_from_its_form_and_size() {
    use PictureForm::{Nv12, Uyvy};
    assert_eq!(Uyvy.bytes(1920, 1080), Some(1920 * 1080 * 2));
    assert_eq!(Nv12.bytes(1920, 1080), Some(1920 * 1080 * 3 / 2));
    assert_eq!(Uyvy.bytes(2, 1), Some(4));
    assert_eq!(Uyvy.bytes(8192, 4320), Some(8192 * 4320 * 2));
    for (width, height) in [(8194, 2), (2, 4322), (u32::MAX - 1, 2), (2, u32::MAX - 1)] {
        assert_eq!(Uyvy.bytes(width, height), None);
        assert_eq!(Nv12.bytes(width, height), None);
    }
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
