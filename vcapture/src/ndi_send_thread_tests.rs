use super::*;
use std::sync::mpsc;
use std::time::Instant;

/// Joins the send thread, failing (never hanging) if it does not stop within 2 s.
fn join_ok(h: std::thread::JoinHandle<()>) {
    assert_eq!(
        join_within(h, Duration::from_secs(2)),
        Joined::Done,
        "the send thread stops"
    );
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
    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let (sent_tx, sent_rx) = mpsc::channel::<(u8, i64)>();
    let worker = spawn(
        rx,
        || {},
        (),
        move |_, buf, _info, tc| {
            if buf[0] == 1 {
                // the receiver is late: the first frame's send blocks until released
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
            }
            sent_tx.send((buf[0], tc)).unwrap();
        },
        |_| true,
    )
    .unwrap();
    assert!(!tx.offer(&frame(1), 0, vec![10]));
    // the send thread took frame 1 and blocks in its send
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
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
        tx.take_window(),
        NdiWindow {
            sent: 0,
            dropped: 3
        },
        "frames 2, 3 and 4 were replaced while waiting; frame 1 is still in its send"
    );
    std::thread::sleep(Duration::from_millis(20));
    let at = Instant::now();
    let busy = tx.busy_for(at).expect("frame 1 is in its send");
    assert!(busy >= at - started, "busy since frame 1 was taken");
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
    let deadline = Instant::now() + Duration::from_secs(2);
    while tx.busy_for(Instant::now()).is_some() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(tx.busy_for(Instant::now()), None, "idle again");
    assert_eq!(
        tx.take_window(),
        NdiWindow {
            sent: 2,
            dropped: 0
        }
    );
    drop(tx);
    join_ok(worker);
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
        |_| true,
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
    join_ok(worker);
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
        |_| true,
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
    let deadline = Instant::now() + Duration::from_secs(2);
    while tx.busy_for(Instant::now()).is_some() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(
        tx.take_window(),
        NdiWindow {
            sent: 12,
            dropped: 0
        },
        "six frames of two timecodes each went out"
    );
    drop(tx);
    join_ok(worker);
}

#[test]
fn a_replaced_frame_counts_each_of_its_timecodes_and_the_count_resets() {
    let (tx, rx) = channel::<()>();
    assert!(!tx.offer(&frame(1), (), vec![1, 2, 3]));
    assert!(
        tx.offer(&frame(2), (), vec![4]),
        "frame 1 was still waiting"
    );
    assert_eq!(tx.take_window().dropped, 3);
    assert_eq!(tx.take_window(), NdiWindow::default(), "per window");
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
    rx.finish(j.buf, 1);
    tx.offer(&vec![8u8; 4096], (), vec![2]);
    let Next::Job(j) = rx.next(Duration::ZERO) else {
        panic!("a job")
    };
    assert_eq!(j.buf.as_ptr(), at, "the same allocation, refilled");
    assert_eq!(j.buf, vec![8u8; 4096]);
    for _ in 0..10 {
        rx.finish(vec![0u8; 16], 0);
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
            true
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
    join_ok(worker);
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
        |_| true,
    )
    .unwrap();
    assert_eq!(
        name_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        "ndi-send"
    );
    drop(tx);
    join_ok(worker);
}

/// A frame still waiting when the capture loop ends is not sent: that send could block the
/// shutdown behind a late receiver.
#[test]
fn a_dropped_handoff_stops_even_with_a_frame_waiting() {
    let (tx, rx) = channel::<()>();
    tx.offer(&frame(1), (), vec![1]);
    drop(tx);
    assert!(matches!(rx.next(Duration::ZERO), Next::Stop));
}

/// The shutdown never waits for a send blocked behind a hung receiver longer than its limit.
#[test]
fn the_join_gives_up_on_a_send_that_never_returns() {
    let (tx, rx) = channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let worker = spawn(
        rx,
        || {},
        (),
        move |_, _, _, _| {
            entered_tx.send(()).unwrap();
            let _ = release_rx.recv();
        },
        |_| true,
    )
    .unwrap();
    tx.offer(&frame(1), (), vec![1]);
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    drop(tx);
    // the hung send returns after 1 s: a join that waited for it fails here instead of hanging
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(1));
        let _ = release_tx.send(());
    });
    let started = Instant::now();
    assert_eq!(
        join_within(worker, Duration::from_millis(100)),
        Joined::StillRunning
    );
    let took = started.elapsed();
    assert!(
        took >= Duration::from_millis(100) && took < Duration::from_millis(900),
        "{took:?}"
    );
}

#[test]
fn a_panicked_send_thread_is_reported() {
    let (tx, rx) = channel::<()>();
    let worker = spawn(rx, || {}, (), |_, _, _, _| panic!("send"), |_| true).unwrap();
    tx.offer(&frame(1), (), vec![1]);
    assert_eq!(
        join_within(worker, Duration::from_secs(2)),
        Joined::Panicked
    );
}

/// The wedge limit: a send idle or busy below 25 s is fine; at 25 s it is wedged.
#[test]
fn a_send_busy_for_the_limit_is_wedged() {
    assert!(!is_wedged(None));
    assert!(!is_wedged(Some(NDI_SEND_WEDGE - Duration::from_millis(1))));
    assert!(is_wedged(Some(NDI_SEND_WEDGE)));
    assert_eq!(NDI_SEND_WEDGE, Duration::from_secs(25));
    let m = wedge_message(Duration::from_millis(25_400));
    assert!(m.contains("25.4 s"), "{m}");
    assert!(m.contains("code 82"), "{m}");
    assert!(m.contains("vstack#97"), "{m}");
}

/// vstack#97 regression (PP cam6 18.12.2026, v1.9.12): `ndi-send` at FIFO 60 on the general
/// cores 0,1 took 54 % CPU for the NDI encode and preempted the JPEG XS encoders and packet
/// thread (SCHED_OTHER there), so cam6/cam7 lost slices at strih-pp. In 1.9.9 that encode ran
/// on the capture core 3. It belongs there (its priority: `ndi_send_takes_fifo_on_the_capture_core`).
#[test]
fn ndi_send_runs_on_the_capture_core() {
    assert_eq!(ndi_send_cores(Some(3)), Some(vec![3]));
}

/// A single-core box has no capture core: the thread stays where it is.
#[test]
fn on_a_single_core_box_ndi_send_stays_where_it_is() {
    assert_eq!(ndi_send_cores(None), None);
}

/// vstack#97, PP cam6 18.12.2026 on 1.9.14: SCHED_OTHER on the capture core got 44 % of the
/// ~53 % the NDI encode needs (the capture and the NDI SDK's `ndis:*` threads share the core),
/// and ~14 % of the NDI frames were dropped (27-66 per 5-s window). SCHED_OTHER on the general
/// cores still dropped 13-29 a window. Live test 2 (core 3, FIFO 45): 1 frame in 10 min and
/// 0 lost JPEG XS slices on all cameras. FIFO 45 stays below the capture and below a
/// PREEMPT_RT kernel's IRQ threads.
#[test]
fn ndi_send_takes_fifo_on_the_capture_core() {
    assert_eq!(ndi_send_fifo(true, false), Some(NDI_SEND_FIFO_PRIORITY));
    assert_eq!(NDI_SEND_FIFO_PRIORITY, 45);
}

/// Not pinned to the capture core (none, or the pin failed), it shares the JPEG XS cores, where
/// FIFO would preempt them.
#[test]
fn off_the_capture_core_ndi_send_takes_no_fifo() {
    assert_eq!(ndi_send_fifo(false, false), None);
    assert_eq!(ndi_send_fifo(false, true), None);
}

/// Review of 506e5d7e: on a PREEMPT_RT kernel the capture core's deferred work runs in threads
/// below 45 (`ktimers/N` and `rcuc/N` at FIFO 1, `ksoftirqd/N`), including the qdisc watchdog
/// the paced egress needs; a ~9-44 ms FIFO 45 encode would hold them off. No RT box was
/// measured, so there it stays SCHED_OTHER.
#[test]
fn on_a_preempt_rt_kernel_ndi_send_takes_no_fifo() {
    assert_eq!(ndi_send_fifo(true, true), None);
}

/// Review of v1.9.43: a change of the library or a re-announce that never returns left NDI dead.
#[test]
fn a_look_after_a_frame_that_never_returns_is_wedged_too() {
    let (tx, rx) = channel::<()>();
    let (looking, looks) = std::sync::mpsc::channel();
    let (go_on, stuck) = std::sync::mpsc::channel::<()>();
    let look = move |_: &mut ()| {
        looking.send(()).unwrap();
        let _ = stuck.recv();
        true
    };
    let h = spawn(rx, || {}, (), |_, _, _, _| {}, look).unwrap();
    looks.recv_timeout(Duration::from_secs(5)).unwrap();
    let later = Instant::now() + NDI_SEND_WEDGE;
    assert!(is_wedged(tx.busy_for(later)));
    drop(go_on);
    // the look ended: it waits for a frame, or looks again and ends at once
    let end = Instant::now() + Duration::from_secs(5);
    while tx.busy_for(Instant::now()).is_some() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(tx.busy_for(Instant::now()), None);
    drop(tx);
    let _ = h.join();
}

/// vstack#173: with the output off the capture thread copies nothing and nothing waits; the counts of
/// what went out before stay.
#[test]
fn without_a_sender_no_frame_is_taken() {
    let (tx, rx) = channel::<()>();
    tx.offer(&frame(1), (), vec![1]);
    let Next::Job(j) = rx.next(Duration::ZERO) else {
        panic!("a job")
    };
    rx.finish(j.buf, 1);
    assert!(!tx.offer(&frame(2), (), vec![2]));
    rx.take_frames(false);
    assert!(
        matches!(rx.next(Duration::ZERO), Next::Idle),
        "the one that waited is not sent"
    );
    for n in 3..6 {
        assert!(!tx.offer(&frame(n), (), vec![3, 4]), "nothing to replace");
    }
    assert!(matches!(rx.next(Duration::ZERO), Next::Idle));
    assert_eq!(lock(&rx.shared).free.capacity(), 0, "no memory is held");
    let window = NdiWindow {
        sent: 1,
        dropped: 0,
    };
    assert_eq!(tx.take_window(), window);
    rx.take_frames(true);
    tx.offer(&frame(7), (), vec![7]);
    let Next::Job(j) = rx.next(Duration::ZERO) else {
        panic!("a job again")
    };
    assert_eq!(j.buf, frame(7));
}

/// vstack#173: the look between two frames says whether there is a sender, and the thread goes on
/// looking without one, so an output that comes back is served.
#[test]
fn the_look_opens_and_closes_the_hand_off() {
    let (tx, rx) = channel::<()>();
    let on = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let (wanted, sent) = (Arc::clone(&on), Arc::new(Mutex::new(Vec::new())));
    let got = Arc::clone(&sent);
    let worker = spawn(
        rx,
        || {},
        (),
        move |_, buf, _, _| got.lock().unwrap().push(buf[0]),
        move |_| wanted.load(std::sync::atomic::Ordering::SeqCst),
    )
    .unwrap();
    let until = |takes: bool| {
        let end = Instant::now() + Duration::from_secs(5);
        while lock(&tx.shared).takes != takes {
            assert!(Instant::now() < end, "the look comes within {IDLE_TICK:?}");
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    on.store(false, std::sync::atomic::Ordering::SeqCst);
    until(false);
    tx.offer(&frame(1), (), vec![1]);
    on.store(true, std::sync::atomic::Ordering::SeqCst);
    until(true);
    tx.offer(&frame(2), (), vec![2]);
    let end = Instant::now() + Duration::from_secs(5);
    while sent.lock().unwrap().is_empty() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(1));
    }
    drop(tx);
    join_ok(worker);
    assert_eq!(*sent.lock().unwrap(), [2]);
}
