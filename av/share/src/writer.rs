//! The writer's side: the drawing thread goes round the slots, a thread of its own serves the
//! socket.

use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use rustix::event::{eventfd, EventfdFlags};

use crate::server::{listen_on, Listening, Server};
use crate::slots::{PictureInfo, Ring};
use crate::{header, Handout, ShareError, ShareName, ShareSpec};

/// The writing end. One per name.
#[derive(Debug)]
pub struct ShareWriter {
    ring: Ring,
    /// Tells the socket's thread of a new picture. Never handed to a reader: the status flags of a
    /// descriptor passed over a socket are shared, so a reader that cleared O_NONBLOCK and filled
    /// the counter would hold the writer here for good.
    fresh: Arc<OwnedFd>,
    readers: Arc<AtomicUsize>,
    stop: Arc<OwnedFd>,
    server: Option<JoinHandle<()>>,
    name: ShareName,
    /// The name is this writer's until here, after [`Drop`] removed the socket.
    _lock: OwnedFd,
}

impl ShareWriter {
    /// Make the header for `spec` and listen under `name` (the socket's directory is made if
    /// missing, a socket a dead writer left there is replaced, a living writer's is not:
    /// [`ShareError::NameTaken`]; a lock file beside the socket tells them apart and stays there). Each reader gets `handout`. `gid`: the group that may connect
    /// beside the owner; `None` = the owner only.
    pub fn bind(
        name: &ShareName,
        spec: &ShareSpec,
        handout: Handout,
        gid: Option<u32>,
    ) -> Result<Self, ShareError> {
        handout.check()?;
        let (header, map) = header::create(spec)?;
        let flags = EventfdFlags::CLOEXEC.union(EventfdFlags::NONBLOCK);
        let fresh = Arc::new(eventfd(0, flags)?);
        let stop = Arc::new(eventfd(0, flags)?);
        let readers = Arc::new(AtomicUsize::new(0));
        let Listening { listener, lock } = listen_on(name.socket(), gid)?;
        let server = Server::new(
            listener,
            header,
            handout,
            Arc::clone(&stop),
            Arc::clone(&fresh),
            Arc::clone(&readers),
        );
        let server = std::thread::Builder::new()
            .name("card-share".into())
            .spawn(move || server.run())?;
        Ok(Self {
            ring: Ring::new(map, spec.slots),
            fresh,
            readers,
            stop,
            server: Some(server),
            name: name.clone(),
            _lock: lock,
        })
    }

    /// How many readers are connected, one atomic load: a picture that costs work can be drawn only
    /// while somebody takes it.
    pub fn readers(&self) -> usize {
        self.readers.load(Ordering::Acquire)
    }

    /// The slot for the next picture, never the one published last. From here on no reader takes
    /// what was in it. Call it before the card gets any work that writes the slot. Without a
    /// [`ShareWriter::commit`] in between it gives the same slot again.
    ///
    /// Never waits and never allocates. That the card is done with the writer's own earlier work on
    /// this slot is the writer's to see.
    pub fn begin(&mut self) -> usize {
        self.ring.begin()
    }

    /// Offer the picture in `slot`, the one [`ShareWriter::begin`] gave last, and wake the readers;
    /// gives the picture's number. Call it once the card has the work: a reader waits for
    /// [`PictureInfo::timeline_value`] itself.
    ///
    /// Never waits and never allocates. It fails only for what the writer passed, never because of
    /// a reader, and then the slot stays begun.
    pub fn commit(&mut self, slot: usize, info: PictureInfo) -> Result<u64, ShareError> {
        let number = self.ring.commit(slot, info)?;
        // a full counter is no error: the thread has not read it yet
        let _ = rustix::io::write(&*self.fresh, &1u64.to_ne_bytes());
        Ok(number)
    }
}

impl Drop for ShareWriter {
    fn drop(&mut self) {
        let _ = rustix::io::write(&*self.stop, &1u64.to_ne_bytes());
        if let Some(t) = self.server.take() {
            let _ = t.join();
        }
        let socket = self.name.socket();
        if let Err(e) = std::fs::remove_file(socket) {
            tracing::warn!("card share: removing {}: {e}", socket.display());
        }
    }
}
