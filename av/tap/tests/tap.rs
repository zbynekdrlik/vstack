//! The tap end to end: a real publisher, real readers, some of them other processes.
#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use frame_tap::{monotonic_ns, Offer, Publisher, SourceFrame, TapError, TapReader};

const W: u32 = 64;
const H: u32 = 36;
const SOON: Duration = Duration::from_secs(5);

/// A directory of its own per test, removed at the end.
struct Dir(tempfile::TempDir);

impl Dir {
    fn new() -> Self {
        Self(tempfile::tempdir().expect("test directory"))
    }

    fn socket(&self) -> PathBuf {
        self.0.path().join("frames.sock")
    }
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + SOON;
    while !done() {
        assert!(Instant::now() < end, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// A YUYV picture whose luma is `luma(x, y)` and whose chroma and row padding are 0xEE.
fn yuyv(w: u32, h: u32, padding: usize, luma: impl Fn(usize, usize) -> u8) -> (Vec<u8>, usize) {
    let stride = w as usize * 2 + padding;
    let mut d = vec![0xEE; stride * h as usize];
    for y in 0..h as usize {
        for x in 0..w as usize {
            d[y * stride + 2 * x] = luma(x, y);
        }
    }
    (d, stride)
}

fn source(yuyv: &[u8], stride: usize) -> SourceFrame<'_> {
    SourceFrame {
        yuyv,
        stride,
        v4l2_sequence: 0,
        capture_mono_ns: 0,
        repeat: false,
        content_hash: 0,
    }
}

/// A publisher and a reader that is attached.
fn attached(dir: &Dir) -> (Publisher, TapReader) {
    let p = Publisher::bind(dir.socket(), W, H, None).expect("bind");
    let r = TapReader::connect(dir.socket()).expect("connect");
    wait_until("the publisher sees the reader", || p.attached());
    (p, r)
}

/// `frame-tap-read` on `socket`, once it has printed that it is attached. Keep its output: a
/// reader that cannot print ends.
fn reader_process(socket: &Path) -> (Child, BufReader<ChildStdout>) {
    let mut c = Command::new(env!("CARGO_BIN_EXE_frame-tap-read"))
        .args(["--socket".as_ref(), socket.as_os_str()])
        .stdout(Stdio::piped())
        .spawn()
        .expect("start frame-tap-read");
    let mut line = String::new();
    let mut out = BufReader::new(c.stdout.take().expect("its output"));
    out.read_line(&mut line).expect("read its output");
    assert!(line.starts_with("attached 64x36"), "{line:?}");
    (c, out)
}

fn signal(c: &Child, s: rustix::process::Signal) {
    let pid = rustix::process::Pid::from_child(c);
    rustix::process::kill_process(pid, s).expect("signal the reader");
}

#[test]
fn a_frame_arrives_as_pure_luma_with_its_metadata() {
    let dir = Dir::new();
    let (mut p, mut r) = attached(&dir);
    assert_eq!((r.width(), r.height()), (64, 36));
    assert_eq!(p.size(), (64, 36));
    let luma = |x: usize, y: usize| (x * 3 + y * 7) as u8;
    let (d, stride) = yuyv(W, H, 10, luma);
    let before = monotonic_ns();
    let offer = p.offer(&SourceFrame {
        v4l2_sequence: 4_000_000_000,
        capture_mono_ns: 123_456_789_012_345,
        repeat: true,
        content_hash: 0xDEAD_BEEF_0123_4567,
        ..source(&d, stride)
    });
    assert_eq!(offer, Offer::Published(1));
    let f = r.next(SOON).expect("read").expect("a frame");
    let i = *f.info();
    assert_eq!(i.frame_seq, 1);
    assert_eq!(i.v4l2_sequence, 4_000_000_000);
    assert_eq!(i.capture_mono_ns, 123_456_789_012_345);
    assert!(i.repeat);
    assert_eq!(i.content_hash, 0xDEAD_BEEF_0123_4567);
    assert!((before..=monotonic_ns()).contains(&i.publish_mono_ns));
    let mut all = vec![0; 64 * 36];
    f.copy_rect(0, 0, 64, 36, &mut all).expect("copy");
    let want: Vec<u8> = (0..36)
        .flat_map(|y| (0..64).map(move |x| luma(x, y)))
        .collect();
    assert_eq!(all, want);
}

#[test]
fn a_rectangle_comes_from_its_place() {
    let dir = Dir::new();
    let (mut p, mut r) = attached(&dir);
    let (d, stride) = yuyv(W, H, 0, |x, y| (y * 64 + x) as u8);
    p.offer(&source(&d, stride));
    let f = r.next(SOON).expect("read").expect("a frame");
    let mut rect = [0; 6];
    f.copy_rect(61, 34, 3, 2, &mut rect).expect("the corner");
    let at = |x: usize, y: usize| (y * 64 + x) as u8;
    assert_eq!(
        rect,
        [
            at(61, 34),
            at(62, 34),
            at(63, 34),
            at(61, 35),
            at(62, 35),
            at(63, 35)
        ]
    );
    let mut b = [0; 64];
    for (x, y, w, h, len) in [
        (62, 0, 3, 1, 3),
        (0, 35, 1, 2, 2),
        (0, 0, 4, 1, 3),
        (0, 0, 4, 1, 5),
        (usize::MAX, 0, 2, 1, 2),
        (0, usize::MAX, 1, 2, 2),
        (0, 0, 0, 1, 0),
        (0, 0, 1, 0, 0),
    ] {
        assert!(
            matches!(
                f.copy_rect(x, y, w, h, &mut b[..len]),
                Err(TapError::BadRect)
            ),
            "{x},{y} {w}x{h} into {len}"
        );
    }
}

#[test]
fn without_a_reader_nothing_is_copied() {
    let dir = Dir::new();
    let mut p = Publisher::bind(dir.socket(), W, H, None).expect("bind");
    let (d, stride) = yuyv(W, H, 0, |_, _| 1);
    assert!(!p.attached());
    for _ in 0..5 {
        assert_eq!(p.offer(&source(&d, stride)), Offer::NoReader);
    }
    let _r = TapReader::connect(dir.socket()).expect("connect");
    wait_until("attached", || p.attached());
    assert_eq!(
        p.offer(&source(&d, stride)),
        Offer::Published(1),
        "the five before took no number"
    );
}

#[test]
fn a_picture_of_another_size_is_refused() {
    let dir = Dir::new();
    let (mut p, mut r) = attached(&dir);
    let (d, stride) = yuyv(W, H, 8, |_, _| 1);
    // the last row needs no padding
    let exact = stride * 35 + 128;
    assert_eq!(p.offer(&source(&d[..exact - 1], stride)), Offer::Malformed);
    assert_eq!(p.offer(&source(&d, 127)), Offer::Malformed);
    assert_eq!(p.offer(&source(&[], stride)), Offer::Malformed);
    assert_eq!(
        p.offer(&source(&d[..exact], stride)),
        Offer::Published(1),
        "a refused picture takes no number"
    );
    assert!(r.next(SOON).expect("read").is_some());
}

#[test]
fn a_reader_gets_the_newest_frame_once_and_sees_what_it_missed() {
    let dir = Dir::new();
    let (mut p, mut r) = attached(&dir);
    let (d, stride) = yuyv(W, H, 0, |_, _| 1);
    for _ in 0..7 {
        p.offer(&source(&d, stride));
    }
    let f = r.next(SOON).expect("read").expect("a frame");
    assert_eq!(f.info().frame_seq, 7);
    assert!(
        r.next(Duration::from_millis(30)).expect("read").is_none(),
        "the same frame never comes twice"
    );
    p.offer(&source(&d, stride));
    let f = r.next(SOON).expect("read").expect("the next one");
    assert_eq!(f.info().frame_seq, 8);
    assert!(!f.info().repeat);
}

#[test]
fn no_frame_ends_the_wait_at_its_time() {
    let dir = Dir::new();
    let (_p, mut r) = attached(&dir);
    let from = Instant::now();
    assert!(r.next(Duration::from_millis(60)).expect("read").is_none());
    let took = from.elapsed();
    assert!(took >= Duration::from_millis(60), "{took:?}");
    assert!(took < Duration::from_secs(2), "{took:?}");
}

#[test]
fn a_waiting_reader_is_woken_by_the_frame() {
    let dir = Dir::new();
    let (mut p, mut r) = attached(&dir);
    let t = std::thread::spawn(move || {
        let f = r.next(Duration::from_secs(60)).expect("read");
        (f.map(|f| f.info().frame_seq), monotonic_ns())
    });
    std::thread::sleep(Duration::from_millis(50));
    let (d, stride) = yuyv(W, H, 0, |_, _| 1);
    let at = monotonic_ns();
    p.offer(&source(&d, stride));
    let (seq, woken) = t.join().expect("the reader");
    assert_eq!(seq, Some(1));
    assert!(
        woken - at < 5_000_000_000,
        "woken by the frame, not the timeout"
    );
}

/// The generation is the only guard: the third frame after this one takes its slot.
#[test]
fn a_frame_stands_until_its_slot_is_written_again() {
    let dir = Dir::new();
    let (mut p, mut r) = attached(&dir);
    let (first, stride) = yuyv(W, H, 0, |_, _| 11);
    let (other, _) = yuyv(W, H, 0, |_, _| 99);
    p.offer(&source(&first, stride));
    let f = r.next(SOON).expect("read").expect("a frame");
    p.offer(&source(&other, stride));
    p.offer(&source(&other, stride));
    let mut all = vec![0; 64 * 36];
    f.copy_rect(0, 0, 64, 36, &mut all)
        .expect("two frames later it still stands");
    assert!(all.iter().all(|&b| b == 11));
    p.offer(&source(&other, stride));
    assert!(matches!(
        f.copy_rect(0, 0, 64, 36, &mut all),
        Err(TapError::Overwritten)
    ));
}

/// Frames of one value each, written as fast as the publisher can: a copy the reader accepts is
/// never a mix of two.
#[test]
fn an_accepted_copy_is_never_torn() {
    const W: u32 = 640;
    const H: u32 = 360;
    let dir = Dir::new();
    let mut p = Publisher::bind(dir.socket(), W, H, None).expect("bind");
    let mut r = TapReader::connect(dir.socket()).expect("connect");
    wait_until("attached", || p.attached());
    let pictures: Vec<Vec<u8>> = (0..7).map(|v| yuyv(W, H, 0, |_, _| v).0).collect();
    let stop = std::sync::atomic::AtomicBool::new(false);
    let accepted = std::thread::scope(|s| {
        // also when an assertion fails: the scope waits for the writer
        let _stop_at_the_end = SetOnDrop(&stop);
        s.spawn(|| {
            let mut n = 0;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                // frame n + 1 carries (n % 7)
                p.offer(&source(&pictures[n % 7], W as usize * 2));
                n += 1;
            }
        });
        let mut all = vec![0; (W * H) as usize];
        let mut accepted = 0;
        let end = Instant::now() + Duration::from_millis(400);
        while Instant::now() < end {
            let f = r.next(SOON).expect("read").expect("a frame");
            let want = ((f.info().frame_seq - 1) % 7) as u8;
            if f.copy_rect(0, 0, W as usize, H as usize, &mut all).is_ok() {
                accepted += 1;
                assert!(all.iter().all(|&b| b == want), "a torn frame was accepted");
            }
        }
        accepted
    });
    assert!(accepted > 0, "the test read nothing");
}

struct SetOnDrop<'a>(&'a std::sync::atomic::AtomicBool);

impl Drop for SetOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// autofocus connects again after each restart of vcapture; each mapping is 6 MB.
#[test]
fn a_dropped_reader_leaves_no_mapping() {
    let mapped = || {
        let maps = std::fs::read_to_string("/proc/self/maps").expect("maps");
        maps.lines()
            .filter(|l| l.contains("vcapture-frames"))
            .count()
    };
    let dir = Dir::new();
    let (p, r) = attached(&dir);
    assert_eq!(mapped(), 2, "the publisher's and the reader's");
    drop(r);
    assert_eq!(mapped(), 1);
    drop(p);
    assert_eq!(mapped(), 0);
}

#[test]
fn a_new_reader_never_gets_the_frames_before_it() {
    let dir = Dir::new();
    let (mut p, r) = attached(&dir);
    let (d, stride) = yuyv(W, H, 0, |_, _| 1);
    p.offer(&source(&d, stride));
    p.offer(&source(&d, stride));
    drop(r);
    wait_until("detached", || !p.attached());
    let mut r = TapReader::connect(dir.socket()).expect("connect again");
    wait_until("attached", || p.attached());
    assert!(
        r.next(Duration::from_millis(30)).expect("read").is_none(),
        "the frames of the reader before"
    );
    p.offer(&source(&d, stride));
    let f = r.next(SOON).expect("read").expect("a frame");
    assert_eq!(f.info().frame_seq, 3);
}

#[test]
fn a_second_reader_is_told_the_tap_is_busy() {
    let dir = Dir::new();
    let (mut p, mut r) = attached(&dir);
    assert!(matches!(
        TapReader::connect(dir.socket()),
        Err(TapError::Busy)
    ));
    let (d, stride) = yuyv(W, H, 0, |_, _| 1);
    assert_eq!(p.offer(&source(&d, stride)), Offer::Published(1));
    assert!(
        r.next(SOON).expect("read").is_some(),
        "the first one stays attached"
    );
}

#[test]
fn a_killed_reader_frees_the_tap() {
    let dir = Dir::new();
    let mut p = Publisher::bind(dir.socket(), W, H, None).expect("bind");
    let (d, stride) = yuyv(W, H, 0, |_, _| 1);
    for n in 1..=3 {
        let (mut c, _out) = reader_process(&dir.socket());
        wait_until("attached", || p.attached());
        assert_eq!(p.offer(&source(&d, stride)), Offer::Published(n));
        signal(&c, rustix::process::Signal::KILL);
        c.wait().expect("reap the reader");
        wait_until("the dead reader is detached", || !p.attached());
        assert_eq!(p.offer(&source(&d, stride)), Offer::NoReader);
    }
    let _r = TapReader::connect(dir.socket()).expect("the place is free");
}

/// The on-box check: it ends by itself and says what arrived.
#[test]
fn the_reading_tool_reports_the_frames_of_each_second() {
    let dir = Dir::new();
    let mut p = Publisher::bind(dir.socket(), W, H, None).expect("bind");
    let c = Command::new(env!("CARGO_BIN_EXE_frame-tap-read"))
        .arg("--socket")
        .arg(dir.socket())
        .args(["--seconds", "1"])
        .stdout(Stdio::piped())
        .spawn()
        .expect("start frame-tap-read");
    wait_until("attached", || p.attached());
    let (d, stride) = yuyv(W, H, 0, |_, _| 1);
    while p.attached() {
        p.offer(&source(&d, stride));
        std::thread::sleep(Duration::from_millis(10));
    }
    let out = c.wait_with_output().expect("its output");
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).expect("text");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert_eq!(lines[0], "attached 64x36");
    let frames: u32 = lines[1]
        .strip_prefix("frames=")
        .and_then(|l| l.split(' ').next()?.parse().ok())
        .expect("a count");
    assert!(frames > 0, "{text}");
}

/// 20 minutes of 30 fps offered to a reader that is stopped. Its connection fills with wake-ups it
/// does not take: neither the publisher nor the socket's thread waits for it.
#[test]
fn a_stopped_reader_never_holds_the_publisher() {
    let dir = Dir::new();
    let mut p = Publisher::bind(dir.socket(), W, H, None).expect("bind");
    let (d, stride) = yuyv(W, H, 0, |_, _| 1);
    let (mut c, _out) = reader_process(&dir.socket());
    wait_until("attached", || p.attached());
    signal(&c, rustix::process::Signal::STOP);
    let from = Instant::now();
    for _ in 0..36_000 {
        assert!(matches!(p.offer(&source(&d, stride)), Offer::Published(_)));
    }
    let took = from.elapsed();
    assert!(took < Duration::from_secs(20), "{took:?}");
    assert!(p.attached(), "stopped is not dead");
    assert!(
        matches!(TapReader::connect(dir.socket()), Err(TapError::Busy)),
        "the socket's thread still answers"
    );
    signal(&c, rustix::process::Signal::KILL);
    c.wait().expect("reap the reader");
    wait_until("detached", || !p.attached());
}

#[test]
fn a_reader_sees_the_publisher_go_and_can_connect_to_the_next_one() {
    let dir = Dir::new();
    let (p, mut r) = attached(&dir);
    drop(p);
    assert!(matches!(r.next(SOON), Err(TapError::Closed)));
    assert!(
        matches!(TapReader::connect(dir.socket()), Err(TapError::Io(_))),
        "nobody listens"
    );
    let mut p = Publisher::bind(dir.socket(), 128, 72, None).expect("the next publisher");
    let mut r = TapReader::connect(dir.socket()).expect("connect again");
    assert_eq!((r.width(), r.height()), (128, 72), "another frame size");
    wait_until("attached", || p.attached());
    let (d, stride) = yuyv(128, 72, 0, |_, _| 1);
    p.offer(&source(&d, stride));
    assert!(r.next(SOON).expect("read").is_some());
}

/// vcapture leaves by `process::exit` in its watchdogs: no Drop removes the socket then.
#[test]
fn a_socket_a_dead_publisher_left_is_replaced_and_nothing_else_is() {
    let dir = Dir::new();
    drop(std::os::unix::net::UnixListener::bind(dir.socket()).expect("a left socket"));
    assert!(dir.socket().exists());
    let p = Publisher::bind(dir.socket(), W, H, None).expect("bind over it");
    TapReader::connect(dir.socket()).expect("connect");
    drop(p);
    assert!(!dir.socket().exists(), "a clean end leaves none");

    std::fs::write(dir.socket(), b"someone's file").expect("a plain file");
    assert!(Publisher::bind(dir.socket(), W, H, None).is_err());
    assert_eq!(
        std::fs::read(dir.socket()).expect("still there"),
        b"someone's file"
    );
}

#[test]
fn the_socket_is_for_the_owner_and_its_group_only() {
    let dir = Dir::new();
    let mine = std::fs::metadata(dir.0.path()).expect("stat").gid();
    let path = dir.0.path().join("run").join("frames.sock");
    let p = Publisher::bind(&path, W, H, Some(mine)).expect("bind makes the directory");
    let m = std::fs::metadata(&path).expect("stat");
    assert!(m.file_type().is_socket());
    assert_eq!(m.permissions().mode() & 0o777, 0o660);
    assert_eq!(m.gid(), mine);
    drop(p);
    let p = Publisher::bind(&path, W, H, None).expect("bind");
    let m = std::fs::metadata(&path).expect("stat");
    assert_eq!(
        m.permissions().mode() & 0o777,
        0o600,
        "no group: the owner only"
    );
    drop(p);
}

#[test]
fn an_empty_frame_size_is_refused() {
    let dir = Dir::new();
    for (w, h) in [(0, 36), (64, 0), (100_000, 36)] {
        assert!(
            Publisher::bind(dir.socket(), w, h, None).is_err(),
            "{w}x{h}"
        );
    }
}

/// A reader that goes around [`TapReader`]: the seals, not good manners, protect the publisher.
#[test]
fn a_reader_can_neither_write_nor_resize_the_frames() {
    use rustix::fs::{fallocate, ftruncate, FallocateFlags, SealFlags};
    use rustix::io::Errno;
    use rustix::mm::{mmap, mprotect, munmap, MapFlags, MprotectFlags, ProtFlags};
    use std::os::fd::AsFd;

    let dir = Dir::new();
    let mut p = Publisher::bind(dir.socket(), W, H, None).expect("bind");
    let (_conn, frames) = raw_connect(&dir.socket());
    wait_until("attached", || p.attached());
    let len = rustix::fs::fstat(&frames).expect("fstat").st_size as u64;
    assert_eq!(ftruncate(&frames, 0), Err(Errno::PERM), "shrink");
    assert_eq!(ftruncate(&frames, len + 4096), Err(Errno::PERM), "grow");
    assert_eq!(rustix::io::pwrite(&frames, b"x", 0), Err(Errno::PERM));
    let punch = FallocateFlags::PUNCH_HOLE.union(FallocateFlags::KEEP_SIZE);
    assert_eq!(fallocate(&frames, punch, 0, len), Err(Errno::PERM), "empty");
    assert_eq!(
        rustix::fs::fcntl_add_seals(&frames, SealFlags::WRITE),
        Err(Errno::PERM),
        "the seals are final"
    );
    // SAFETY: fresh mappings of the file's first page, unmapped below, never dereferenced.
    unsafe {
        let null = std::ptr::null_mut();
        let rw = ProtFlags::READ | ProtFlags::WRITE;
        assert_eq!(
            mmap(null, 4096, rw, MapFlags::SHARED, frames.as_fd(), 0).err(),
            Some(Errno::PERM),
            "a writable mapping"
        );
        let ro = mmap(
            null,
            4096,
            ProtFlags::READ,
            MapFlags::SHARED,
            frames.as_fd(),
            0,
        )
        .expect("a read-only mapping");
        assert_eq!(
            mprotect(ro, 4096, MprotectFlags::READ | MprotectFlags::WRITE),
            Err(Errno::ACCESS),
            "a mapping turned writable"
        );
        munmap(ro, 4096).expect("munmap");
    }
    let (d, stride) = yuyv(W, H, 0, |_, _| 1);
    assert_eq!(
        p.offer(&source(&d, stride)),
        Offer::Published(1),
        "the publisher still writes"
    );
}

/// Anything a reader sends is not part of the protocol: it is detached, the tap goes on.
#[test]
fn a_reader_that_talks_is_detached() {
    let dir = Dir::new();
    let p = Publisher::bind(dir.socket(), W, H, None).expect("bind");
    let (conn, _frames) = raw_connect(&dir.socket());
    wait_until("attached", || p.attached());
    rustix::net::send(&conn, b"hello", rustix::net::SendFlags::NOSIGNAL).expect("send");
    wait_until("detached", || !p.attached());
    TapReader::connect(dir.socket()).expect("the place is free");
}

/// A descriptor passed over a socket shares its status flags with the sender: whoever holds it can
/// clear O_NONBLOCK for both. So nothing a reader is handed may be written or read by the
/// publisher's threads afterwards.
#[test]
fn a_reader_cannot_make_an_offer_wait() {
    let dir = Dir::new();
    let mut p = Publisher::bind(dir.socket(), W, H, None).expect("bind");
    let (conn, handed) = raw_connect_all(&dir.socket());
    wait_until("attached", || p.attached());
    assert_eq!(handed.len(), 1, "the memfd alone");
    for fd in [&conn].into_iter().chain(&handed) {
        let _ = rustix::fs::fcntl_setfl(fd, rustix::fs::OFlags::empty());
    }
    for fd in &handed {
        // the fullest an eventfd counter gets: the next write to it waits for a reader
        let _ = rustix::io::write(fd, &(u64::MAX - 1).to_ne_bytes());
    }
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (d, stride) = yuyv(W, H, 0, |_, _| 1);
        for _ in 0..1000 {
            p.offer(&source(&d, stride));
        }
        drop(p); // joins the socket's thread: it must not wait either
        let _ = done.send(());
    });
    assert!(
        finished.recv_timeout(SOON).is_ok(),
        "the publisher waits for its reader"
    );
}

/// Connect without [`TapReader`]: the connection and the memfd.
fn raw_connect(path: &Path) -> (std::os::fd::OwnedFd, std::os::fd::OwnedFd) {
    let (conn, handed) = raw_connect_all(path);
    (conn, handed.into_iter().next().expect("the memfd"))
}

/// The connection and every descriptor the publisher hands out on it.
fn raw_connect_all(path: &Path) -> (std::os::fd::OwnedFd, Vec<std::os::fd::OwnedFd>) {
    use rustix::net::*;
    let conn = socket_with(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC,
        None,
    )
    .expect("socket");
    connect(&conn, &SocketAddrUnix::new(path).expect("address")).expect("connect");
    sockopt::set_socket_timeout(&conn, sockopt::Timeout::Recv, Some(SOON)).expect("a limit");
    let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(8))];
    let mut anc = RecvAncillaryBuffer::new(&mut space);
    let mut b = [0; 64];
    recvmsg(
        &conn,
        &mut [std::io::IoSliceMut::new(&mut b)],
        &mut anc,
        RecvFlags::CMSG_CLOEXEC,
    )
    .expect("recvmsg");
    let handed = anc
        .drain()
        .filter_map(|m| match m {
            RecvAncillaryMessage::ScmRights(fds) => Some(fds.collect::<Vec<_>>()),
            _ => None,
        })
        .flatten()
        .collect();
    (conn, handed)
}
