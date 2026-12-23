//! The thread behind the socket: it answers the readers, wakes them for each new picture and sees
//! them go. The drawing thread touches nothing a reader holds.

use std::os::fd::OwnedFd;
use std::os::unix::fs::{chown, FileTypeExt, PermissionsExt};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::fs::{flock, open, FlockOperation, Mode, OFlags};
use rustix::io::Errno;
use rustix::net::{accept_with, bind, connect, listen, SocketAddrUnix, SocketFlags};

use crate::log_budget::LogBudget;
use crate::reader::socket;
use crate::{wire, Handout, ShareError};

/// How many readers a writer serves; the next one gets [`ShareError::Full`].
pub const MAX_READERS: usize = 16;

/// How long the server leaves a connection it could not take.
const TAKE_AGAIN: Duration = Duration::from_millis(100);

/// A name that is this writer's alone.
#[derive(Debug)]
pub(crate) struct Listening {
    pub listener: OwnedFd,
    /// To be held until the socket's file is removed.
    pub lock: OwnedFd,
}

/// The listening socket at `path`, open to its owner and, with a `gid`, to that group.
///
/// The name belongs to whoever holds the lock on the file beside it (`crew.lock`). The socket alone
/// cannot say it: between its bind and its listen a living writer looks like a dead one, and one
/// that ends could remove the file of the next. The lock file stays, because removing it would
/// let two writers lock two files of one name.
pub(crate) fn listen_on(path: &Path, gid: Option<u32>) -> Result<Listening, ShareError> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // for the owner only: whoever can open it can hold it
    let flags = OFlags::CREATE
        .union(OFlags::RDWR)
        .union(OFlags::CLOEXEC)
        .union(OFlags::NOFOLLOW);
    let lock = open(
        path.with_extension("lock"),
        flags,
        Mode::RUSR.union(Mode::WUSR),
    )?;
    match flock(&lock, FlockOperation::NonBlockingLockExclusive) {
        Err(Errno::WOULDBLOCK) => return Err(ShareError::NameTaken),
        locked => locked?,
    }
    // Only a socket: whatever else lies there is not ours, and bind says so.
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket()) {
        remove_dead(path)?;
    }
    let listener = socket()?;
    let address = SocketAddrUnix::new(path)?;
    bind(&listener, &address)?;
    // Nobody can connect before listen, so the rights are final when the first one does.
    chown(path, None, gid)?;
    let mode = if gid.is_some() { 0o660 } else { 0o600 };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    listen(&listener, MAX_READERS as i32)?;
    Ok(Listening { listener, lock })
}

/// Remove the socket a dead writer left, but not that of a program that listens there without the
/// lock.
fn remove_dead(path: &Path) -> Result<(), ShareError> {
    match connect(socket()?, &SocketAddrUnix::new(path)?) {
        Err(Errno::CONNREFUSED) => Ok(std::fs::remove_file(path)?),
        // answered, its queue is full, or it listens with another type of socket
        Ok(()) | Err(Errno::AGAIN | Errno::PROTOTYPE) => Err(ShareError::NameTaken),
        Err(e) => Err(e.into()),
    }
}

#[derive(Debug)]
pub(crate) struct Server {
    listener: OwnedFd,
    header: OwnedFd,
    handout: Handout,
    stop: Arc<OwnedFd>,
    fresh: Arc<OwnedFd>,
    /// `conns.len()` for the drawing thread.
    readers: Arc<AtomicUsize>,
    conns: Vec<OwnedFd>,
    /// Until then no connection is taken.
    busy_until: Option<Instant>,
    log: LogBudget,
}

/// What woke the server.
#[derive(Debug)]
struct Woken {
    stop: bool,
    knock: bool,
    fresh: bool,
    /// For each of `conns`, whether something happened on it.
    conns: Vec<bool>,
}

impl Server {
    pub fn new(
        listener: OwnedFd,
        header: OwnedFd,
        handout: Handout,
        stop: Arc<OwnedFd>,
        fresh: Arc<OwnedFd>,
        readers: Arc<AtomicUsize>,
    ) -> Self {
        Self {
            listener,
            header,
            handout,
            stop,
            fresh,
            readers,
            conns: Vec::new(),
            busy_until: None,
            log: LogBudget::new(Instant::now()),
        }
    }

    pub fn run(mut self) {
        loop {
            let woken = match self.wait() {
                Ok(w) => w,
                Err(e) => {
                    tracing::error!("card share: poll: {e}; no reader can connect any more");
                    break;
                }
            };
            // A reader sends nothing, so any event on its socket is its end.
            if woken.conns.contains(&true) {
                let mut gone = woken.conns.into_iter();
                self.conns.retain(|_| gone.next() != Some(true));
                self.count();
                self.note(format_args!("a reader is gone, {} left", self.conns.len()));
            }
            if woken.fresh {
                let _ = rustix::io::read(&*self.fresh, &mut [0; 8]);
                for conn in &self.conns {
                    wire::send_wake(conn);
                }
            }
            // only now: the readers still learn of the last picture
            if woken.stop {
                break;
            }
            if woken.knock {
                self.answer();
            }
        }
        self.readers.store(0, Ordering::Release);
    }

    fn count(&self) {
        self.readers.store(self.conns.len(), Ordering::Release);
    }

    fn wait(&mut self) -> std::io::Result<Woken> {
        let left = self
            .busy_until
            .map(|t| t.saturating_duration_since(Instant::now()))
            .filter(|left| !left.is_zero());
        if left.is_none() {
            self.busy_until = None;
        }
        let left = left.and_then(|left| Timespec::try_from(left).ok());
        let mut fds: Vec<PollFd<'_>> = [&*self.stop, &self.listener, &*self.fresh]
            .into_iter()
            .chain(&self.conns)
            .map(|fd| PollFd::new(fd, PollFlags::IN))
            .collect();
        if left.is_some() {
            fds[1] = PollFd::new(&self.listener, PollFlags::empty());
        }
        rustix::io::retry_on_intr(|| poll(&mut fds, left.as_ref()))?;
        let mut happened = fds.iter().map(|f| !f.revents().is_empty());
        let mut next = || happened.next() == Some(true);
        Ok(Woken {
            stop: next(),
            knock: next(),
            fresh: next(),
            conns: happened.collect(),
        })
    }

    /// Take the connection that waits.
    fn answer(&mut self) {
        let conn = match accept_with(&self.listener, SocketFlags::CLOEXEC) {
            Ok(c) => c,
            Err(Errno::AGAIN) => return, // it left before we came
            Err(e) => {
                self.note(format_args!("accept: {e}"));
                // the connection still waits, so poll would return at once: leave it for a while,
                // the readers' wake-ups go on
                self.busy_until = Some(Instant::now() + TAKE_AGAIN);
                return;
            }
        };
        let who = rustix::net::sockopt::socket_peercred(&conn)
            .map(|c| format!("pid {} uid {}", c.pid.as_raw_nonzero(), c.uid.as_raw()))
            .unwrap_or_else(|e| format!("unknown ({e})"));
        if self.conns.len() >= MAX_READERS {
            self.note(format_args!("a reader ({who}) refused, all places taken"));
            let _ = wire::send_full(&conn);
            return;
        }
        match wire::send_ok(&conn, &self.header, &self.handout) {
            Ok(()) => {
                self.conns.push(conn);
                self.count();
                self.note(format_args!("reader {} ({who})", self.conns.len()));
            }
            Err(e) => self.note(format_args!("answering {who}: {e}")),
        }
    }

    /// A line for the journal, within the budget: what a reader does sets the rate of these.
    fn note(&mut self, what: std::fmt::Arguments<'_>) {
        match self.log.take(Instant::now()) {
            Some(0) => tracing::info!("card share: {what}"),
            Some(n) => tracing::info!("card share: {what} ({n} lines left out before this one)"),
            None => {}
        }
    }
}
