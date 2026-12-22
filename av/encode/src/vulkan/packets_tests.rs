use super::*;
use pixelforge::{FrameType, PixelForgeError};
use std::sync::Mutex;
use std::task::Waker;

const SOON: Duration = Duration::from_secs(20);

type Written = pixelforge::error::Result<EncodedPacket>;

fn written(frame_type: FrameType, data: &[u8]) -> Written {
    Ok(EncodedPacket {
        data: data.to_vec(),
        frame_type,
        is_recovery_frame: false,
        asks_acknowledgement: false,
        pts: 0,
        dts: 0,
        stats: Default::default(),
    })
}

/// A packet another thread finishes, and who waits for it.
#[derive(Clone, Default)]
struct Later(Arc<Mutex<(Option<Written>, Option<Waker>)>>);

impl Later {
    fn finish(&self, with: Written) {
        let mut state = self.0.lock().expect("the state");
        state.0 = Some(with);
        if let Some(waker) = state.1.take() {
            waker.wake();
        }
    }
}

impl Future for Later {
    type Output = Written;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Written> {
        let mut state = self.0.lock().expect("the state");
        state.1 = Some(cx.waker().clone());
        state.0.take().map_or(Poll::Pending, Poll::Ready)
    }
}

#[test]
fn packets_come_in_order_with_their_number_time_and_kind() {
    let (mut hand, mut queue) = queue();
    let first = std::future::ready(written(FrameType::Idr, b"key"));
    let second = std::future::ready(written(FrameType::P, b"more"));
    assert_eq!(hand.hand(-5, first).expect("hand"), 1);
    assert_eq!(hand.hand(70, second).expect("hand"), 2);
    let mut next = || queue.next_packet(Duration::ZERO).expect("take");
    let packet = |number, grid_ns, key, data: &[u8]| Packet {
        number,
        grid_ns,
        key,
        data: data.to_vec(),
    };
    assert_eq!(next(), Some(packet(1, -5, true, b"key")));
    assert_eq!(next(), Some(packet(2, 70, false, b"more")));
    assert_eq!(next(), None);
    drop(hand);
    let end = queue.next_packet(SOON);
    assert!(matches!(end, Err(EncodeError::Ended)), "{end:?}");
}

#[test]
fn a_packet_that_is_not_ready_is_not_lost() {
    let (mut hand, mut queue) = queue();
    let later = Later::default();
    hand.hand(1, later.clone()).expect("hand");
    let from = Instant::now();
    let within = Duration::from_millis(30);
    assert_eq!(queue.next_packet(within).expect("wait"), None);
    assert!(from.elapsed() >= within, "{:?}", from.elapsed());
    let finisher = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(30));
        later.finish(written(FrameType::P, b"late"));
    });
    let from = Instant::now();
    let packet = queue.next_packet(SOON).expect("wait").expect("a packet");
    assert_eq!((packet.number, packet.data.as_slice()), (1, &b"late"[..]));
    assert!(from.elapsed() < SOON, "it was woken, not timed out");
    finisher.join().expect("the other thread");
}

#[test]
fn a_picture_is_refused_while_too_many_packets_wait() {
    let (mut hand, mut queue) = queue();
    for n in 0..MAX_WAITING {
        hand.check().expect("there is a place");
        let packet = std::future::ready(written(FrameType::P, b"x"));
        hand.hand(n as i64, packet).expect("hand");
    }
    assert!(matches!(hand.check(), Err(EncodeError::PacketsWait)));
    assert_eq!(format!("{queue:?}"), "60 waiting");
    queue.next_packet(SOON).expect("take").expect("a packet");
    hand.check().expect("one was taken");
}

#[test]
fn a_failed_picture_is_an_error_and_the_next_packet_comes() {
    let (mut hand, mut queue) = queue();
    let failed = std::future::ready(Err(PixelForgeError::DeviceLost));
    hand.hand(1, failed).expect("hand");
    let good = std::future::ready(written(FrameType::Idr, b"key"));
    hand.hand(2, good).expect("hand");
    let first = queue.next_packet(SOON);
    assert!(matches!(first, Err(EncodeError::DeviceLost)), "{first:?}");
    let second = queue.next_packet(SOON).expect("take").expect("a packet");
    assert_eq!((second.number, second.key), (2, true));
    assert_eq!(format!("{queue:?}"), "0 waiting");
}

#[test]
fn the_encoder_learns_that_nobody_takes_its_packets() {
    let (mut hand, queue) = queue();
    hand.check().expect("somebody is there");
    drop(queue);
    assert!(matches!(hand.check(), Err(EncodeError::NobodyTakes)));
    let packet = std::future::ready(written(FrameType::P, b"x"));
    let handed = hand.hand(1, packet);
    assert!(matches!(handed, Err(EncodeError::NobodyTakes)));
}

#[test]
fn the_packets_of_an_encoder_end_with_it() {
    let (hand, mut packets) = packets();
    assert_eq!(packets.next_packet(Duration::ZERO).expect("wait"), None);
    drop(hand);
    let end = packets.next_packet(SOON);
    assert!(matches!(end, Err(EncodeError::Ended)), "{end:?}");
}
