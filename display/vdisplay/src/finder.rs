//! The process's one NDI finder (vstack#75): kept for the process's life while the service is
//! on, let go and never made while it is off (off sends nothing to the rig). A listing that
//! began while on finishes, and its finder is then let go. One that belongs to another library than
//! the listing wants (vstack#154) is let go first. Generic over what it keeps, so the rule is tested
//! without an NDI library.

use crate::config::rig::PowerState;
use crate::config::VideoLibrary;
use std::sync::{Mutex, MutexGuard};

pub struct Kept<T> {
    /// Held over a whole use: one listing at a time, never two finders.
    busy: Mutex<()>,
    /// On/off and the kept one, only ever held for a moment (never over a use), so an on/off
    /// never waits for a listing and both are changed in one step.
    state: Mutex<State<T>>,
}

struct State<T> {
    off: bool,
    slot: Option<(VideoLibrary, T)>,
}

impl<T> Default for Kept<T> {
    fn default() -> Self {
        Self::new()
    }
}

fn lock<X>(m: &Mutex<X>) -> MutexGuard<'_, X> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl<T> Kept<T> {
    pub const fn new() -> Self {
        Self {
            busy: Mutex::new(()),
            state: Mutex::new(State {
                off: false,
                slot: None,
            }),
        }
    }

    /// An on/off applied: off lets the kept one go and makes none. Never waits for a use: a
    /// use takes the finder out while it runs and puts it back only if the service is still
    /// on when it ends (vstack#75 review).
    pub fn set_power(&self, power: PowerState) {
        let gone = {
            let mut st = lock(&self.state);
            st.off = power == PowerState::Off;
            if st.off {
                st.slot.take()
            } else {
                None
            }
        };
        drop(gone);
    }

    /// Use the kept one of the library that `library` gives, made by `make` first when there is none
    /// (`use_` is told it is new); while off, an error and nothing made or asked for. Uses run one
    /// at a time (a use that comes meanwhile waits for the one running); an off during a use lets
    /// the finder go when the use ends.
    pub fn with<R>(
        &self,
        library: impl FnOnce() -> VideoLibrary,
        make: impl FnOnce() -> Result<T, String>,
        use_: impl FnOnce(&mut T, bool) -> R,
    ) -> Result<R, String> {
        let _busy = lock(&self.busy);
        let kept = {
            let mut st = lock(&self.state);
            if st.off {
                return Err("ndi: the service is off, no NDI listing".into());
            }
            st.slot.take()
        };
        let library = library();
        let kept = kept.filter(|(of, _)| *of == library);
        let new = kept.is_none();
        let mut f = match kept {
            Some((_, f)) => f,
            None => make()?,
        };
        let out = use_(&mut f, new);
        let mut st = lock(&self.state);
        if !st.off {
            st.slot = Some((library, f));
        }
        drop(st);
        Ok(out)
    }

    /// Whether one is kept now (not counting one a use holds).
    pub fn is_kept(&self) -> bool {
        lock(&self.state).slot.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;
    use std::sync::Arc;
    use std::time::Duration;
    use VideoLibrary::{Nstack, Sdk};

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
        assert_eq!(k.with(|| Sdk, make, |_, new| new), Ok(true));
        assert_eq!(k.with(|| Sdk, make, |_, new| new), Ok(false), "kept");
        assert_eq!(made.get(), 1);
        k.set_power(PowerState::On);
        assert!(k.is_kept(), "on keeps it");
        k.set_power(PowerState::Off);
        assert!(!k.is_kept());
        assert_eq!(dropped.load(Ordering::SeqCst), 1, "let go");
        let e = k.with(|| Sdk, make, |_, _| ()).unwrap_err();
        assert!(e.contains("off"), "{e}");
        assert_eq!(made.get(), 1, "none made while off");
        k.set_power(PowerState::On);
        assert_eq!(
            k.with(|| Sdk, make, |_, new| new),
            Ok(true),
            "made anew once on"
        );
        assert_eq!(made.get(), 2);
        // an off during a use never waits for it, and the use lets the finder go when it ends
        k.with(
            || Sdk,
            make,
            |_, _| {
                k.set_power(PowerState::Off);
            },
        )
        .unwrap();
        assert!(!k.is_kept(), "let go after the use");
        assert_eq!(dropped.load(Ordering::SeqCst), 2);
        k.set_power(PowerState::On);
        // off then on during a use: kept, the service is on when the use ends
        k.with(
            || Sdk,
            make,
            |_, _| {
                k.set_power(PowerState::Off);
                k.set_power(PowerState::On);
            },
        )
        .unwrap();
        assert!(k.is_kept(), "kept while on");
        assert_eq!(dropped.load(Ordering::SeqCst), 2);
        // a use on another thread: an off never waits for it (bounded waits: a hang fails)
        let k = Arc::new(k);
        let (in_use, started) = std::sync::mpsc::channel();
        let (release, go) = std::sync::mpsc::channel::<()>();
        let t = {
            let k = k.clone();
            std::thread::spawn(move || {
                k.with(
                    || Sdk,
                    || Err("made anew: it was kept".to_string()),
                    |_, _| {
                        in_use.send(()).unwrap();
                        go.recv_timeout(Duration::from_secs(5)).unwrap();
                    },
                )
            })
        };
        started
            .recv_timeout(Duration::from_secs(5))
            .expect("the use started");
        let (done, off_done) = std::sync::mpsc::channel();
        {
            let k = k.clone();
            std::thread::spawn(move || {
                k.set_power(PowerState::Off);
                done.send(()).unwrap();
            });
        }
        off_done
            .recv_timeout(Duration::from_secs(5))
            .expect("an off never waits for a use");
        release.send(()).unwrap();
        t.join().unwrap().unwrap();
        assert!(!k.is_kept());
        assert_eq!(
            dropped.load(Ordering::SeqCst),
            3,
            "let go when the use ended"
        );
        // a failed make keeps none
        let k2: Kept<Finder> = Kept::default();
        assert_eq!(
            k2.with(|| Sdk, || Err("ndi: no sdk".into()), |_, _| ()),
            Err("ndi: no sdk".into())
        );
        assert!(!k2.is_kept());
    }

    #[test]
    fn a_listing_of_another_library_lets_the_finder_of_the_one_before_go_first() {
        let dropped = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let k: Kept<Finder> = Kept::new();
        let make = |gone| {
            let dropped = dropped.clone();
            move || {
                assert_eq!(dropped.load(Ordering::SeqCst), gone, "let go before");
                Ok(Finder(dropped))
            }
        };
        assert_eq!(k.with(|| Sdk, make(0), |_, new| new), Ok(true));
        assert_eq!(k.with(|| Nstack, make(1), |_, new| new), Ok(true));
        assert_eq!(k.with(|| Nstack, make(1), |_, new| new), Ok(false), "kept");
        assert_eq!(k.with(|| Sdk, make(2), |_, new| new), Ok(true));
    }

    /// A use that panics drops the finder: none is kept and the next use makes one anew.
    #[test]
    fn a_use_that_panics_lets_the_finder_go_and_the_next_makes_one() {
        let dropped = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let k: Kept<Finder> = Kept::new();
        let make = || Ok(Finder(dropped.clone()));
        k.with(|| Sdk, make, |_, _| ()).unwrap();
        let hit = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            k.with(|| Sdk, make, |_, _| panic!("listing failed"))
        }));
        assert!(hit.is_err());
        assert!(!k.is_kept());
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
        assert_eq!(k.with(|| Sdk, make, |_, new| new), Ok(true), "made anew");
    }
}
