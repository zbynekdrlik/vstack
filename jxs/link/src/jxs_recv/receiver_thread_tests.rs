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
