use super::*;
use rustix::net::{socketpair, AddressFamily, SocketFlags, SocketType};

fn pair() -> (OwnedFd, OwnedFd) {
    socketpair(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC,
        None,
    )
    .expect("socketpair")
}

fn eventfd(n: u32) -> OwnedFd {
    rustix::event::eventfd(n, rustix::event::EventfdFlags::CLOEXEC).expect("eventfd")
}

fn count(fd: &OwnedFd) -> u64 {
    let mut b = [0; 8];
    rustix::io::read(fd, &mut b).expect("read the eventfd");
    u64::from_ne_bytes(b)
}

#[test]
fn the_two_descriptors_arrive_in_their_order() {
    let (a, b) = pair();
    let (frames, event) = (eventfd(7), eventfd(9));
    send_ok(&a, frames.as_fd(), event.as_fd()).expect("send");
    let got = receive(&b).expect("receive");
    assert_eq!(count(&got.frames), 7);
    assert_eq!(count(&got.event), 9);
}

#[test]
fn a_busy_tap_says_so() {
    let (a, b) = pair();
    send_busy(&a).expect("send");
    assert!(matches!(receive(&b), Err(TapError::Busy)));
}

#[test]
fn a_closed_socket_is_a_gone_publisher() {
    let (a, b) = pair();
    drop(a);
    assert!(matches!(receive(&b), Err(TapError::Closed)));
}

#[test]
fn an_ok_without_both_descriptors_is_no_tap() {
    let (a, b) = pair();
    rustix::net::send(&a, &encode(OK), SEND).expect("send");
    assert!(matches!(receive(&b), Err(TapError::NotATap(_))));
}

#[test]
fn another_version_is_named() {
    let mut m = encode(OK);
    m[8..12].copy_from_slice(&7u32.to_ne_bytes());
    match decode(&m) {
        Err(TapError::Version { publisher, reader }) => {
            assert_eq!((publisher, reader), (7, VERSION))
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_foreign_message_is_no_tap() {
    let mut wrong_magic = encode(OK);
    wrong_magic[0] ^= 1;
    for m in [&wrong_magic[..], &encode(OK)[..15], &[], &[0; 17]] {
        assert!(matches!(decode(m), Err(TapError::NotATap(_))), "{m:?}");
    }
    assert!(matches!(decode(&encode(2)), Err(TapError::NotATap(_))));
    assert!(matches!(decode(&encode(BUSY)), Err(TapError::Busy)));
    assert!(decode(&encode(OK)).is_ok());
}
