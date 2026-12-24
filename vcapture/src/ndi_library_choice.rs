//! vstack#154 -- which library the camera's NDI goes out with: what the config wants, what sends now,
//! and why it is not the same. Shared by the settings' API, the thread that owns the NDI sender and
//! the status. The sender comes in as closures.
//!
//! A library that hangs or crashes at its start would take the capture and JPEG XS with it, at each
//! start again, and nothing inside the process holds it: it may have a lock that the SDK needs too, or
//! the loader's. So any library but the SDK starts under a mark on the disk, with a limit that ends the
//! process, and a vcapture that finds the mark leaves that library alone.

use crate::camera_config::SenderLibrary;
use crate::ndi_send_thread::NDI_SEND_WEDGE_EXIT_CODE;
use std::fmt::Display;
use std::path::PathBuf;
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

/// How long a library may take to start; it takes about a second with the end of the one before it.
const START_LIMIT: Duration = Duration::from_secs(10);

#[derive(Debug, Default)]
struct State {
    wanted: SenderLibrary,
    /// What sends now, `None` before the first sender.
    sends: Option<SenderLibrary>,
    /// Why `wanted` does not send although it was tried.
    refused: Option<String>,
}

#[derive(Debug)]
pub struct NdiLibraryChoice {
    state: Mutex<State>,
    /// The file that is there while a library starts, and names it.
    mark: PathBuf,
}

impl NdiLibraryChoice {
    pub fn new(wanted: SenderLibrary, mark: PathBuf) -> Self {
        let choice = Self {
            state: Mutex::new(State {
                wanted,
                ..State::default()
            }),
            mark,
        };
        choice.stopped();
        choice
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The config's choice from now on. One that was refused is tried again when it is chosen anew: its
    /// file may be there by now, or another version of it.
    pub fn want(&self, library: SenderLibrary) {
        let mut s = self.lock();
        s.wanted = library;
        s.refused = None;
        self.unmark();
    }

    /// The camera is off: nothing sends, and the next start tries what is wanted, but not a library
    /// that ended a vcapture.
    pub fn stopped(&self) {
        let mut s = self.lock();
        s.sends = None;
        let marked = std::fs::read_to_string(&self.mark).is_ok_and(|m| m == s.wanted.name());
        s.refused = marked
            .then(|| "vcapture ended while it started, choose it again to try it".to_string());
    }

    fn unmark(&self) {
        let removed = std::fs::remove_file(&self.mark);
        if self.mark.exists() {
            tracing::warn!(
                "NDI library: {} stays, the next start will not try the library: {removed:?}",
                self.mark.display()
            );
        }
    }

    /// The camera starts: a sender of the wanted library, or of the NDI SDK when that cannot be used,
    /// so a missing file never costs the camera its NDI.
    pub fn open<S, E: Display>(
        &self,
        mut open: impl FnMut(SenderLibrary) -> Result<S, E>,
    ) -> Result<S, E> {
        let (wanted, mut refused) = {
            let s = self.lock();
            (s.wanted, s.refused.clone())
        };
        if wanted != SenderLibrary::Sdk && refused.is_none() {
            match self.marked(wanted, || open(wanted)) {
                Ok(sender) => {
                    self.note(wanted, wanted, None);
                    return Ok(sender);
                }
                Err(e) => refused = Some(e),
            }
        }
        let sender = open(SenderLibrary::Sdk)?;
        self.note(wanted, SenderLibrary::Sdk, refused);
        Ok(sender)
    }

    /// Runs `start` of `library` under the mark. One that takes longer than [`START_LIMIT`] ends the
    /// process, and systemd starts it again. Without a mark there is no start.
    fn marked<S, E: Display>(
        &self,
        library: SenderLibrary,
        start: impl FnOnce() -> Result<S, E>,
    ) -> Result<S, String> {
        let name = library.name();
        std::fs::write(&self.mark, name)
            .map_err(|e| format!("{} not written: {e}", self.mark.display()))?;
        let (started, wait) = channel::<()>();
        let limit = move || {
            if wait.recv_timeout(START_LIMIT) == Err(RecvTimeoutError::Timeout) {
                tracing::error!(
                    "NDI sender: {name} did not start within {} s, vcapture ends (exit {NDI_SEND_WEDGE_EXIT_CODE}) and goes on with the NDI SDK (vstack#154)",
                    START_LIMIT.as_secs()
                );
                // SAFETY: ends the process. Not `exit`, which waits for the loader's lock.
                unsafe { libc::_exit(NDI_SEND_WEDGE_EXIT_CODE) }
            }
        };
        let thread = std::thread::Builder::new().name("ndi-start-limit".into());
        let done = match thread.spawn(limit) {
            Ok(_) => start().map_err(|e| format!("{e:#}")),
            Err(e) => Err(format!("no thread for its limit: {e}")),
        };
        drop(started);
        self.unmark();
        done
    }

    /// Between two frames: when the config wants another library than the one that sends, `change`
    /// goes over to it, or fails and leaves the old one in use. Tried once for each choice.
    /// Gives what was tried and how it went, for the log.
    pub fn follow<E: Display>(
        &self,
        change: impl FnOnce(SenderLibrary) -> Result<(), E>,
    ) -> Option<(SenderLibrary, Result<(), String>)> {
        let (wanted, sends) = {
            let s = self.lock();
            let sends = s.sends.filter(|sends| *sends != s.wanted)?;
            if s.refused.is_some() {
                return None;
            }
            (s.wanted, sends)
        };
        // not under the lock: this ends one sender and starts another
        let done = match wanted {
            SenderLibrary::Sdk => change(wanted).map_err(|e| format!("{e:#}")),
            _ => self.marked(wanted, || change(wanted)),
        };
        match &done {
            Ok(()) => self.note(wanted, wanted, None),
            Err(e) => self.note(wanted, sends, Some(e.clone())),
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

/// The config's word for a library, for `av-ndi`.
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
#[derive(Debug, Clone)]
pub struct AtTheStart {
    cores: Vec<usize>,
    nice: libc::c_int,
}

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

    /// A camera that wants `library`, with the folder of its mark.
    fn choice(library: SenderLibrary) -> (NdiLibraryChoice, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        (NdiLibraryChoice::new(library, dir.path().join("mark")), dir)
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
            let (c, _dir) = choice(library);
            assert_eq!(c.now(), (None, None), "no sender yet");
            assert_eq!(changed(&c), None, "nothing to change yet");
            assert_eq!(c.open(there), Ok(library));
            assert_eq!(c.now(), (Some(library), None));
            assert_eq!(changed(&c), None);
        }
    }

    #[test]
    fn a_missing_file_does_not_cost_the_camera_its_ndi() {
        let (c, _dir) = choice(Nstack);
        assert_eq!(c.open(without_nstack), Ok(Sdk));
        let why = "nstack cannot be used: no file".to_string();
        assert_eq!(c.now(), (Some(Sdk), Some(why.clone())));
        assert_eq!(changed(&c), None, "tried once");
        // set again: the file may be there now
        c.want(Nstack);
        assert_eq!(changed(&c), Some((Nstack, Ok(()))));
        assert_eq!(c.now(), (Some(Nstack), None));
        // without the SDK there is no NDI at all
        let (c, _dir) = choice(Sdk);
        let mut tried = Vec::new();
        let no = |l| {
            tried.push(l);
            Err::<(), _>("no SDK")
        };
        assert_eq!(c.open(no), Err("no SDK"));
        assert_eq!(tried, [Sdk], "once");
        assert_eq!(c.now(), (None, None));
    }

    #[test]
    fn a_library_starts_only_under_its_mark() {
        let (c, dir) = choice(Nstack);
        let mark = dir.path().join("mark");
        let open = |l| {
            let marked = std::fs::read_to_string(&mark).ok();
            assert_eq!(marked.as_deref(), (l == Nstack).then_some("nstack"));
            there(l)
        };
        assert_eq!(c.open(open), Ok(Nstack));
        assert!(!mark.exists());
        c.want(Sdk);
        assert_eq!(c.follow(|l| open(l).map(drop)), Some((Sdk, Ok(()))));
        c.want(Nstack);
        assert_eq!(c.follow(|l| open(l).map(drop)), Some((Nstack, Ok(()))));
        assert!(!mark.exists());
        // SAFETY: takes back the limit, gives what was left of it
        assert_eq!(unsafe { libc::alarm(0) }, 0, "no limit once it started");
        // chosen anew while it starts: a restart that this start causes must still find the mark
        c.stopped();
        let again = |l| {
            c.want(Sdk);
            c.want(Nstack);
            open(l)
        };
        assert_eq!(c.open(again), Ok(Nstack));
        assert!(!mark.exists());
        // the mark of another library says nothing about this one
        std::fs::write(&mark, "another").unwrap();
        c.stopped();
        assert_eq!(c.open(there), Ok(Nstack));
        // no mark, no start: the camera could not get out of one that hangs
        let c = NdiLibraryChoice::new(Nstack, dir.path().join("no/folder"));
        assert_eq!(c.open(there), Ok(Sdk));
        let why = c.now().1.unwrap();
        assert!(why.contains("no/folder not written: "), "{why}");
    }

    #[test]
    fn a_change_is_made_once_and_a_failed_one_leaves_the_old_library() {
        let (c, _dir) = choice(Sdk);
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
        let (c, _dir) = choice(Sdk);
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
