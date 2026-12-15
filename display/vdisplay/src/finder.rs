//! The process's one NDI finder (vstack#75): kept for the process's life while the service is
//! on, let go and never made while it is off (off sends nothing to the rig). Generic over what
//! it keeps, so the rule is tested without the NDI SDK.

use crate::config::rig::PowerState;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

pub struct Kept<T> {
    off: AtomicBool,
    slot: Mutex<Option<T>>,
}

impl<T> Default for Kept<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Kept<T> {
    pub const fn new() -> Self {
        Self {
            off: AtomicBool::new(false),
            slot: Mutex::new(None),
        }
    }

    /// An on/off applied: off lets the kept one go and makes none. Never waits: while a use
    /// holds it, that use lets it go when it ends (it checks the flag after its unlock, and this
    /// sets the flag before its try), so the changes run in the caller's order (vstack#75
    /// review).
    pub fn set_power(&self, power: PowerState) {
        let off = power == PowerState::Off;
        self.off.store(off, Ordering::SeqCst);
        if off {
            let gone = match self.slot.try_lock() {
                Ok(mut slot) => slot.take(),
                Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner().take(),
                Err(std::sync::TryLockError::WouldBlock) => None,
            };
            drop(gone);
        }
    }

    /// Use the kept one, made by `make` first when there is none (`use_` is told it is new);
    /// while off, an error and nothing made. The lock is held over the use: a use that comes
    /// meanwhile waits for it.
    pub fn with<R>(
        &self,
        make: impl FnOnce() -> Result<T, String>,
        use_: impl FnOnce(&mut T, bool) -> R,
    ) -> Result<R, String> {
        let out = {
            let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
            if self.off.load(Ordering::SeqCst) {
                return Err("ndi: the service is off, no NDI listing".into());
            }
            let new = slot.is_none();
            if new {
                *slot = Some(make()?);
            }
            use_(slot.as_mut().expect("set above"), new)
        };
        // an off that came during the use could not take it: let it go now
        if self.off.load(Ordering::SeqCst) {
            let gone = self.slot.lock().unwrap_or_else(|e| e.into_inner()).take();
            drop(gone);
        }
        Ok(out)
    }

    /// Whether one is kept now.
    pub fn is_kept(&self) -> bool {
        self.slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// Counts its drops.
    struct Finder(Arc<std::sync::atomic::AtomicUsize>);
    impl Drop for Finder {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn one_is_made_once_kept_while_on_and_let_go_and_never_made_while_off() {
        let dropped = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let k: Kept<Finder> = Kept::new();
        let made = std::cell::Cell::new(0);
        let make = || {
            made.set(made.get() + 1);
            Ok(Finder(dropped.clone()))
        };
        assert_eq!(k.with(make, |_, new| new), Ok(true));
        assert_eq!(k.with(make, |_, new| new), Ok(false), "kept");
        assert_eq!(made.get(), 1);
        k.set_power(PowerState::On);
        assert!(k.is_kept(), "on keeps it");
        k.set_power(PowerState::Off);
        assert!(!k.is_kept());
        assert_eq!(dropped.load(Ordering::SeqCst), 1, "let go");
        let e = k.with(make, |_, _| ()).unwrap_err();
        assert!(e.contains("off"), "{e}");
        assert_eq!(made.get(), 1, "none made while off");
        k.set_power(PowerState::On);
        assert_eq!(k.with(make, |_, new| new), Ok(true), "made anew once on");
        assert_eq!(made.get(), 2);
        // an off during a use never waits for it, and the use lets the finder go when it ends
        k.with(make, |_, _| {
            k.set_power(PowerState::Off);
        })
        .unwrap();
        assert!(!k.is_kept(), "let go after the use");
        assert_eq!(dropped.load(Ordering::SeqCst), 2);
        k.set_power(PowerState::On);
        // a failed make keeps none
        let k2: Kept<Finder> = Kept::default();
        assert_eq!(
            k2.with(|| Err("ndi: no sdk".into()), |_, _| ()),
            Err("ndi: no sdk".into())
        );
        assert!(!k2.is_kept());
    }
}
