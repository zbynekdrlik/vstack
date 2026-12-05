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
fn the_newest_frame_wins_and_a_replaced_one_is_reported() {
    let s = Shared::default();
    let t = Instant::now();
    assert!(!s.offer(frame(1), t));
    assert!(s.offer(frame(2), t), "frame 1 was never shown");
    let (got, at) = s.take(Duration::ZERO).unwrap();
    assert_eq!((got.data[0], at), (2, t));
    assert!(s.take(Duration::from_millis(1)).is_none());
    assert!(!s.offer(frame(3), t), "the slot was empty again");
}

#[test]
fn take_wakes_when_a_frame_is_offered() {
    let s = Arc::new(Shared::default());
    let s2 = s.clone();
    let offer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        s2.offer(frame(9), Instant::now());
    });
    let got = s.take(Duration::from_secs(5)).expect("woken by the offer");
    assert_eq!(got.0.data[0], 9);
    offer.join().unwrap();
}

#[test]
fn the_video_delay_starts_at_the_first_frame_then_smooths() {
    let s = Shared::default();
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
