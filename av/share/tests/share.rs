//! A share end to end without a card: a real writer, real readers, some of them other processes.
#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader, Read};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use card_share::{
    Event, Handout, PictureInfo, PixelFormat, Reconnecting, ShareError, ShareName, ShareReader,
    ShareSpec, ShareWriter, MAX_READERS,
};
use rustix::process::Signal;

const SOON: Duration = Duration::from_secs(5);
const SPEC: ShareSpec = ShareSpec {
    width: 1280,
    height: 720,
    format: PixelFormat::Yuv422,
    slots: 3,
};

/// A base directory of its own per test, removed at the end.
struct Base(tempfile::TempDir);

impl Base {
    fn new() -> Self {
        Self(tempfile::tempdir().expect("test directory"))
    }

    fn name(&self) -> ShareName {
        ShareName::under(self.0.path(), "vswitcher/crew").expect("a name")
    }

    fn writer(&self) -> ShareWriter {
        ShareWriter::bind(&self.name(), &SPEC, Handout::default(), None).expect("bind")
    }
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + SOON;
    while !done() {
        assert!(Instant::now() < end, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Offer picture `n`, whose timeline value is `n`.
fn put(w: &mut ShareWriter, n: u64) {
    let slot = w.begin();
    let info = PictureInfo {
        grid_ns: n as i64 * 40_000_000,
        timeline_value: n,
    };
    assert_eq!(w.commit(slot, info).expect("commit"), n);
}

/// `card-share-read` in a process of its own, killed at the end also when the test fails.
struct Process {
    child: Child,
    out: BufReader<ChildStdout>,
}

impl Process {
    fn start(base: &Base) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_card-share-read"))
            .args(["vswitcher/crew", "--base"])
            .arg(base.0.path())
            // far more than a test takes: a writer that never closes must not hang it
            .args(["--seconds", "20"])
            .stdout(Stdio::piped())
            .spawn()
            .expect("start card-share-read");
        let mut out = BufReader::new(child.stdout.take().expect("its output"));
        let mut line = String::new();
        out.read_line(&mut line).expect("read its output");
        assert_eq!(line, "connected 1280x720 Yuv422 slots=3\n");
        Self { child, out }
    }

    fn signal(&self, s: Signal) {
        let pid = rustix::process::Pid::from_child(&self.child);
        rustix::process::kill_process(pid, s).expect("signal the reader");
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn a_reader_gets_the_description_the_handout_and_the_pictures() {
    let base = Base::new();
    let file = |text: &str| {
        let path = base.0.path().join(text);
        std::fs::write(&path, text).expect("write");
        OwnedFd::from(std::fs::File::open(path).expect("open"))
    };
    let handout = Handout {
        descriptors: vec![file("memory"), file("semaphore")],
        blob: b"the device".to_vec(),
    };
    let mut w = ShareWriter::bind(&base.name(), &SPEC, handout, None).expect("bind");
    let mut r = ShareReader::connect(&base.name()).expect("connect");
    assert_eq!(r.spec(), &SPEC);
    assert_eq!(r.blob(), b"the device");
    let texts: Vec<String> = r
        .take_descriptors()
        .into_iter()
        .map(|fd| {
            let mut text = String::new();
            let mut file = std::fs::File::from(fd);
            file.read_to_string(&mut text).expect("read");
            text
        })
        .collect();
    assert_eq!(texts, ["memory", "semaphore"]);
    assert!(r.take_descriptors().is_empty(), "given once");

    assert_eq!((r.offered(), r.newest()), (0, None));
    let from = Instant::now();
    assert!(!r.wait(Duration::from_millis(30)).expect("wait"), "nothing");
    assert!(from.elapsed() >= Duration::from_millis(30));
    put(&mut w, 1);
    assert!(r.wait(SOON).expect("wait"), "woken");
    let p = r.newest().expect("a picture");
    assert_eq!((p.number, p.grid_ns, p.timeline_value), (1, 40_000_000, 1));
    assert_eq!(r.offered(), 1);
    assert_eq!(r.newest(), Some(p), "the same one while no newer is there");
    assert!(r.still_valid(&p));
    for n in 2..=4 {
        put(&mut w, n);
    }
    assert!(!r.still_valid(&p), "the writer came round");
    // three slots: picture 1 is gone
    let in_order = [0, 1, 2, 3, 4].map(|n| r.after(n).map(|p| p.number));
    assert_eq!(in_order, [Some(2), Some(2), Some(3), Some(4), None]);
    assert!(r.after(3).is_some_and(|p| r.still_valid(&p)));
    let late = ShareReader::connect(&base.name()).expect("a second reader");
    let q = late.newest().expect("the picture from before it came");
    assert_eq!(q.number, 4);
    assert!(late.still_valid(&q));
    assert!(!r.still_valid(&q), "taken over another connection");
}

#[test]
fn a_handout_over_the_limit_is_refused_before_anything_listens() {
    let base = Base::new();
    let handout = Handout {
        blob: vec![0; 1025],
        ..Handout::default()
    };
    assert!(matches!(
        ShareWriter::bind(&base.name(), &SPEC, handout, None),
        Err(ShareError::BlobTooLong(1025))
    ));
    assert!(!base.name().socket().exists());
    let handout = Handout {
        blob: vec![7; 1024],
        ..Handout::default()
    };
    let _w = ShareWriter::bind(&base.name(), &SPEC, handout, None).expect("1 KiB fits");
    let r = ShareReader::connect(&base.name()).expect("connect");
    assert_eq!(r.blob(), [7; 1024]);
}

#[test]
fn the_writer_knows_how_many_readers_it_has() {
    let base = Base::new();
    let mut w = base.writer();
    assert_eq!(w.readers(), 0);
    let connect = || ShareReader::connect(&base.name());
    let mut readers: Vec<_> = (0..MAX_READERS)
        .map(|_| connect().expect("connect"))
        .collect();
    wait_until("all counted", || w.readers() == 16);
    assert!(matches!(connect(), Err(ShareError::Full)));
    assert_eq!(w.readers(), 16);
    readers.remove(3);
    wait_until("one left", || w.readers() == 15);
    readers.push(connect().expect("its place is free"));
    wait_until("one came", || w.readers() == 16);
    put(&mut w, 1);
    for r in &mut readers {
        assert!(r.wait(SOON).expect("wait"), "each one is woken");
    }
    drop(readers);
    wait_until("nobody", || w.readers() == 0);
}

/// Three programs read; one is killed and one is stopped. The writer's steps stay short and the
/// third one goes on.
#[test]
fn a_dead_and_a_stopped_reader_cost_the_writer_and_the_others_nothing() {
    let base = Base::new();
    let mut w = base.writer();
    let mut going = Process::start(&base);
    let stopped = Process::start(&base);
    let killed = Process::start(&base);
    wait_until("three readers", || w.readers() == 3);
    let mut steps = Vec::new();
    for n in 1..=600 {
        match n {
            100 => killed.signal(Signal::KILL),
            200 => stopped.signal(Signal::STOP),
            _ => {}
        }
        let from = Instant::now();
        put(&mut w, n);
        steps.push(from.elapsed());
        std::thread::sleep(Duration::from_millis(1));
    }
    steps.sort();
    // a step is some microseconds; the few longest are the scheduler's on a busy machine
    assert!(steps[570] < Duration::from_millis(2), "{:?}", steps[570]);
    assert!(steps[599] < Duration::from_millis(500), "{:?}", steps[599]);
    wait_until("the dead one is gone", || w.readers() == 2);
    let from = Instant::now();
    for n in 601..=20_600 {
        put(&mut w, n); // more wake-ups than the stopped one's connection holds
    }
    assert!(from.elapsed() < SOON, "{:?}", from.elapsed());
    let mut late = ShareReader::connect(&base.name()).expect("a new one is still answered");
    put(&mut w, 20_601);
    assert!(late.wait(SOON).expect("wait"), "and woken");
    assert_eq!(w.readers(), 3, "stopped is not dead");
    drop(w);
    let mut text = String::new();
    going.out.read_to_string(&mut text).expect("its output");
    let (rest, last) = text.trim_end().rsplit_once('\n').expect("two lines");
    assert_eq!(last, "closed", "{text}");
    let newest = rest.rsplit_once("newest=").expect("a number").1;
    assert_eq!(newest, "20601", "{text}");
    assert!(going.child.wait().expect("its end").success());
}

/// It is alive and takes nothing out of its connection.
#[test]
fn a_reader_that_never_reads_its_wake_ups_harms_nobody() {
    let base = Base::new();
    let mut w = base.writer();
    let mut lazy = ShareReader::connect(&base.name()).expect("connect");
    let mut other = ShareReader::connect(&base.name()).expect("connect");
    for n in 1..=5000 {
        put(&mut w, n);
        if n % 50 == 0 {
            assert!(other.wait(SOON).expect("wait"), "the other one is woken");
        }
    }
    assert_eq!(w.readers(), 2);
    assert_eq!(lazy.newest().map(|p| p.number), Some(5000));
    assert!(lazy.wait(Duration::ZERO).expect("wait"));
    // the thread may still be sending the last ones; then all are gone at once, not one per call
    std::thread::sleep(Duration::from_millis(50));
    lazy.wait(Duration::ZERO).expect("wait");
    assert!(!lazy.wait(Duration::ZERO).expect("wait"), "old wake-ups");
}

/// Connect without [`ShareReader`]: the connection and every descriptor it brought.
fn raw_connect(name: &ShareName) -> (OwnedFd, Vec<OwnedFd>) {
    use rustix::net::*;
    let kind = (AddressFamily::UNIX, SocketType::SEQPACKET);
    let conn = socket_with(kind.0, kind.1, SocketFlags::CLOEXEC, None).expect("socket");
    let address = SocketAddrUnix::new(name.socket()).expect("address");
    connect(&conn, &address).expect("connect");
    sockopt::set_socket_timeout(&conn, sockopt::Timeout::Recv, Some(SOON)).expect("a limit");
    let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(8))];
    let mut ancillary = RecvAncillaryBuffer::new(&mut space);
    let mut bytes = [0; 64];
    let mut into = [std::io::IoSliceMut::new(&mut bytes)];
    recvmsg(&conn, &mut into, &mut ancillary, RecvFlags::CMSG_CLOEXEC).expect("recvmsg");
    let fds = ancillary.drain().filter_map(|m| match m {
        RecvAncillaryMessage::ScmRights(fds) => Some(fds),
        _ => None,
    });
    (conn, fds.flatten().collect())
}

/// The status flags of a descriptor passed over a socket are shared by both sides, so a reader can
/// clear O_NONBLOCK for the writer too. And what it says is not part of the protocol.
#[test]
fn a_misbehaving_reader_costs_only_its_own_connection() {
    let base = Base::new();
    let mut w = base.writer();
    let mut good = ShareReader::connect(&base.name()).expect("connect");
    let (conn, handed) = raw_connect(&base.name());
    wait_until("both", || w.readers() == 2);
    assert_eq!(handed.len(), 1, "the header alone");
    let resize = rustix::fs::ftruncate(&handed[0], 0);
    assert_eq!(resize, Err(rustix::io::Errno::PERM), "it is sealed");
    for fd in [&conn, &handed[0]] {
        let _ = rustix::fs::fcntl_setfl(fd, rustix::fs::OFlags::empty());
        let _ = rustix::io::write(fd.as_fd(), &(u64::MAX - 1).to_ne_bytes());
    }
    wait_until("the one that talks is out", || w.readers() == 1);
    let (_silent, _) = raw_connect(&base.name());
    wait_until("another", || w.readers() == 2);
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for n in 1..=2000 {
            put(&mut w, n);
        }
        let _ = done.send(w);
    });
    let w = finished.recv_timeout(SOON).expect("the writer waits");
    assert!(good.wait(SOON).expect("wait"));
    drop(w);
}

#[test]
fn a_reader_learns_at_once_that_the_writer_is_gone() {
    let base = Base::new();
    let mut w = base.writer();
    let mut r = ShareReader::connect(&base.name()).expect("connect");
    put(&mut w, 1); // an unread wake-up before the end does not hide it
    let t = std::thread::spawn(move || drop(w));
    let from = Instant::now();
    // the wake-up can come before the end or with it
    let end = (0..2).find_map(|_| r.wait(2 * SOON).err());
    assert!(matches!(end, Some(ShareError::Closed)), "{end:?}");
    assert!(from.elapsed() < SOON, "by its end, not by the timeout");
    t.join().expect("the writer's end");
    assert!(!base.name().socket().exists(), "a clean end leaves none");
    assert!(matches!(
        ShareReader::connect(&base.name()),
        Err(ShareError::Io(_))
    ));
}

#[test]
fn a_reader_finds_the_next_writer_by_itself() {
    let base = Base::new();
    let pause = Duration::from_millis(40);
    let mut share = Reconnecting::new(base.name(), pause);
    assert!(matches!(share.wait(SOON), Event::Down(ShareError::Io(_))));
    let from = Instant::now();
    assert!(matches!(share.wait(Duration::ZERO), Event::Quiet));
    assert!(matches!(share.wait(SOON), Event::Down(ShareError::Io(_))));
    let took = from.elapsed();
    assert!(took >= Duration::from_millis(30), "a pause: {took:?}");

    let mut w = base.writer();
    assert!(matches!(share.wait(SOON), Event::Connected));
    assert!(matches!(share.wait(Duration::ZERO), Event::Quiet));
    put(&mut w, 1);
    assert!(matches!(share.wait(SOON), Event::Fresh));
    let old = share.reader().and_then(ShareReader::newest);
    let old = old.expect("a picture");
    assert!(share.reader().is_some_and(|r| r.still_valid(&old)));

    drop(w);
    assert!(matches!(share.wait(SOON), Event::Down(ShareError::Closed)));
    assert!(share.reader().is_none(), "nothing of the old one is left");
    let other = ShareSpec {
        width: 640,
        format: PixelFormat::Rgba,
        ..SPEC
    };
    let mut w =
        ShareWriter::bind(&base.name(), &other, Handout::default(), None).expect("the next writer");
    put(&mut w, 1);
    assert!(matches!(share.wait(SOON), Event::Connected));
    let r = share.reader_mut().expect("connected");
    assert_eq!(r.spec(), &other);
    let new = r.newest().expect("a picture");
    assert_eq!((new.slot, new.number), (old.slot, old.number));
    assert!(r.still_valid(&new));
    assert!(!r.still_valid(&old), "the same number of another writer");
}

/// A recorder's end: what the writer offered last still counts.
#[test]
fn the_last_pictures_come_before_the_end() {
    let base = Base::new();
    let mut share = Reconnecting::new(base.name(), Duration::from_millis(40));
    let mut w = base.writer();
    assert!(matches!(share.wait(SOON), Event::Connected));
    put(&mut w, 1);
    put(&mut w, 2);
    drop(w);
    let mut taken = Vec::new();
    let end = loop {
        match share.wait(SOON) {
            Event::Fresh => {
                let r = share.reader().expect("still connected");
                while let Some(p) = r.after(taken.last().copied().unwrap_or(0)) {
                    assert!(r.still_valid(&p));
                    taken.push(p.number);
                }
            }
            other => break other,
        }
    };
    assert_eq!(taken, [1, 2]);
    assert!(matches!(end, Event::Down(ShareError::Closed)), "{end:?}");
}

/// The descriptors are given once: a reader that lost them to a failed import needs new ones.
#[test]
fn a_reader_can_ask_for_a_new_connection() {
    let base = Base::new();
    let handout = Handout {
        descriptors: vec![std::fs::File::open("/dev/null").expect("open").into()],
        ..Handout::default()
    };
    let w = ShareWriter::bind(&base.name(), &SPEC, handout, None).expect("bind");
    let mut share = Reconnecting::new(base.name(), Duration::from_millis(40));
    let mut given = || {
        assert!(matches!(share.wait(SOON), Event::Connected));
        let reader = share.reader_mut().expect("connected");
        let given = [
            reader.take_descriptors().len(),
            reader.take_descriptors().len(),
        ];
        share.connect_again();
        assert!(share.reader().is_none());
        assert!(
            matches!(share.wait(Duration::ZERO), Event::Quiet),
            "a pause"
        );
        given
    };
    assert_eq!([given(), given()], [[1, 0], [1, 0]]);
    wait_until("the old ones are gone", || w.readers() == 0);
}

/// A writer that was killed runs no Drop: its socket is still there.
#[test]
fn a_dead_writers_socket_is_replaced_and_nothing_else_is() {
    let base = Base::new();
    let socket = base.name().socket().to_path_buf();
    std::fs::create_dir_all(socket.parent().expect("a directory")).expect("mkdir");
    drop(std::os::unix::net::UnixListener::bind(&socket).expect("a left socket"));
    let w = base.writer();
    let _r = ShareReader::connect(&base.name()).expect("connect");
    let second = ShareWriter::bind(&base.name(), &SPEC, Handout::default(), None);
    assert!(matches!(second, Err(ShareError::NameTaken)), "{second:?}");
    ShareReader::connect(&base.name()).expect("the living one keeps its name");
    drop(w);

    let stranger = std::os::unix::net::UnixListener::bind(&socket).expect("another program");
    let taken = ShareWriter::bind(&base.name(), &SPEC, Handout::default(), None);
    assert!(matches!(taken, Err(ShareError::NameTaken)), "{taken:?}");
    drop(stranger);
    std::fs::remove_file(&socket).expect("remove");
    std::fs::write(&socket, b"someone's file").expect("a plain file");
    assert!(ShareWriter::bind(&base.name(), &SPEC, Handout::default(), None).is_err());
    assert_eq!(std::fs::read(&socket).expect("there"), b"someone's file");
}

/// Two programs start and end under one name again and again. Whoever has the name can be reached
/// under it, all the time it has it.
#[test]
fn a_living_writer_never_loses_its_name_to_another() {
    let base = Base::new();
    let end = Instant::now() + Duration::from_secs(2);
    let bound: Vec<u32> = std::thread::scope(|s| {
        let program = |me: u8| {
            let name = base.name();
            move || {
                let mut bound = 0;
                while Instant::now() < end {
                    let handout = Handout {
                        blob: vec![me],
                        ..Handout::default()
                    };
                    let _w = match ShareWriter::bind(&name, &SPEC, handout, None) {
                        Ok(w) => w,
                        Err(ShareError::NameTaken) => continue,
                        Err(e) => panic!("program {me}, after {bound}: {e}"),
                    };
                    let r = ShareReader::connect(&name);
                    let r = r.unwrap_or_else(|e| panic!("program {me}, after {bound}: {e}"));
                    assert_eq!(r.blob(), [me], "the other one has the name too");
                    bound += 1;
                }
                bound
            }
        };
        let programs = [1, 2].map(|me| s.spawn(program(me)));
        programs.map(|p| p.join().expect("a program")).to_vec()
    });
    assert!(bound.iter().all(|n| *n > 0), "{bound:?}: no contest");
}

#[test]
fn the_socket_is_for_the_owner_and_its_group_only() {
    let base = Base::new();
    let bind = |gid| ShareWriter::bind(&base.name(), &SPEC, Handout::default(), gid);
    let socket = || {
        let m = std::fs::metadata(base.name().socket()).expect("stat");
        assert!(m.file_type().is_socket());
        (m.permissions().mode() & 0o777, m.gid())
    };
    let own = rustix::process::getegid();
    let groups = rustix::process::getgroups().expect("this account's groups");
    let second = groups.into_iter().find(|g| *g != own).expect(
        "this test needs an account with a second group: a socket has the first one without a chown",
    );
    let w = bind(Some(second.as_raw())).expect("bind");
    assert_eq!(socket(), (0o660, second.as_raw()));
    drop(w);
    let _w = bind(None).expect("bind");
    assert_eq!(socket(), (0o600, own.as_raw()));
}

/// Two programs built from different tags: both numbers are in the message.
#[test]
fn an_error_says_what_to_do_about_it() {
    let version = ShareError::Version {
        writer: 3,
        reader: 1,
    };
    assert_eq!(
        version.to_string(),
        "card share: the writer has header version 3, this reader 1"
    );
    let name = ShareName::new("a/../b").expect_err("a bad name");
    assert_eq!(
        name.to_string(),
        "card share: the name \"a/../b\" has a part \"..\""
    );
    let io = ShareError::from(rustix::io::Errno::CONNREFUSED);
    assert!(io.to_string().contains("refused"), "{io}");
    assert!(std::error::Error::source(&io).is_some());
    assert!(std::error::Error::source(&version).is_none());
}
