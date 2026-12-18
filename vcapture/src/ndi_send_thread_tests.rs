use super::*;
use std::sync::mpsc;
use std::time::Instant;

/// Joins the send thread, failing (never hanging) if it does not stop within 2 s.
fn join_within(h: std::thread::JoinHandle<()>) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !h.is_finished() {
        assert!(Instant::now() < deadline, "the send thread did not stop");
        std::thread::sleep(Duration::from_millis(2));
    }
    h.join().unwrap();
}

/// A frame's bytes: `n` repeated.
fn frame(n: u8) -> Vec<u8> {
    vec![n; 64]
}

/// vstack#97 item 5 (PP 18.12.2026 18:07:01): cam6's NDI send blocked 37+62 ms behind a late
/// receiver, the capture thread waited in it, and the 4-buffer V4L2 queue ran dry. With the send on
/// its own thread a stuck send must not hold up a single hand-off: the capture thread goes on, the
/// frames that pile up behind the stuck one are NDI-only losses, and the newest goes out next.
#[test]
fn a_stuck_send_never_holds_up_the_capture_thread() {
    let (tx, rx) = channel::<u32>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let (sent_tx, sent_rx) = mpsc::channel::<(u8, i64)>();
    let worker = spawn(
        rx,
        || {},
        (),
        move |_, buf, _info, tc| {
            if buf[0] == 1 {
                // the receiver is late: the first frame's send blocks until released
                release_rx.recv().unwrap();
            }
            sent_tx.send((buf[0], tc)).unwrap();
        },
        |_| {},
    )
    .unwrap();
    assert!(!tx.offer(&frame(1), 0, vec![10]));
    // let the send thread take frame 1 and block in its send
    std::thread::sleep(Duration::from_millis(50));
    let started = Instant::now();
    for n in 2..=5u8 {
        tx.offer(&frame(n), 0, vec![i64::from(n) * 10]);
    }
    let took = started.elapsed();
    assert!(
        took < Duration::from_millis(40),
        "four hand-offs behind a stuck send took {took:?}: the capture thread waited"
    );
    assert_eq!(
        tx.take_dropped(),
        3,
        "frames 2, 3 and 4 were replaced while waiting"
    );
    release_tx.send(()).unwrap();
    assert_eq!(
        sent_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        (1, 10)
    );
    assert_eq!(
        sent_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        (5, 50),
        "the newest frame goes out next"
    );
    drop(tx);
    join_within(worker);
    assert!(sent_rx.try_recv().is_err(), "nothing else was sent");
}

/// A send that keeps up loses nothing: every frame goes out once per timecode (the starvation
/// repeats first, then its own), in order, with its own bytes.
#[test]
fn every_frame_and_repeat_goes_out_when_the_send_keeps_up() {
    let (tx, rx) = channel::<u32>();
    let (sent_tx, sent_rx) = mpsc::channel::<(u8, u32, i64)>();
    let worker = spawn(
        rx,
        || {},
        (),
        move |_, buf, info, tc| {
            assert!(buf.iter().all(|b| *b == buf[0]), "a frame's own bytes");
            sent_tx.send((buf[0], *info, tc)).unwrap();
        },
        |_| {},
    )
    .unwrap();
    for n in 1..=20u8 {
        let tcs: Vec<i64> = if n % 5 == 0 {
            vec![
                i64::from(n) * 10 - 2,
                i64::from(n) * 10 - 1,
                i64::from(n) * 10,
            ]
        } else {
            vec![i64::from(n) * 10]
        };
        tx.offer(&frame(n), u32::from(n) + 100, tcs.clone());
        // the send keeps up: the next frame comes after this one went out
        for _ in &tcs {
            let got = sent_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!((got.0, got.1), (n, u32::from(n) + 100));
        }
    }
    drop(tx);
    join_within(worker);
}

#[test]
fn the_order_and_the_bytes_survive_the_hand_off() {
    let (tx, rx) = channel::<u32>();
    let (sent_tx, sent_rx) = mpsc::channel::<(Vec<u8>, u32, i64)>();
    let worker = spawn(
        rx,
        || {},
        (),
        move |_, buf, info, tc| sent_tx.send((buf.to_vec(), *info, tc)).unwrap(),
        |_| {},
    )
    .unwrap();
    let mut got = Vec::new();
    for n in 1..=6u8 {
        let data: Vec<u8> = (0..100u8).map(|k| k.wrapping_mul(n)).collect();
        tx.offer(&data, u32::from(n), vec![i64::from(n), i64::from(n) + 1000]);
        for _ in 0..2 {
            got.push(sent_rx.recv_timeout(Duration::from_secs(2)).unwrap());
        }
        let want_bytes: Vec<u8> = (0..100u8).map(|k| k.wrapping_mul(n)).collect();
        assert_eq!(
            got[got.len() - 2],
            (want_bytes.clone(), u32::from(n), i64::from(n))
        );
        assert_eq!(
            got[got.len() - 1],
            (want_bytes, u32::from(n), i64::from(n) + 1000)
        );
    }
    assert_eq!(tx.take_dropped(), 0);
    drop(tx);
    join_within(worker);
}

#[test]
fn a_replaced_frame_counts_each_of_its_timecodes_and_the_count_resets() {
    let (tx, rx) = channel::<()>();
    assert!(!tx.offer(&frame(1), (), vec![1, 2, 3]));
    assert!(
        tx.offer(&frame(2), (), vec![4]),
        "frame 1 was still waiting"
    );
    assert_eq!(tx.take_dropped(), 3);
    assert_eq!(tx.take_dropped(), 0, "per window");
    match rx.next(Duration::ZERO) {
        Next::Job(j) => {
            assert_eq!(j.buf, frame(2));
            assert_eq!(j.timecodes, vec![4]);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn buffers_are_reused_and_the_pool_is_bounded() {
    let (tx, rx) = channel::<()>();
    tx.offer(&vec![7u8; 4096], (), vec![1]);
    let Next::Job(j) = rx.next(Duration::ZERO) else {
        panic!("a job")
    };
    let at = j.buf.as_ptr();
    rx.give_back(j.buf);
    tx.offer(&vec![8u8; 4096], (), vec![2]);
    let Next::Job(j) = rx.next(Duration::ZERO) else {
        panic!("a job")
    };
    assert_eq!(j.buf.as_ptr(), at, "the same allocation, refilled");
    assert_eq!(j.buf, vec![8u8; 4096]);
    for _ in 0..10 {
        rx.give_back(vec![0u8; 16]);
    }
    assert_eq!(lock(&rx.shared).free.len(), POOL_CAP);
    // a replaced frame's buffer goes back to the pool too, up to the cap
    let (tx2, rx2) = channel::<()>();
    tx2.offer(&frame(1), (), vec![1]);
    tx2.offer(&frame(2), (), vec![2]);
    assert_eq!(lock(&rx2.shared).free.len(), 1);
    drop(tx);
}

#[test]
fn nothing_waiting_is_idle_and_a_dropped_handoff_stops() {
    let (tx, rx) = channel::<()>();
    let started = Instant::now();
    assert!(matches!(rx.next(Duration::from_millis(30)), Next::Idle));
    assert!(started.elapsed() >= Duration::from_millis(25), "it waited");
    drop(tx);
    assert!(
        matches!(rx.next(Duration::from_millis(300)), Next::Stop),
        "dropping the handoff stops the receiver"
    );
}

/// `tick` (the NDI re-announce check) runs after each frame and while no frame comes, and the
/// thread ends when the capture loop drops its end.
#[test]
fn tick_runs_after_each_frame_and_the_thread_ends_with_the_handoff() {
    let (tx, rx) = channel::<()>();
    let ticks = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let (sent_tx, sent_rx) = mpsc::channel::<()>();
    let t = Arc::clone(&ticks);
    let worker = spawn(
        rx,
        || {},
        (),
        move |_, _, _, _| sent_tx.send(()).unwrap(),
        move |_| {
            t.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        },
    )
    .unwrap();
    tx.offer(&frame(1), (), vec![1]);
    sent_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while ticks.load(std::sync::atomic::Ordering::SeqCst) == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(ticks.load(std::sync::atomic::Ordering::SeqCst) >= 1);
    let stopped = Instant::now();
    drop(tx);
    join_within(worker);
    assert!(
        stopped.elapsed() < Duration::from_secs(1),
        "the drop wakes the thread"
    );
}

#[test]
fn setup_runs_on_the_send_thread_first() {
    let (tx, rx) = channel::<()>();
    let (name_tx, name_rx) = mpsc::channel::<String>();
    let worker = spawn(
        rx,
        move || {
            name_tx
                .send(std::thread::current().name().unwrap_or("").to_string())
                .unwrap()
        },
        (),
        |_, _, _, _| {},
        |_| {},
    )
    .unwrap();
    assert_eq!(
        name_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        "ndi-send"
    );
    drop(tx);
    join_within(worker);
}
