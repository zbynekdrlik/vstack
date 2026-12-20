use super::*;
use rustix::net::{socketpair, AddressFamily, SocketFlags, SocketType};

/// The publisher's end, which would wait if a send forgot to say otherwise, and the reader's, which
/// never waits for a message that was not sent.
fn pair() -> (OwnedFd, OwnedFd) {
    let (a, b) = socketpair(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC,
        None,
    )
    .expect("socketpair");
    rustix::fs::fcntl_setfl(&b, rustix::fs::OFlags::NONBLOCK).expect("non-blocking");
    (a, b)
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
fn the_descriptor_arrives() {
    let (a, b) = pair();
    send_ok(&a, eventfd(7).as_fd()).expect("send");
    assert_eq!(count(&receive(&b).expect("receive")), 7);
}

#[test]
fn a_longer_answer_is_not_read_as_ours() {
    let (a, b) = pair();
    let fd = eventfd(7);
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut fds = SendAncillaryBuffer::new(&mut space);
    let handed = [fd.as_fd()];
    assert!(fds.push(SendAncillaryMessage::ScmRights(&handed)));
    let mut long = encode(OK).to_vec();
    long.push(0);
    sendmsg(&a, &[IoSlice::new(&long)], &mut fds, SEND).expect("send");
    assert!(matches!(
        receive(&b),
        Err(TapError::NotATap("a foreign message"))
    ));
}

#[test]
fn each_wake_up_is_taken_once_and_the_end_comes_after_them() {
    let (a, b) = pair();
    send_wake(&a);
    send_wake(&a);
    drop(a);
    take_wake(&b).expect("the first");
    take_wake(&b).expect("the second");
    assert!(matches!(take_wake(&b), Err(TapError::Closed)));
}

/// A wake-up another call took is no end.
#[test]
fn no_waiting_wake_up_is_no_error() {
    let (_a, b) = pair();
    take_wake(&b).expect("nothing to take");
}

/// A publisher that closes with a reader's words unread resets the connection.
#[test]
fn a_reset_connection_is_a_gone_publisher() {
    let (a, b) = pair();
    send(&b, b"hello", SEND).expect("send");
    drop(a);
    assert!(matches!(take_wake(&b), Err(TapError::Closed)));
}

#[test]
fn a_connection_full_of_wake_ups_never_holds_the_sender() {
    let (a, b) = pair();
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for _ in 0..10_000 {
            send_wake(&a);
        }
        let _ = done.send(a);
    });
    let _a = finished
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("the sender waits");
    take_wake(&b).expect("they wait for the reader");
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
fn an_ok_without_the_descriptor_is_no_tap() {
    let (a, b) = pair();
    send(&a, &encode(OK), SEND).expect("send");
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
