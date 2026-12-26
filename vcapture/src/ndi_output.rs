//! vstack#173 -- a camera's NDI output on or off while it runs, by the config (`ndi.output`).
//!
//! A picture that nobody receives still costs three passes over it: the capture thread's copy for the
//! hand-off, YUYV to UYVY, and the copy that the library keeps for a receiver that comes. Off, there is
//! no sender, its name is not in the network, and the hand-off takes no frame
//! ([`crate::ndi_send_thread`]). The `ndi-send` thread owns it and follows the config between two frames.

use std::time::{Duration, Instant};

/// How long after a sender that could not be opened the next try comes.
pub const TRY_AGAIN: Duration = Duration::from_secs(2);

/// The camera's NDI sender while the output is on.
#[derive(Debug)]
pub struct NdiOutput<S> {
    sender: Option<S>,
    /// The output is on and could not be opened: not tried before.
    again_at: Option<Instant>,
}

/// What [`NdiOutput::follow`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum Change<E> {
    On,
    Off,
    /// On, but the sender could not be opened: tried again after [`TRY_AGAIN`].
    Failed(E),
}

impl<S> NdiOutput<S> {
    /// `sender`: the one of the start, `None` = the output is off.
    pub fn new(sender: Option<S>) -> Self {
        Self {
            sender,
            again_at: None,
        }
    }

    pub fn sender(&mut self) -> Option<&mut S> {
        self.sender.as_mut()
    }

    /// Between two frames: ends the sender once the config wants the output off, opens one once it
    /// wants it on. `None` = nothing to do.
    pub fn follow<E>(
        &mut self,
        on: bool,
        now: Instant,
        open: impl FnOnce() -> Result<S, E>,
    ) -> Option<Change<E>> {
        if !on {
            let tried = self.again_at.take().is_some();
            return (self.sender.take().is_some() || tried).then_some(Change::Off);
        }
        if self.sender.is_some() || self.again_at.is_some_and(|at| now < at) {
            return None;
        }
        Some(match open() {
            Ok(sender) => {
                self.sender = Some(sender);
                Change::On
            }
            Err(e) => {
                self.again_at = Some(now + TRY_AGAIN);
                Change::Failed(e)
            }
        })
    }
}

/// Finds the report windows in which the output was off for a part. They say nothing about what NDI
/// sends: it may have come back in the last moment.
#[derive(Debug)]
pub struct OffWindows {
    on_at_the_last: bool,
}

impl OffWindows {
    pub fn new(on: bool) -> Self {
        Self { on_at_the_last: on }
    }

    /// At the end of a window: whether the output is not `on`, or was not at the end of the one before.
    pub fn was_off(&mut self, on: bool) -> bool {
        !(std::mem::replace(&mut self.on_at_the_last, on) && on)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    /// A sender that counts its end.
    #[derive(Debug)]
    struct Sender(Arc<AtomicU32>);
    impl Drop for Sender {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn the_sender_goes_with_the_output_and_comes_back_with_it() {
        let ended = Arc::new(AtomicU32::new(0));
        let sender = || Ok::<_, String>(Sender(Arc::clone(&ended)));
        let none = || -> Result<Sender, String> { panic!("nothing to open") };
        let now = Instant::now();
        let mut o = NdiOutput::new(sender().ok());
        assert_eq!(o.follow(true, now, none), None, "it sends already");
        assert!(o.sender().is_some());
        assert_eq!(o.follow(false, now, none), Some(Change::Off));
        assert_eq!(ended.load(Ordering::SeqCst), 1, "the source is gone");
        assert!(o.sender().is_none());
        assert_eq!(o.follow(false, now, none), None, "said once");
        assert_eq!(o.follow(true, now, sender), Some(Change::On));
        assert!(o.sender().is_some());
        assert_eq!(o.follow(true, now, none), None);
        assert_eq!(ended.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_camera_that_starts_with_the_output_off_opens_nothing() {
        let mut o = NdiOutput::<()>::new(None);
        let none = || -> Result<(), String> { panic!("off") };
        assert_eq!(o.follow(false, Instant::now(), none), None);
        assert!(o.sender().is_none());
    }

    #[test]
    fn a_sender_that_cannot_be_opened_is_tried_again_in_a_while() {
        let mut o = NdiOutput::new(None);
        let now = Instant::now();
        let fails = || Err::<(), _>("no library");
        let none = || -> Result<(), &str> { panic!("too early") };
        assert_eq!(
            o.follow(true, now, fails),
            Some(Change::Failed("no library"))
        );
        assert!(o.sender().is_none());
        let early = now + TRY_AGAIN - Duration::from_millis(1);
        assert_eq!(o.follow(true, early, none), None);
        // switched off and on: at once
        assert_eq!(o.follow(false, early, none), Some(Change::Off));
        assert_eq!(o.follow(false, early, none), None, "said once");
        assert_eq!(
            o.follow(true, early, fails),
            Some(Change::Failed("no library"))
        );
        let there = || Ok::<_, &str>(());
        assert_eq!(o.follow(true, early + TRY_AGAIN, there), Some(Change::On));
        assert!(o.sender().is_some());
    }

    #[test]
    fn a_window_with_the_output_off_for_a_part_is_found() {
        let mut w = OffWindows::new(true);
        assert!(!w.was_off(true));
        assert!(w.was_off(false), "switched off in it");
        assert!(w.was_off(false));
        assert!(w.was_off(true), "switched on in it");
        assert!(!w.was_off(true));
        assert!(OffWindows::new(false).was_off(true));
    }
}
