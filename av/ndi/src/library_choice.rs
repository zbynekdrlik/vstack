//! vstack#154 -- which library one end of a program's NDI uses, its sender or its receivers: what the
//! config wants, what is used now, and why it is not the same. Shared by the settings' API, the threads
//! that own that end and the status. The sender comes in as a closure.
//!
//! A library that hangs or crashes at its start would take the whole program with it (vcapture's capture
//! and JPEG XS, vdisplay's screens and API), at each start again, and nothing inside the process holds
//! it: it may have a lock that the SDK needs too, or the loader's. So any library but the SDK starts
//! under a mark on the disk, with a limit that ends the process ([`crate::start_mark`]), and a process
//! that finds the mark leaves that library alone.

use crate::library::NdiLibrary as Library;
use crate::ndi::{NdiReceiver, RecvOptions};
use crate::preview_source::DiscoveredSource;
use crate::start_mark::{End, Standing, StartMark, EXIT_CODE, START_LIMIT_S};
use std::cell::Cell;
use std::fmt::Display;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// A library that crashes when it begins to receive does so by then.
pub const CRASHES_WITHIN: Duration = Duration::from_secs(3);

#[derive(Debug, Default)]
struct State {
    wanted: Library,
    /// What is used now, `None` before the first start.
    used: Option<Library>,
    /// Why `wanted` is not used although it was tried.
    refused: Option<String>,
    /// A receiver worked with what is used.
    proven: bool,
}

impl State {
    /// The library to go over to and the one in use. Not one that was refused.
    fn next(&self) -> Option<(Library, Library)> {
        let used = self.used.filter(|used| *used != self.wanted)?;
        self.refused.is_none().then_some((self.wanted, used))
    }

    /// What a receiver that begins now uses.
    fn for_receivers(&self) -> Library {
        match self.refused {
            Some(_) => Library::Sdk,
            None => self.wanted,
        }
    }
}

#[derive(Debug)]
pub struct NdiLibraryChoice {
    state: Mutex<State>,
    mark: StartMark,
}

impl NdiLibraryChoice {
    pub fn new(end: End, wanted: Library, mark: PathBuf) -> Self {
        let choice = Self {
            state: Mutex::new(State {
                wanted,
                ..State::default()
            }),
            mark: StartMark::new(end, mark),
        };
        choice.stopped();
        choice
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The config's choice from now on. One that was refused is tried again when it is chosen anew: its
    /// file may be there by now, or another version of it.
    pub fn want(&self, library: Library) {
        let mut s = self.lock();
        s.wanted = library;
        s.refused = None;
        self.mark.clear();
    }

    /// The program's function is off: nothing is used, and the next start tries what is wanted, but not
    /// a library that ended a process.
    pub fn stopped(&self) {
        let mut s = self.lock();
        s.used = None;
        s.refused = self.mark.names(s.wanted.name()).then(|| {
            "its last start ended the program; to try it again, set the library to sdk and back"
                .to_string()
        });
    }

    /// The function starts: a sender of the wanted library, or of the NDI SDK when that cannot be used,
    /// so a missing file never costs the program its NDI.
    pub fn open<S, E: Display>(
        &self,
        mut open: impl FnMut(Library) -> Result<S, E>,
    ) -> Result<S, E> {
        let (wanted, mut refused) = {
            let s = self.lock();
            (s.wanted, s.refused.clone())
        };
        if wanted != Library::Sdk && refused.is_none() {
            match self.marked(wanted, || open(wanted)) {
                Ok(sender) => {
                    self.note(wanted, wanted, None);
                    return Ok(sender);
                }
                Err(e) => refused = Some(e),
            }
        }
        let sender = open(Library::Sdk)?;
        self.note(wanted, Library::Sdk, refused);
        Ok(sender)
    }

    /// Runs `start` of `library` under the mark.
    fn marked<S, E: Display>(
        &self,
        library: Library,
        start: impl FnOnce() -> Result<S, E>,
    ) -> Result<S, String> {
        let name = library.name();
        // before the start: at the limit nothing can be written any more
        tracing::info!(
            "{}: {name} starts; after {START_LIMIT_S} s without an end the program ends (exit {EXIT_CODE}) and comes back with the NDI SDK (vstack#154)",
            self.mark.end().name()
        );
        self.mark.run(name, start)?.map_err(|e| format!("{e:#}"))
    }

    /// Between two frames: when the config wants another library than the one that sends, `change`
    /// goes over to it, or fails and leaves the old one in use. Tried once for each choice.
    /// Gives what was tried and how it went, for the log.
    pub fn follow<E: Display>(
        &self,
        change: impl FnOnce(Library) -> Result<(), E>,
    ) -> Option<(Library, Result<(), String>)> {
        let (wanted, used) = self.lock().next()?;
        // not under the lock: this ends one sender and starts another
        let done = match wanted {
            Library::Sdk => change(wanted).map_err(|e| format!("{e:#}")),
            _ => self.marked(wanted, || change(wanted)),
        };
        match &done {
            Ok(()) => self.note(wanted, wanted, None),
            Err(e) => self.note(wanted, used, Some(e.clone())),
        }
        Some((wanted, done))
    }

    /// Before each search of a receiver: the library to search with. One that is not the one in use is
    /// loaded first, by `load`; one that cannot be used leaves the NDI SDK.
    pub fn for_search<E: Display>(&self, load: impl FnOnce(Library) -> Result<(), E>) -> Library {
        {
            let s = self.lock();
            if s.used == Some(s.for_receivers()) {
                return s.for_receivers();
            }
        }
        let mut load = Some(load);
        let ready = self.open(|library| match load.take() {
            Some(load) if library != Library::Sdk => load(library).map(|()| library),
            _ => Ok(library),
        });
        let used = ready.unwrap_or(Library::Sdk);
        let whose = self.mark.end().name();
        tracing::info!("{whose}: now with {} (vstack#154)", used.name());
        if let (_, Some(why)) = self.now() {
            tracing::warn!("{whose}: {why} (vstack#154)");
        }
        used
    }

    /// Whether a receiver or a search that uses `library` has to end, because the config wants another
    /// one, or because it was refused.
    fn moves_on(&self, library: Library) -> bool {
        self.lock().for_receivers() != library
    }

    /// [`NdiReceiver::connect_while`] with the library that [`Self::for_search`] gave, in `options`. The
    /// search ends too when another one has to take its place.
    pub fn connect(
        &self,
        timeout_secs: u32,
        label: &str,
        options: RecvOptions,
        keep: impl Fn() -> bool,
        mut pick: impl FnMut(&[DiscoveredSource], bool) -> Option<String>,
    ) -> anyhow::Result<Receiver<'_>> {
        let library = options.library;
        let stopped = Cell::new(false);
        let (mut searched, mut mark) = (false, None);
        let connected = NdiReceiver::connect_while(
            timeout_secs,
            label,
            options,
            || {
                let goes_on = keep() && !self.moves_on(library);
                stopped.set(!goes_on);
                goes_on
            },
            |sources, window_elapsed| {
                searched = true;
                let picked = pick(sources, window_elapsed);
                if picked.is_some() {
                    let first = self.first_receiver(library);
                    mark = Some(first.map(|m| (m, Instant::now())));
                }
                picked
            },
        );
        match connected {
            Ok(ndi) => Ok(Receiver {
                ndi,
                mark: mark.flatten(),
                choice: self,
            }),
            Err(e) => {
                // not for want of a source: the library gave no finder, or no receiver
                if !stopped.get() && (mark.is_some() || !searched) {
                    self.failed(library, &e);
                }
                Err(e)
            }
        }
    }

    /// Until the first receiver [works](Self::works) the mark stands, without a limit: a hang ends no
    /// more than the receiver, but a crash ends the program.
    fn first_receiver(&self, library: Library) -> Option<Standing<'_>> {
        let s = self.lock();
        if library == Library::Sdk || (s.proven && s.used == Some(library)) {
            return None;
        }
        drop(s);
        let mark = self.mark.put(library.name());
        mark.map_err(|e| tracing::warn!("{}: {e}", self.mark.end().name()))
            .ok()
    }

    /// A receiver of `library` had a picture, or ran for a while without one.
    fn works(&self, library: Library) {
        let mut s = self.lock();
        s.proven = s.used == Some(library);
    }

    /// `library` opens no longer, or gives no finder or no receiver: the SDK takes its place until it
    /// is chosen anew.
    fn failed(&self, library: Library, why: impl Display) {
        if library != Library::Sdk {
            tracing::warn!(
                "{}: {} failed: {why:#}",
                self.mark.end().name(),
                library.name()
            );
            self.note(library, Library::Sdk, Some(format!("{why:#}")));
        }
    }

    /// Whether a change waits for the next search.
    pub fn changes(&self) -> bool {
        let s = self.lock();
        s.used.is_some_and(|used| used != s.for_receivers())
    }

    /// What receives, and why it is not what the config wants. Nothing does while a change waits.
    pub fn receives(&self) -> (Option<Library>, Option<String>) {
        let (used, why) = self.now();
        (used.filter(|_| !self.changes()), why)
    }

    /// `tried` ended with `used`. The refusal counts only while the config still wants what was tried.
    fn note(&self, tried: Library, used: Library, refused: Option<String>) {
        let mut s = self.lock();
        s.used = Some(used);
        s.proven = false;
        if s.wanted == tried {
            s.refused = refused;
        }
    }

    /// What is used, and why it is not what the config wants.
    pub fn now(&self) -> (Option<Library>, Option<String>) {
        let s = self.lock();
        let why = s.refused.as_ref();
        (
            s.used,
            why.map(|e| format!("{} cannot be used: {e}", s.wanted.name())),
        )
    }
}

/// A receiver of the library that could be used.
pub struct Receiver<'a> {
    // dropped before the mark: its end is a part of what may crash
    pub ndi: NdiReceiver,
    /// Since when it stands.
    mark: Option<(Standing<'a>, Instant)>,
    choice: &'a NdiLibraryChoice,
}

impl Receiver<'_> {
    /// Whether another library has to take its place.
    pub fn moves_on(&self) -> bool {
        self.choice.moves_on(self.ndi.options().library)
    }

    /// After each look for a picture. The first one takes the mark down, or a while without a crash: a
    /// source that sends nothing is no fault, and what ends the program later is not the library's. A first
    /// picture that crashes after that costs a start more: the next one meets it with the mark up, unless
    /// it is late again.
    pub fn goes_on(&mut self, picture: bool) {
        let done = |(_, since): &mut (_, Instant)| picture || since.elapsed() >= CRASHES_WITHIN;
        if self.mark.take_if(done).is_some() {
            self.choice.works(self.ndi.options().library);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Library::{Nstack, Sdk};

    /// A camera that wants `library`, with the folder of its mark.
    fn choice(library: Library) -> (NdiLibraryChoice, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let mark = dir.path().join("mark");
        (NdiLibraryChoice::new(End::Monitor, library, mark), dir)
    }

    /// Opens or changes to a library that is on the box.
    fn there(library: Library) -> Result<Library, String> {
        Ok(library)
    }

    /// The same on a box without nstack's file.
    fn without_nstack(library: Library) -> Result<Library, String> {
        match library {
            Sdk => Ok(Sdk),
            Nstack => Err("no file".into()),
        }
    }

    fn changed(c: &NdiLibraryChoice) -> Option<(Library, Result<(), String>)> {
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
        let c = NdiLibraryChoice::new(End::Monitor, Nstack, dir.path().join("no/folder"));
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

    #[test]
    fn a_receiver_loads_a_library_once_and_searches_with_it() {
        let (c, _dir) = choice(Nstack);
        let loaded = std::cell::Cell::new(0);
        let load = |l| {
            assert_eq!(l, Nstack, "the SDK needs no trial");
            loaded.set(loaded.get() + 1);
            Ok::<_, String>(())
        };
        assert_eq!(c.receives(), (None, None));
        assert_eq!([c.for_search(load), c.for_search(load)], [Nstack; 2]);
        assert_eq!((loaded.get(), c.receives()), (1, (Some(Nstack), None)));
        assert_eq!([Nstack, Sdk].map(|l| c.moves_on(l)), [false, true]);
        c.want(Sdk);
        assert_eq!([Nstack, Sdk].map(|l| c.moves_on(l)), [true, false]);
        assert_eq!(c.receives(), (None, None), "not before the next search");
        assert_eq!(c.for_search(load), Sdk);
        assert_eq!(c.receives(), (Some(Sdk), None));
        c.want(Nstack);
        assert_eq!(c.for_search(load), Nstack);
        assert_eq!(loaded.get(), 2);
    }

    #[test]
    fn a_receiver_goes_on_with_the_sdk_when_a_library_is_refused() {
        let (c, _dir) = choice(Nstack);
        let tried = std::cell::Cell::new(0);
        let refuse = |_| {
            tried.set(tried.get() + 1);
            Err("no file")
        };
        assert_eq!([c.for_search(refuse), c.for_search(refuse)], [Sdk; 2]);
        assert_eq!(tried.get(), 1, "once for each choice");
        let refused = |why: &str| (Some(Sdk), Some(format!("nstack cannot be used: {why}")));
        assert_eq!(c.receives(), refused("no file"));
        assert!(!c.moves_on(Sdk), "it would only end what works");
        c.want(Nstack);
        assert!(c.moves_on(Sdk), "chosen anew");
        // it opened, and fails later
        assert_eq!(c.for_search(|_| there(Nstack).map(drop)), Nstack);
        c.failed(Nstack, "no receiver");
        assert_eq!(c.receives(), refused("no receiver"));
        assert!(c.moves_on(Nstack), "also for a second receiver");
        assert_eq!(c.for_search(refuse), Sdk);
        assert_eq!(tried.get(), 1);
        // the SDK has nothing to go back to
        c.want(Sdk);
        c.failed(Sdk, "no receiver");
        assert_eq!(c.receives(), (Some(Sdk), None));
    }

    #[test]
    fn the_first_receiver_of_a_library_is_marked() {
        let (c, dir) = choice(Nstack);
        let marked = || dir.path().join("mark").exists();
        let load = |_| Ok::<_, String>(());
        c.for_search(load);
        assert!(!marked());
        let receiver = c.first_receiver(Nstack);
        assert!(receiver.is_some() && marked());
        drop(receiver);
        assert!(!marked());
        assert!(c.first_receiver(Nstack).is_some(), "it had no picture");
        c.works(Nstack);
        assert!(c.first_receiver(Nstack).is_none());
        assert!(c.first_receiver(Sdk).is_none());
        // another one, then this one again: it may be another file by now
        c.want(Sdk);
        c.for_search(load);
        c.works(Nstack); // the old receiver's last
        c.want(Nstack);
        c.for_search(load);
        assert!(c.first_receiver(Nstack).is_some());
        assert!(!marked());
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
