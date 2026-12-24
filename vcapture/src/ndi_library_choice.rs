//! vstack#154 -- which library the camera's NDI goes out with: what the config wants, what sends now,
//! and why it is not the same. Shared by the settings' API, the thread that owns the NDI sender and
//! the status. Pure: the sender comes in as closures.

use crate::camera_config::SenderLibrary;
use std::fmt::Display;
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

/// How long a library other than the SDK may take for the camera's sender at the start, which the
/// capture and JPEG XS wait for. It takes well under a second.
const START_LIMIT: Duration = Duration::from_secs(5);

#[derive(Debug, Default)]
struct State {
    wanted: SenderLibrary,
    /// What sends now, `None` before the first sender.
    sends: Option<SenderLibrary>,
    /// Why `wanted` does not send although it was tried.
    refused: Option<String>,
}

#[derive(Debug, Default)]
pub struct NdiLibraryChoice(Mutex<State>);

impl NdiLibraryChoice {
    pub fn new(wanted: SenderLibrary) -> Self {
        Self(Mutex::new(State {
            wanted,
            ..State::default()
        }))
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The config's choice from now on. One that was refused is tried again when it is chosen anew, as
    /// it is at the camera's next start: its file may be there by then.
    pub fn want(&self, library: SenderLibrary) {
        let mut s = self.lock();
        s.wanted = library;
        s.refused = None;
    }

    /// The camera is off: nothing sends, and the next start tries what is wanted.
    pub fn stopped(&self) {
        let mut s = self.lock();
        (s.sends, s.refused) = (None, None);
    }

    /// The camera starts: a sender of the wanted library, or of the NDI SDK when that cannot be used,
    /// so a missing file never costs the camera its NDI, and a library that hangs neither the
    /// capture nor JPEG XS: the wedge check restarts vcapture into the same choice.
    pub fn open<S: Send + 'static, E: Display + Send + 'static>(
        &self,
        open: impl Fn(SenderLibrary) -> Result<S, E> + Clone + Send + 'static,
    ) -> Result<S, E> {
        let wanted = self.lock().wanted;
        let refused = if wanted == SenderLibrary::Sdk {
            None
        } else {
            let other = open.clone();
            match in_time(move || other(wanted)) {
                Ok(sender) => {
                    self.note(wanted, wanted, None);
                    return Ok(sender);
                }
                refused => refused.err(),
            }
        };
        let sender = open(SenderLibrary::Sdk)?;
        self.note(wanted, SenderLibrary::Sdk, refused);
        Ok(sender)
    }

    /// Between two frames: when the config wants another library than the one that sends, `change`
    /// goes over to it, or fails and leaves the old one in use. Tried once for each choice.
    /// Gives what was tried and how it went, for the log.
    pub fn follow<E: Display>(
        &self,
        change: impl FnOnce(SenderLibrary) -> Result<(), E>,
    ) -> Option<(SenderLibrary, Result<(), E>)> {
        let (wanted, sends) = {
            let s = self.lock();
            let sends = s.sends.filter(|sends| *sends != s.wanted)?;
            if s.refused.is_some() {
                return None;
            }
            (s.wanted, sends)
        };
        // not under the lock: this ends one sender and starts another
        let done = change(wanted);
        match &done {
            Ok(()) => self.note(wanted, wanted, None),
            Err(e) => self.note(wanted, sends, Some(format!("{e:#}"))),
        }
        Some((wanted, done))
    }

    /// `tried` ended with `sends`. The refusal counts only while the config still wants what was tried.
    fn note(&self, tried: SenderLibrary, sends: SenderLibrary, refused: Option<String>) {
        let mut s = self.lock();
        s.sends = Some(sends);
        if s.wanted == tried {
            s.refused = refused;
        }
    }

    /// What sends, and why it is not what the config wants.
    pub fn now(&self) -> (Option<SenderLibrary>, Option<String>) {
        let s = self.lock();
        let why = s.refused.as_ref();
        (
            s.sends,
            why.map(|e| format!("{} cannot be used: {e}", s.wanted.name())),
        )
    }
}

/// What `start` made within [`START_LIMIT`], or why there is nothing. It runs on a thread of its own,
/// which has the cores and the nice of the caller. One that hangs stays behind; a sender it makes too
/// late ends at once.
fn in_time<S: Send + 'static, E: Display + Send + 'static>(
    start: impl FnOnce() -> Result<S, E> + Send + 'static,
) -> Result<S, String> {
    let (tx, rx) = channel();
    let thread = std::thread::Builder::new().name("ndi-start".into());
    thread
        .spawn(move || tx.send(start()))
        .map_err(|e| format!("no thread for its start: {e}"))?;
    match rx.recv_timeout(START_LIMIT) {
        Ok(started) => started.map_err(|e| format!("{e:#}")),
        Err(RecvTimeoutError::Timeout) => Err(format!(
            "it did not start within {} s",
            START_LIMIT.as_secs()
        )),
        Err(RecvTimeoutError::Disconnected) => Err("it panicked at its start".into()),
    }
}

/// The config's word for a library, for `av-ndi`.
#[cfg(target_os = "linux")]
impl From<SenderLibrary> for av_ndi::ndi::NdiLibrary {
    fn from(library: SenderLibrary) -> Self {
        match library {
            SenderLibrary::Sdk => Self::Sdk,
            SenderLibrary::Nstack => Self::Nstack,
        }
    }
}

/// How the thread runs that makes the camera's first NDI sender: its cores and its nice. The threads
/// that a library starts take both over.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone)]
pub struct AtTheStart {
    cores: Vec<usize>,
    nice: libc::c_int,
}

#[cfg(target_os = "linux")]
impl AtTheStart {
    pub fn this_thread() -> Self {
        Self {
            cores: crate::affinity::current_thread_cores().unwrap_or_default(),
            // SAFETY: a read of the calling thread's own nice
            nice: unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) },
        }
    }

    /// Runs `change` as that thread did, while the caller waits. Without the realtime priority of the
    /// `ndi-send` thread, loading a library holds up no JPEG XS thread.
    pub fn run<T: Send>(&self, change: impl FnOnce() -> T + Send) -> T {
        let thread = std::thread::scope(|s| {
            s.spawn(|| {
                crate::affinity::pin_current_thread_to(&self.cores);
                // a thread of a realtime one begins with nice 0
                if let Err(e) = crate::affinity::set_current_thread_nice(self.nice) {
                    tracing::warn!("NDI library change: {e}");
                }
                change()
            })
            .join()
        });
        thread.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SenderLibrary::{Nstack, Sdk};

    #[cfg(target_os = "linux")]
    #[test]
    fn a_change_runs_as_the_thread_of_the_start() {
        use crate::affinity::{current_thread_cores, pin_current_thread_to};
        let nice = || unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
        let cores = current_thread_cores().unwrap();
        // a thread may only raise its nice, and the tests may run at a high one
        let raised = (nice() + 2).min(19);
        let start = std::thread::spawn(move || {
            crate::affinity::set_current_thread_nice(raised).unwrap();
            AtTheStart::this_thread()
        });
        let start = start.join().unwrap();
        let one = vec![cores[0]];
        assert!(pin_current_thread_to(&one));
        assert_eq!(
            start.run(|| (current_thread_cores(), nice())),
            (Some(cores), raised)
        );
        assert_eq!(
            current_thread_cores(),
            Some(one),
            "the caller stays where it is"
        );
        let library = |l: SenderLibrary| av_ndi::ndi::NdiLibrary::from(l);
        assert_eq!(library(Sdk), av_ndi::ndi::NdiLibrary::Sdk);
        assert_eq!(library(Nstack), av_ndi::ndi::NdiLibrary::Nstack);
    }

    /// Opens or changes to a library that is on the box.
    fn there(library: SenderLibrary) -> Result<SenderLibrary, String> {
        Ok(library)
    }

    /// The same on a box without nstack's file.
    fn without_nstack(library: SenderLibrary) -> Result<SenderLibrary, String> {
        match library {
            Sdk => Ok(Sdk),
            Nstack => Err("no file".into()),
        }
    }

    fn changed(c: &NdiLibraryChoice) -> Option<(SenderLibrary, Result<(), String>)> {
        c.follow(|l| there(l).map(drop))
    }

    #[test]
    fn a_camera_starts_with_what_the_config_wants() {
        for library in [Sdk, Nstack] {
            let c = NdiLibraryChoice::new(library);
            assert_eq!(c.now(), (None, None), "no sender yet");
            assert_eq!(changed(&c), None, "nothing to change yet");
            assert_eq!(c.open(there), Ok(library));
            assert_eq!(c.now(), (Some(library), None));
            assert_eq!(changed(&c), None);
        }
    }

    #[test]
    fn a_missing_file_does_not_cost_the_camera_its_ndi() {
        let c = NdiLibraryChoice::new(Nstack);
        assert_eq!(c.open(without_nstack), Ok(Sdk));
        let why = "nstack cannot be used: no file".to_string();
        assert_eq!(c.now(), (Some(Sdk), Some(why.clone())));
        assert_eq!(changed(&c), None, "tried once");
        // set again: the file may be there now
        c.want(Nstack);
        assert_eq!(changed(&c), Some((Nstack, Ok(()))));
        assert_eq!(c.now(), (Some(Nstack), None));
        // without the SDK there is no NDI at all
        let c = NdiLibraryChoice::new(Sdk);
        let (tried, order) = channel();
        let no = move |l| {
            tried.send(l).unwrap();
            Err::<(), _>("no SDK")
        };
        assert_eq!(c.open(no), Err("no SDK"));
        assert_eq!(order.iter().collect::<Vec<_>>(), [Sdk], "once");
        assert_eq!(c.now(), (None, None));
    }

    /// Review of v1.9.43: the wedge check restarts a camera whose library hangs, and the saved choice
    /// then hung the start before the capture, with the JPEG XS link.
    #[test]
    fn a_library_that_never_starts_does_not_hold_up_the_camera() {
        let hangs = |library| match library {
            Sdk => Ok::<_, String>(Sdk),
            Nstack => loop {
                std::thread::park();
            },
        };
        let panics = |library| match library {
            Sdk => Ok::<_, String>(Sdk),
            Nstack => panic!("a library that panics at its start"),
        };
        let opened = |open: fn(SenderLibrary) -> Result<SenderLibrary, String>| {
            let c = std::sync::Arc::new(NdiLibraryChoice::new(Nstack));
            let (camera, (tx, rx)) = (c.clone(), std::sync::mpsc::channel());
            std::thread::spawn(move || tx.send(camera.open(open)));
            let sends = rx.recv_timeout(std::time::Duration::from_secs(20));
            (sends, c.now())
        };
        let refused = |why: &str| {
            let why = format!("nstack cannot be used: {why}");
            (Ok(Ok(Sdk)), (Some(Sdk), Some(why)))
        };
        assert_eq!(opened(hangs), refused("it did not start within 5 s"));
        assert_eq!(opened(panics), refused("it panicked at its start"));
    }

    #[test]
    fn a_change_is_made_once_and_a_failed_one_leaves_the_old_library() {
        let c = NdiLibraryChoice::new(Sdk);
        c.open(there).unwrap();
        c.want(Nstack);
        let tried = c.follow(|l| without_nstack(l).map(drop));
        assert_eq!(tried, Some((Nstack, Err("no file".into()))));
        let why = "nstack cannot be used: no file".to_string();
        assert_eq!(c.now(), (Some(Sdk), Some(why)));
        assert_eq!(changed(&c), None);
        // back to what sends: nothing to do, nothing wrong any more
        c.want(Sdk);
        assert_eq!(c.now(), (Some(Sdk), None));
        assert_eq!(changed(&c), None);
    }

    /// The config changes while the sender does: what was tried says nothing about the new choice.
    #[test]
    fn a_choice_made_during_a_change_is_followed_next() {
        let c = NdiLibraryChoice::new(Sdk);
        c.open(there).unwrap();
        c.want(Nstack);
        c.follow(|l| {
            c.want(Sdk);
            without_nstack(l).map(drop)
        });
        assert_eq!(c.now(), (Some(Sdk), None));
        c.want(Nstack);
        c.follow(|l| {
            c.want(Sdk);
            there(l).map(drop)
        });
        assert_eq!(c.now(), (Some(Nstack), None));
        assert_eq!(changed(&c), Some((Sdk, Ok(()))));
    }
}
