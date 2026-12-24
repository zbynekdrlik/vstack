//! vstack#155: the port of a sender, with real sockets behind the stand-in SDK.

use super::*;
use rustix::net::{bind, listen, socket, AddressFamily, SocketType};
use std::io::{ErrorKind, Read};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};

/// The sockets of one sender, as the SDK has them: it binds without `SO_REUSEADDR`, and ends its
/// connections in the orderly way.
pub(super) struct SdkSocket {
    first: u16,
    listener: Option<TcpListener>,
    accepted: Vec<TcpStream>,
    /// A receiver that connects as soon as the sender listens.
    waiting: bool,
    early: Option<TcpStream>,
}

/// As the SDK binds: what a connection of before still holds is not to be had.
fn plain(port: u16) -> std::io::Result<TcpListener> {
    let fd = socket(AddressFamily::INET, SocketType::STREAM, None)?;
    bind(&fd, &SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port))?;
    listen(&fd, 8)?;
    Ok(fd.into())
}

impl SdkSocket {
    /// Each test process begins at another port.
    fn new() -> Self {
        Self {
            first: 5961 + (std::process::id() % 900) as u16,
            listener: None,
            accepted: Vec::new(),
            waiting: false,
            early: None,
        }
    }

    pub(super) fn create(&mut self) {
        self.listener = (self.first..).find_map(|port| plain(port).ok());
        if self.waiting {
            self.early = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port())).ok();
        }
    }

    pub(super) fn destroy(&mut self) {
        // the SDK takes connections to the last moment
        if let Some(l) = &self.listener {
            l.set_nonblocking(true).unwrap();
            std::thread::sleep(Duration::from_millis(50));
            self.accepted.extend(l.incoming().map_while(Result::ok));
        }
        for c in self.accepted.drain(..) {
            let _ = c.shutdown(std::net::Shutdown::Both);
            // the other side ends too before it is closed
            std::thread::sleep(Duration::from_millis(20));
        }
        self.listener = None;
    }

    fn port(&self) -> u16 {
        let address = self.listener.as_ref().unwrap().local_addr();
        address.unwrap().port()
    }
}

fn sender() -> NdiSender {
    with_fake(|f| {
        f.create_result = SENDER;
        f.socket = Some(SdkSocket::new());
    });
    let rate = FrameRate {
        numerator: 60,
        denominator: 1,
    };
    NdiSender::with_lib(fake_lib(), "CAM-T (usb)", rate).unwrap()
}

/// The port that the stand-in SDK took.
fn taken() -> u16 {
    with_fake(|f| f.socket.as_ref().unwrap().port())
}

/// A receiver that is connected to the sender. It ends its side when the sender does.
fn receiver() -> std::thread::JoinHandle<std::io::Result<usize>> {
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, taken())).unwrap();
    with_fake(|f| {
        let socket = f.socket.as_mut().unwrap();
        let accepted = socket.listener.as_ref().unwrap().accept().unwrap();
        socket.accepted.push(accepted.0);
    });
    std::thread::spawn(move || stream.read(&mut [0; 1]))
}

#[test]
fn a_sender_that_ends_with_receivers_connected_leaves_its_port_free() {
    let s = sender();
    let port = taken();
    let receivers = [receiver(), receiver()];
    drop(s);
    for r in receivers {
        let end = r.join().unwrap().map_err(|e| e.kind());
        assert_eq!(end, Err(ErrorKind::ConnectionReset));
    }
    plain(port).expect("the port is free at once");
}

/// vstack#157: nobody shuts the connections of a killed program down, the kernel closes them.
#[test]
fn a_program_that_is_killed_leaves_its_senders_port_free() {
    let s = sender();
    let port = taken();
    let receivers = [receiver(), receiver()];
    drop(with_fake(|f| f.socket.take()));
    for r in receivers {
        let end = r.join().unwrap().map_err(|e| e.kind());
        assert_eq!(end, Err(ErrorKind::ConnectionReset));
    }
    plain(port).expect("the port is free at once");
    drop(s);
}

/// vstack#157, measured by vswitcher: after a crash the receivers knock already when the next sender
/// begins to listen. Such a connection is made before the listener has its setting.
#[test]
fn a_receiver_that_was_waiting_for_the_sender_does_not_keep_its_port_either() {
    // another connection of the same program, which ends as it always did
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let other = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    with_fake(|f| {
        f.create_result = SENDER;
        let mut socket = SdkSocket::new();
        socket.waiting = true;
        f.socket = Some(socket);
    });
    let rate = FrameRate {
        numerator: 60,
        denominator: 1,
    };
    let mut s = NdiSender::with_lib(fake_lib(), "CAM-T (usb)", rate).unwrap();
    let port = taken();
    let mut early = with_fake(|f| {
        let socket = f.socket.as_mut().unwrap();
        let accepted = socket.listener.as_ref().unwrap().accept().unwrap();
        socket.accepted.push(accepted.0);
        socket.early.take().unwrap()
    });
    // what a program that sends does all the time
    s.last_reannounce_check -= crate::reannounce::REANNOUNCE_POLL_INTERVAL;
    let same = s.reannounce.announced().clone();
    assert!(!s.maybe_reannounce_with(|| same).unwrap());
    assert_eq!(rustix::net::sockopt::socket_linger(&other), Ok(None));

    drop(with_fake(|f| f.socket.take()));
    let end = early.read(&mut [0; 1]).map_err(|e| e.kind());
    assert_eq!(end, Err(ErrorKind::ConnectionReset));
    plain(port).expect("the port is free at once");
    drop(s);
}

#[test]
fn a_re_announced_sender_can_have_its_port_again() {
    let mut s = sender();
    let port = taken();
    let receiver = receiver();
    s.reannounce_now(sig(&["10.77.9.70"])).unwrap();
    receiver.join().unwrap().expect_err("a reset");
    assert_eq!(taken(), port);
}

#[test]
fn a_sender_says_its_port_until_it_has_none() {
    // others that listen: one of before, one that is no sender's
    let other = plain(5961 + 900 + (std::process::id() % 90) as u16);
    let far = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let mut s = sender();
    assert_eq!(s.port(), Some(taken()));
    drop((other, far));

    with_fake(|f| f.create_result = 0);
    s.reannounce_now(sig(&["10.77.9.70"])).unwrap_err();
    assert_eq!(s.port(), None, "there is no sender");
}

#[test]
fn a_port_that_cannot_be_told_is_not_guessed() {
    let port = 5961 + (std::process::id() % 900) as u16;
    let from = |first: u16| (first..).find_map(|p| plain(p).ok());
    let (_two, told) = send_port::created(|| (from(port), from(port)));
    assert_eq!(told, None);
    let (_none, told) = send_port::created(|| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)));
    assert_eq!(told, None);
}

#[test]
fn connections_that_are_not_the_senders_live_on() {
    let s = sender();
    let receiver = receiver();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let mut ours = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let mut theirs = listener.accept().unwrap().0;
    drop(s);
    receiver.join().unwrap().expect_err("a reset");
    std::io::Write::write_all(&mut theirs, b"x").unwrap();
    assert_eq!(ours.read(&mut [0; 1]).unwrap(), 1);
}

#[test]
fn a_receiver_that_comes_back_at_once_finds_nobody() {
    let s = sender();
    let port = taken();
    let first = receiver();
    let back = std::thread::spawn(move || {
        first.join().unwrap().expect_err("a reset");
        // as the SDK's receivers do, again and again
        let end = Instant::now() + Duration::from_millis(200);
        while Instant::now() < end {
            if let Ok(mut c) = TcpStream::connect((Ipv4Addr::LOCALHOST, port)) {
                let _ = c.read(&mut [0; 1]);
                return true;
            }
        }
        false
    });
    drop(s);
    assert!(!back.join().unwrap(), "it was let in again");
    plain(port).expect("the port is free at once");
}

#[test]
fn it_is_told_how_many_connections_were_ended() {
    let s = sender();
    let receivers = [receiver(), receiver()];
    let port = s.port().unwrap();
    assert_eq!(send_port::reset(port).unwrap(), 2);
    assert_eq!(send_port::reset(port).unwrap(), 0, "none is left");
    for r in receivers {
        r.join().unwrap().expect_err("a reset");
    }
}

#[test]
fn a_sender_that_ends_meanwhile_does_not_hide_the_port_of_a_new_one() {
    let (tell, port) = std::sync::mpsc::channel();
    let (end, ends) = std::sync::mpsc::channel::<()>();
    let other = std::thread::spawn(move || {
        let s = sender();
        tell.send(s.port().unwrap()).unwrap();
        ends.recv().unwrap();
        drop(s);
    });
    let port = port.recv().unwrap();
    let (new, told) = send_port::created(|| {
        end.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        (port..).find_map(|p| plain(p).ok()).unwrap()
    });
    assert_eq!(told, Some(new.local_addr().unwrap().port()));
    other.join().unwrap();
}
