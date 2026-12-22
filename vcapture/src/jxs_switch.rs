//! vstack#126 -- the camera's JPEG XS link while its target may change.
//!
//! The capture (or burn) thread holds a [`JxsFeed`] and offers each frame; the config API holds the
//! [`JxsSwitch`] and replaces the link behind it. The link sits in a mutex the offering side only
//! ever `try_lock`s: the switch holds it for one move, so the worst case is one frame that skips
//! JPEG XS, never a wait. Closing the old link (it joins its threads) and starting the new one (it
//! resolves a name, and allocates its pictures) run on the `jxs-switch` thread, the old one first:
//! two encoders never share the cores. Changes run one after another, so one that corrects a
//! mistyped host waits for that host's name lookup to end.
//!
//! vstack#134: a link's thread that outlasts its close (an encoder call that hangs, a name lookup)
//! is kept, and the `jxs-switch` thread ends only after it: [`JxsSwitch::close`].

use crate::camera_config::JxsTarget;
use crate::jxs_link::SendWindow;
use crate::jxs_send::{JxsFrame, JxsLink};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;

/// Starts the link of one config (`None` = off or refused, logged there).
pub type StartLink = Box<dyn Fn(&JxsTarget) -> Option<JxsLink> + Send>;

#[derive(Default)]
struct Slot {
    link: Option<JxsLink>,
    /// Which change the slot is on: a link started for an earlier one is never put in.
    change: u64,
    /// The capture ended: nothing is put in any more.
    closed: bool,
    /// Threads of closed links that still ran.
    left: Vec<JoinHandle<()>>,
}

type Shared = Arc<Mutex<Slot>>;

fn lock(slot: &Shared) -> MutexGuard<'_, Slot> {
    slot.lock().unwrap_or_else(|e| e.into_inner())
}

/// Close `link` outside the slot's lock (it may take 2 s) and keep what still runs of it.
fn close(slot: &Shared, link: Option<JxsLink>) {
    let still = link.map_or_else(Vec::new, JxsLink::close);
    let mut slot = lock(slot);
    slot.left.retain(|t| !t.is_finished());
    slot.left.extend(still);
}

struct Change {
    old: Option<JxsLink>,
    to: JxsTarget,
    change: u64,
}

/// The side that replaces the link.
pub struct JxsSwitch {
    slot: Shared,
    changes: mpsc::Sender<Change>,
    thread: JoinHandle<()>,
}

/// The side that offers the frames. Dropping it closes the link.
pub struct JxsFeed {
    slot: Shared,
}

/// Start the link of `first` here and the thread that later changes run on.
pub fn start(first: &JxsTarget, start: StartLink) -> std::io::Result<(JxsSwitch, JxsFeed)> {
    let slot: Shared = Arc::new(Mutex::new(Slot {
        link: start(first),
        ..Slot::default()
    }));
    let (changes, rx) = mpsc::channel::<Change>();
    let of_thread = slot.clone();
    let thread = std::thread::Builder::new()
        .name("jxs-switch".into())
        .spawn(move || {
            // the unit starts the process on the capture core: neither this thread nor the
            // encoder threads it starts belong there
            crate::affinity::pin_off_capture_core("jxs-switch");
            for c in rx {
                close(&of_thread, c.old);
                {
                    let slot = lock(&of_thread);
                    if slot.change != c.change || slot.closed {
                        continue; // a newer change waits behind this one, or the capture ended
                    }
                }
                let link = start(&c.to);
                let mut slot = lock(&of_thread);
                if slot.change == c.change && !slot.closed {
                    slot.link = link;
                } else {
                    drop(slot);
                    close(&of_thread, link);
                }
            }
            let left = std::mem::take(&mut lock(&of_thread).left);
            for thread in left {
                let _ = thread.join();
            }
        })?;
    let feed = JxsFeed { slot: slot.clone() };
    Ok((
        JxsSwitch {
            slot,
            changes,
            thread,
        },
        feed,
    ))
}

impl JxsSwitch {
    /// No change follows: the thread that ends once every link of this switch is all gone. Drop
    /// the [`JxsFeed`] first.
    pub fn close(self) -> JoinHandle<()> {
        self.thread
    }

    /// Take the running link away and have the one of `to` started. `detached` runs once no frame
    /// or window of the old link can follow (the counters start anew there): keep it short, the
    /// slot is held.
    pub fn change(&self, to: &JxsTarget, detached: impl FnOnce()) {
        let mut slot = lock(&self.slot);
        slot.change += 1;
        let c = Change {
            old: slot.link.take(),
            to: to.clone(),
            change: slot.change,
        };
        detached();
        drop(slot);
        if self.changes.send(c).is_err() {
            tracing::error!("jxs send: the jxs-switch thread is gone -- the JPEG XS link stays off (vstack#126)");
        }
    }
}

impl JxsFeed {
    /// Offer the frame to the link ([`JxsLink::offer`]); without one, or in the moment it is
    /// replaced, the frame is skipped. Never waits.
    pub fn offer(&self, frame: &JxsFrame<'_>) {
        if let Ok(slot) = self.slot.try_lock() {
            if let Some(link) = slot.link.as_ref() {
                link.offer(frame);
            }
        }
    }

    /// Hand `note` the connected link's newest unread window (`None` = none since the last call).
    /// It runs inside the slot, so a window of the old link never lands after a change.
    pub fn poll(&self, note: impl FnOnce(Option<(u64, SendWindow)>)) {
        if let Ok(slot) = self.slot.try_lock() {
            if let Some(h) = slot.link.as_ref().and_then(|l| l.handoff()) {
                note(h.take_window());
            }
        }
    }
}

impl Drop for JxsFeed {
    fn drop(&mut self) {
        let mut slot = lock(&self.slot);
        slot.closed = true;
        let link = slot.link.take();
        drop(slot);
        close(&self.slot, link);
    }
}
