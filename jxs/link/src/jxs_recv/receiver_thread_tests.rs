//! vstack#97: a held receiver keeps its hold on time whatever its caller does. Live 17.12.2026
//! 14:16:00 on strih-snv: cam5's input lost two whole slices (43 datagrams) with a 27 ms reserve
//! and asked for none of them (`asked_datagrams=0`, `requests_sent=0`). The receiver ran its
//! socket and its hold only inside the caller's poll, so while OBS's input thread was elsewhere
//! (handing a frame on, or off the CPU on a loaded box) the frame went past its deadline before
//! its gap was ever asked for.

use std::net::UdpSocket;
use std::time::{Duration, Instant};

use super::{JxsReceiver, ReceiverConfig};
use crate::jxs_link::{self, resend::ResendRequest, PacketHeader};

fn send_slice(tx: &UdpSocket, tc: u64, index: u8) {
    let mut buf = Vec::new();
    jxs_link::build_slice_datagrams(
        PacketHeader {
            camera_id: 5,
            timecode_100ns: tc,
            slice_index: index,
            slice_count: 3,
            offset: 0,
            slice_len: 0,
        },
        &[7u8; 100],
        &mut buf,
    )
    .unwrap();
    tx.send(&buf).unwrap();
}

/// The caller polls once, then is busy elsewhere for 300 ms (far past the frame's deadline):
/// the gap of the frame that arrives meanwhile is still asked for, from the receiver alone.
#[test]
fn a_gap_is_asked_for_while_the_caller_is_busy_elsewhere() {
    let mut cfg = ReceiverConfig::new("127.0.0.1:0".parse().unwrap());
    cfg.hold_ms = 27;
    let mut rx = JxsReceiver::bind(cfg).unwrap();
    let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
    tx.connect(rx.local_addr().unwrap()).unwrap();
    tx.set_read_timeout(Some(Duration::from_millis(300)))
        .unwrap();
    // a whole frame first (the first frame after the open counts no missing datagrams), taken
    // while the caller still polls, so the receiver knows where to ask
    for i in 0..3 {
        send_slice(&tx, 500, i);
    }
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(50) {
        let _ = rx.poll(Duration::from_millis(5));
    }
    assert!(rx.sender().is_some(), "the sender is known");
    // the caller is away now: frame 1000 misses slice 1
    send_slice(&tx, 1_000, 0);
    send_slice(&tx, 1_000, 2);
    let mut b = [0u8; 2048];
    let n = tx
        .recv(&mut b)
        .expect("the receiver asked for the gap while its caller was away");
    let req = ResendRequest::decode(&b[..n]).unwrap();
    assert_eq!(req.timecode_100ns, 1_000);
    assert_eq!(
        req.wants.iter().map(|w| w.slice_index).collect::<Vec<_>>(),
        [1]
    );
    assert!(req.wants[0].whole, "nothing of slice 1 came");
    assert_eq!(rx.take_hold_stats().counts.asked_slices, 1);
}

/// A receiver with a reserve of `hold_ms` that has taken a whole picture (timecode 500), and its sender.
fn listening(hold_ms: u32) -> (JxsReceiver, UdpSocket) {
    let mut cfg = ReceiverConfig::new("127.0.0.1:0".parse().unwrap());
    cfg.hold_ms = hold_ms;
    let mut rx = JxsReceiver::bind(cfg).unwrap();
    let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
    tx.connect(rx.local_addr().unwrap()).unwrap();
    send_whole(&tx, 500);
    poll_until(&mut rx, 1);
    (rx, tx)
}

fn send_whole(tx: &UdpSocket, tc: u64) {
    for i in 0..3 {
        send_slice(tx, tc, i);
    }
}

/// Polls until so many pictures went through the decoder (these slices are no real codestream, so each is
/// counted as undecodable), and fails after 5 s.
fn poll_until(rx: &mut JxsReceiver, pictures: u64) {
    let start = Instant::now();
    while rx.totals().undecodable_frames < pictures {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{pictures} pictures never came: {:?}",
            rx.totals()
        );
        let _ = rx.poll(Duration::from_millis(5));
    }
}

/// vstack#225: the whole pictures behind one that cannot be completed wait for it, and all of them go on at
/// its deadline. Not one of them is thrown away.
#[test]
fn a_picture_that_cannot_be_completed_costs_none_behind_it() {
    let (mut rx, tx) = listening(400);
    send_slice(&tx, 1_000, 0);
    send_slice(&tx, 1_000, 2);
    for k in 1..=10 {
        std::thread::sleep(Duration::from_millis(10));
        send_whole(&tx, 1_000 + 500 * k);
    }
    poll_until(&mut rx, 12);
    assert_eq!(rx.totals().dropped_unread, 0);
    assert_eq!(rx.totals().lost_slices, 1);
}

/// vstack#225: who asked for a reserve has it also when its own thread was busy elsewhere.
#[test]
fn a_caller_that_is_away_for_less_than_its_reserve_loses_nothing() {
    let (mut rx, tx) = listening(400);
    for k in 1..=10 {
        send_whole(&tx, 500 + 500 * k);
    }
    std::thread::sleep(Duration::from_millis(100));
    poll_until(&mut rx, 11);
    assert_eq!(rx.totals().dropped_unread, 0);
}

/// Waits, without taking a picture, until the receiver has so many datagrams.
fn wait_for_datagrams(rx: &JxsReceiver, datagrams: u64) {
    let start = Instant::now();
    while rx.totals().datagrams < datagrams {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{:?}",
            rx.totals()
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// A caller that is away for longer than that gets three pictures and none of the older ones, whether the
/// stream goes on or has stopped meanwhile.
#[test]
fn a_caller_that_is_away_for_longer_than_its_reserve_gets_no_old_pictures() {
    for more in [0, 1] {
        let (mut rx, tx) = listening(33);
        for k in 1..=10 {
            send_whole(&tx, 500 + 500 * k);
        }
        wait_for_datagrams(&rx, 3 * (1 + 10));
        // longer than the reserve, and than the three slots that every caller has
        std::thread::sleep(Duration::from_millis(150));
        for k in 1..=more {
            send_whole(&tx, 5_500 + 500 * k);
        }
        wait_for_datagrams(&rx, 3 * (1 + 10 + more));
        poll_until(&mut rx, 1 + 3);
        assert!(rx.poll(Duration::from_millis(20)).unwrap().is_none());
        let t = rx.totals();
        let got = (t.undecodable_frames, t.dropped_unread);
        assert_eq!(got, (1 + 3, 7 + more), "{more} more");
    }
}

/// The pictures of a host that is refused are of no use to anybody: no more than three are still decoded.
#[test]
fn a_refused_hosts_held_pictures_are_not_all_decoded() {
    let (mut rx, tx) = listening(800);
    send_slice(&tx, 1_000, 0);
    send_slice(&tx, 1_000, 2);
    for k in 1..=10 {
        send_whole(&tx, 1_000 + 500 * k);
    }
    // they are in the receiver, and far from their deadline
    wait_for_datagrams(&rx, 3 + 2 + 30);
    rx.set_sender(Some("10.0.0.5".parse().unwrap()));
    let t = rx.totals();
    assert_eq!((t.undecodable_frames, t.dropped_unread), (1 + 3, 8));
}
