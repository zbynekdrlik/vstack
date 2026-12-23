use super::*;
use rustix::net::{socketpair, AddressFamily, SocketFlags, SocketType};

/// The writer's end, which would wait if a send forgot to say otherwise, and the reader's, which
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

/// A descriptor that can be told from others by its count.
fn eventfd(n: u32) -> OwnedFd {
    rustix::event::eventfd(n, rustix::event::EventfdFlags::CLOEXEC).expect("eventfd")
}

fn count(fd: &OwnedFd) -> u64 {
    let mut b = [0; 8];
    rustix::io::read(fd, &mut b).expect("read the eventfd");
    u64::from_ne_bytes(b)
}

fn handout(descriptors: usize, blob: usize) -> Handout {
    Handout {
        descriptors: (0..descriptors).map(|n| eventfd(n as u32 + 1)).collect(),
        blob: (0..blob).map(|n| (n % 251) as u8).collect(),
    }
}

fn no_share<T: std::fmt::Debug>(got: Result<T, ShareError>) -> &'static str {
    match got {
        Err(ShareError::NotAShare(why)) => why,
        other => panic!("{other:?}"),
    }
}

/// Send `message` with `descriptors` beside it.
fn send_raw(conn: &OwnedFd, message: &[u8], descriptors: &[OwnedFd]) {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(4))];
    let mut ancillary = SendAncillaryBuffer::new(&mut space);
    let fds: Vec<_> = descriptors.iter().map(AsFd::as_fd).collect();
    assert!(ancillary.push(SendAncillaryMessage::ScmRights(&fds)));
    sendmsg(conn, &[IoSlice::new(message)], &mut ancillary, SEND).expect("send");
}

#[test]
fn the_descriptors_arrive_in_their_order_with_the_bytes() {
    for (descriptors, blob) in [(0, 0), (3, 48), (MAX_DESCRIPTORS, MAX_BLOB)] {
        let (a, b) = pair();
        let given = handout(descriptors, blob);
        given.check().expect("within the limits");
        send_ok(&a, &eventfd(99), &given).expect("send");
        let got = receive(&b).expect("receive");
        assert_eq!(count(&got.header), 99);
        let counts: Vec<u64> = got.handout.descriptors.iter().map(count).collect();
        assert_eq!(counts, (1..=descriptors as u64).collect::<Vec<_>>());
        assert_eq!(got.handout.blob, given.blob);
    }
}

#[test]
fn more_than_the_limits_is_refused_with_the_number() {
    assert!(matches!(
        handout(0, 1025).check(),
        Err(ShareError::BlobTooLong(1025))
    ));
    assert!(matches!(
        handout(33, 0).check(),
        Err(ShareError::TooManyDescriptors(33))
    ));
}

#[test]
fn a_descriptor_that_got_lost_is_noticed() {
    let (a, b) = pair();
    send_raw(&a, &encode(OK, 2), &[eventfd(1), eventfd(2)]);
    assert_eq!(no_share(receive(&b)), "descriptors are missing");
    send_raw(&a, &encode(OK, 0), &[eventfd(1), eventfd(2)]);
    assert_eq!(no_share(receive(&b)), "descriptors are missing");
    send(&a, &encode(OK, 0), SEND).expect("send");
    assert_eq!(no_share(receive(&b)), "descriptors are missing");
}

#[test]
fn a_longer_answer_is_not_read_as_ours() {
    let (a, b) = pair();
    let mut long = encode(OK, 0).to_vec();
    long.resize(HEAD + MAX_BLOB + 1, 0);
    send_raw(&a, &long, &[eventfd(1)]);
    assert_eq!(no_share(receive(&b)), "a message too long");
}

/// Also from a version whose message is shorter or longer than this one's.
#[test]
fn another_version_is_named() {
    let mut m = encode(OK, 0).to_vec();
    m[8..12].copy_from_slice(&7u32.to_ne_bytes());
    for len in [12, HEAD, 3000] {
        m.resize(len, 0);
        match decode(&m) {
            Err(ShareError::Version { writer, reader }) => {
                assert_eq!((writer, reader), (7, VERSION))
            }
            other => panic!("{len} bytes: {other:?}"),
        }
    }
}

#[test]
fn a_foreign_message_is_no_share() {
    let mut wrong_magic = encode(OK, 0);
    wrong_magic[0] ^= 1;
    for m in [&wrong_magic[..], &[], &encode(OK, 0)[..7]] {
        assert_eq!(no_share(decode(m)), "a foreign message", "{m:?}");
    }
    for len in [8, 11, 12, 15, 16, 19] {
        assert_eq!(no_share(decode(&encode(OK, 0)[..len])), "a cut message");
    }
    assert_eq!(no_share(decode(&encode(2, 0))), "an unknown status");
}

#[test]
fn a_full_writer_says_so() {
    let (a, b) = pair();
    send_full(&a).expect("send");
    assert!(matches!(receive(&b), Err(ShareError::Full)));
}

#[test]
fn a_gone_writer_is_closed_at_once() {
    let (a, b) = pair();
    drop(a);
    assert!(matches!(receive(&b), Err(ShareError::Closed)));

    let (a, b) = pair();
    take_wakes(&b).expect("no waiting wake-up is no error");
    send_wake(&a);
    send_wake(&a);
    take_wakes(&b).expect("two at once");
    assert_eq!(
        recv(&b, &mut [0u8; 1], RecvFlags::DONTWAIT).err(),
        Some(rustix::io::Errno::AGAIN),
        "both are taken"
    );
    send_wake(&a);
    drop(a);
    take_wakes(&b).expect("the wake-up before the end comes first");
    for _ in 0..2 {
        assert!(matches!(take_wakes(&b), Err(ShareError::Closed)));
    }

    // with a reader's words unread the connection is reset
    for answered in [false, true] {
        let (a, b) = pair();
        send(&b, b"hello", SEND).expect("send");
        drop(a);
        if answered {
            assert!(matches!(take_wakes(&b), Err(ShareError::Closed)));
        } else {
            assert!(matches!(receive(&b), Err(ShareError::Closed)));
        }
    }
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
    take_wakes(&b).expect("they wait for the reader");
}
