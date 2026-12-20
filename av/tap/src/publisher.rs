//! vcapture's side: the capture thread offers frames, a thread of its own serves the socket.

use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::{chown, FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{fence, AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rustix::event::{eventfd, poll, EventfdFlags, PollFd, PollFlags};
use rustix::fs::{fcntl_add_seals, ftruncate, memfd_create, MemfdFlags, SealFlags};
use rustix::net::{
    accept_with, bind, listen, socket_with, AddressFamily, SocketAddrUnix, SocketFlags, SocketType,
};

use crate::layout::{slot_of, Geometry, FLAG_REPEAT, MAGIC, VERSION};
use crate::log_budget::LogBudget;
use crate::map::Map;
use crate::{monotonic_ns, wire};

/// One captured picture as the grabber delivered it.
#[derive(Debug, Clone, Copy)]
pub struct SourceFrame<'a> {
    /// Packed YUYV, `height` rows of `stride` bytes.
    pub yuyv: &'a [u8],
    pub stride: usize,
    pub v4l2_sequence: u32,
    pub capture_mono_ns: u64,
    pub repeat: bool,
    pub content_hash: u64,
}

/// What [`Publisher::offer`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offer {
    /// Nobody is attached: nothing was copied.
    NoReader,
    /// The picture does not hold the frame size the tap was made for: nothing was copied.
    Malformed,
    /// Copied; the frame's number.
    Published(u64),
}

/// The publishing end. One per capture program.
#[derive(Debug)]
pub struct Publisher {
    map: Map,
    geometry: Geometry,
    /// The number of the last frame published.
    seq: u64,
    /// Tells the socket's thread of a new frame. Never handed to a reader: the status flags of a
    /// descriptor passed over a socket are shared, so a reader that cleared O_NONBLOCK and filled
    /// the counter would hold the capture thread here for good.
    fresh: Arc<OwnedFd>,
    attached: Arc<AtomicBool>,
    stop: Arc<OwnedFd>,
    server: Option<JoinHandle<()>>,
    path: PathBuf,
}

impl Publisher {
    /// Make the shared memory for `width x height` and listen on `path` (its directory is made if
    /// missing, a socket a dead publisher left there is replaced). `gid`: the group that may
    /// connect beside the owner; `None` = the owner only.
    pub fn bind(
        path: impl AsRef<Path>,
        width: u32,
        height: u32,
        gid: Option<u32>,
    ) -> std::io::Result<Self> {
        Self::bind_with(path, width, height, gid, || {})
    }

    /// [`Publisher::bind`], with `first` run at the start of the thread that serves the socket and
    /// wakes the reader: its place to choose its cores.
    pub fn bind_with(
        path: impl AsRef<Path>,
        width: u32,
        height: u32,
        gid: Option<u32>,
        first: impl FnOnce() + Send + 'static,
    ) -> std::io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        let geometry = Geometry::new(width, height).ok_or_else(|| {
            let why = format!("no frame size: {width}x{height}");
            std::io::Error::new(std::io::ErrorKind::InvalidInput, why)
        })?;
        let (frames, map) = sealed_frames(geometry)?;
        let flags = EventfdFlags::CLOEXEC.union(EventfdFlags::NONBLOCK);
        let fresh = Arc::new(eventfd(0, flags)?);
        let stop = Arc::new(eventfd(0, flags)?);
        let attached = Arc::new(AtomicBool::new(false));
        let server = Server {
            listener: listen_on(&path, gid)?,
            stop: Arc::clone(&stop),
            frames,
            fresh: Arc::clone(&fresh),
            attached: Arc::clone(&attached),
            log: LogBudget::new(Instant::now()),
        };
        let server = std::thread::Builder::new()
            .name("frame-tap".into())
            .spawn(move || {
                first();
                server.run();
            })?;
        Ok(Self {
            map,
            geometry,
            seq: 0,
            fresh,
            attached,
            stop,
            server: Some(server),
            path,
        })
    }

    /// The width and height the tap was made for.
    pub fn size(&self) -> (u32, u32) {
        (self.geometry.width as u32, self.geometry.height as u32)
    }

    /// Whether a reader is attached.
    pub fn attached(&self) -> bool {
        self.attached.load(Ordering::Acquire)
    }

    /// Put one frame into the tap. Never waits and never allocates; without a reader it is one
    /// atomic load.
    pub fn offer(&mut self, frame: &SourceFrame<'_>) -> Offer {
        if !self.attached() {
            return Offer::NoReader;
        }
        let Geometry { width, height } = self.geometry;
        let row = width * 2;
        if frame.stride < row || frame.yuyv.len() < frame.stride * (height - 1) + row {
            return Offer::Malformed;
        }
        let seq = self.seq + 1;
        let index = slot_of(seq);
        let header = self.map.header();
        let slot = &header.slots[index];
        // a reader that still copies this slot's last frame must see the 0 before any of the new
        // bytes
        slot.generation.store(0, Ordering::Relaxed);
        fence(Ordering::Release);
        let len = self.geometry.frame_len();
        let pixels = self.map.at(self.geometry.pixels_at(index), len);
        // SAFETY: `at` checked the range; this is the process's only mapping it writes through,
        // and `&mut self` makes this the only writer. A reader in another process copies through
        // raw pointers and drops the copy when the generation moved.
        let pixels = unsafe { std::slice::from_raw_parts_mut(pixels, len) };
        for (dst, src) in pixels
            .chunks_exact_mut(width)
            .zip(frame.yuyv.chunks(frame.stride))
        {
            for (y, yuyv) in dst.iter_mut().zip(src.as_chunks::<2>().0) {
                // as a 16-bit word: in this shape the compiler packs 16 pixels at a time
                // (packuswb); `yuyv[0]` was copied byte by byte, 3-4 times slower
                *y = u16::from_le_bytes(*yuyv) as u8;
            }
        }
        let relaxed = Ordering::Relaxed;
        slot.v4l2_sequence
            .store(u64::from(frame.v4l2_sequence), relaxed);
        slot.capture_mono_ns.store(frame.capture_mono_ns, relaxed);
        slot.content_hash.store(frame.content_hash, relaxed);
        slot.flags
            .store(if frame.repeat { FLAG_REPEAT } else { 0 }, relaxed);
        slot.publish_mono_ns.store(monotonic_ns(), relaxed);
        slot.generation.store(seq, Ordering::Release);
        header.published.0.store(seq, Ordering::Release);
        self.seq = seq;
        // a full counter is no error: the thread has not read it yet
        let _ = rustix::io::write(&*self.fresh, &1u64.to_ne_bytes());
        Offer::Published(seq)
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        let _ = rustix::io::write(&*self.stop, &1u64.to_ne_bytes());
        if let Some(t) = self.server.take() {
            let _ = t.join();
        }
        if let Err(e) = std::fs::remove_file(&self.path) {
            tracing::warn!("frame tap: removing {}: {e}", self.path.display());
        }
    }
}

/// The memfd, mapped writable here and sealed against everyone else.
fn sealed_frames(geometry: Geometry) -> std::io::Result<(OwnedFd, Map)> {
    let frames = memfd_create(
        "vcapture-frames",
        MemfdFlags::CLOEXEC
            .union(MemfdFlags::ALLOW_SEALING)
            .union(MemfdFlags::NOEXEC_SEAL),
    )?;
    ftruncate(&frames, geometry.file_len() as u64)?;
    // SAFETY: the file has this length, and the seal below keeps it.
    let map = unsafe { Map::new(frames.as_fd(), geometry.file_len(), true)? };
    let header = map.header();
    header.magic.store(MAGIC, Ordering::Relaxed);
    header.version.store(VERSION, Ordering::Relaxed);
    header.width.store(geometry.width as u32, Ordering::Relaxed);
    header
        .height
        .store(geometry.height as u32, Ordering::Relaxed);
    fcntl_add_seals(
        &frames,
        SealFlags::SHRINK
            .union(SealFlags::GROW)
            .union(SealFlags::FUTURE_WRITE)
            .union(SealFlags::SEAL),
    )?;
    Ok((frames, map))
}

/// The listening socket at `path`, open to its owner and, with a `gid`, to that group.
fn listen_on(path: &Path, gid: Option<u32>) -> std::io::Result<OwnedFd> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Only a socket: whatever else lies there is not ours, and bind says so.
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket()) {
        std::fs::remove_file(path)?;
    }
    let listener = socket_with(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC.union(SocketFlags::NONBLOCK),
        None,
    )?;
    bind(&listener, &SocketAddrUnix::new(path)?)?;
    // Nobody can connect before listen, so the rights are final when the first one does.
    chown(path, None, gid)?;
    let mode = if gid.is_some() { 0o660 } else { 0o600 };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    listen(&listener, 4)?;
    Ok(listener)
}

/// The thread behind the socket: it hands the frames out, wakes the reader for each new one and
/// sees it go. The capture thread touches nothing a reader holds.
struct Server {
    listener: OwnedFd,
    stop: Arc<OwnedFd>,
    frames: OwnedFd,
    fresh: Arc<OwnedFd>,
    attached: Arc<AtomicBool>,
    log: LogBudget,
}

/// What woke the server.
#[derive(Debug, Clone, Copy)]
struct Woken {
    stop: bool,
    knock: bool,
    fresh: bool,
    reader: bool,
}

impl Server {
    fn run(mut self) {
        let mut reader: Option<OwnedFd> = None;
        loop {
            let woken = match self.wait(reader.as_ref()) {
                Ok(w) => w,
                Err(e) => {
                    tracing::error!("frame tap: poll: {e}; no reader can attach any more");
                    break;
                }
            };
            if woken.stop {
                break;
            }
            // A reader sends nothing, so any event on its socket is its end.
            if woken.reader {
                reader = None;
                self.attached.store(false, Ordering::Release);
                self.note("the reader is gone");
            }
            if woken.fresh {
                let _ = rustix::io::read(&*self.fresh, &mut [0; 8]);
                if let Some(conn) = &reader {
                    wire::send_wake(conn);
                }
            }
            if woken.knock {
                self.answer(&mut reader);
            }
        }
        self.attached.store(false, Ordering::Release);
    }

    fn wait(&self, reader: Option<&OwnedFd>) -> std::io::Result<Woken> {
        let mut fds = [
            PollFd::new(&*self.stop, PollFlags::IN),
            PollFd::new(&self.listener, PollFlags::IN),
            PollFd::new(&*self.fresh, PollFlags::IN),
            // without a reader its place asks for nothing
            match reader {
                Some(r) => PollFd::new(r, PollFlags::IN),
                None => PollFd::new(&*self.stop, PollFlags::empty()),
            },
        ];
        rustix::io::retry_on_intr(|| poll(&mut fds, None))?;
        let [stop, knock, fresh, reader] = fds.map(|f| !f.revents().is_empty());
        Ok(Woken {
            stop,
            knock,
            fresh,
            reader,
        })
    }

    /// Take the connection that waits: the first one gets the frames, any other one is told the
    /// tap is busy.
    fn answer(&mut self, reader: &mut Option<OwnedFd>) {
        let conn = match accept_with(&self.listener, SocketFlags::CLOEXEC) {
            Ok(c) => c,
            Err(rustix::io::Errno::AGAIN) => return, // it left before we came
            Err(e) => {
                self.note(format_args!("accept: {e}"));
                // the connection still waits, so poll returns at once: do not spin on it
                std::thread::sleep(Duration::from_millis(100));
                return;
            }
        };
        let who = rustix::net::sockopt::socket_peercred(&conn)
            .map(|c| format!("pid {} uid {}", c.pid.as_raw_nonzero(), c.uid.as_raw()))
            .unwrap_or_else(|e| format!("unknown ({e})"));
        if reader.is_some() {
            self.note(format_args!(
                "a second reader ({who}) refused, the tap serves one"
            ));
            let _ = wire::send_busy(&conn);
            return;
        }
        match wire::send_ok(&conn, self.frames.as_fd()) {
            Ok(()) => {
                self.note(format_args!("reader attached ({who})"));
                *reader = Some(conn);
                self.attached.store(true, Ordering::Release);
            }
            Err(e) => self.note(format_args!("handing the frames to {who}: {e}")),
        }
    }

    /// A line for the journal, within the budget: what a reader does sets the rate of these.
    fn note(&mut self, what: impl std::fmt::Display) {
        match self.log.take(Instant::now()) {
            Some(0) => tracing::info!("frame tap: {what}"),
            Some(n) => tracing::info!("frame tap: {what} ({n} lines left out before this one)"),
            None => {}
        }
    }
}
