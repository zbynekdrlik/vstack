//! vstack#154 -- which library one end of a program's NDI uses, its sender or its receivers: what the
//! config wants, what is used now, and why it is not the same. Shared by the settings' API, the threads
//! that own that end and the status. The sender comes in as a closure.
//!
//! A library that hangs or crashes at its start would take the whole program with it (vcapture's capture
//! and JPEG XS, vdisplay's screens and API), at each start again, and nothing inside the process holds
//! it: it may have a lock that the SDK needs too, or the loader's. So any library but the SDK starts
//! under a mark on the disk, with a limit that ends the process ([`crate::start_mark`]), and a process
//! that finds the mark leaves that library alone. For the receivers what comes after that is on trial
//! under the mark too, each for a while: the first search, the first receiver, its first picture.
//!
//! What cannot be used is refused, and the SDK takes its place. vdisplay and vcapture have nstack alone
//! ([`NdiLibraryChoice::only_nstack`]): nothing is used then, and the program goes on without its NDI and
//! says why.

use crate::library::NdiLibrary as Library;
use crate::ndi::{NdiFinder, NdiReceiver, RecvOptions};
use crate::preview_source::DiscoveredSource;
use crate::start_mark::{End, Standing, StartMark, EXIT_CODE, START_LIMIT_S};
use std::cell::{Cell, RefCell};
use std::fmt::Display;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// A library that crashes on something it does for the first time does so by then.
pub const CRASHES_WITHIN: Duration = Duration::from_secs(3);

/// How long after its start a program that is nothing without its NDI tries a library again that ended the
/// one before it. Its API answers until then.
pub const AGAIN_AFTER: Duration = Duration::from_secs(60);

/// What a library that receives does for the first time, in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum First {
    Search,
    Receiver,
    Picture,
}

#[derive(Debug, Clone)]
enum Refused {
    /// By the mark. Not tried again by itself: it would end this process too, or hang in it.
    EndedTheProgram,
    /// With this error.
    Failed(String),
}

#[derive(Debug, Default)]
struct State {
    wanted: Library,
    /// What takes the place of a refused one, `None` = nothing does.
    instead: Option<Library>,
    /// What is used now, `None` before the first start.
    used: Option<Library>,
    /// Why `wanted` is not used although it was tried.
    refused: Option<Refused>,
    /// Why the SDK cannot take the place of the refused one.
    no_sdk: Option<String>,
    /// The last trial that what is used came through.
    passed: Option<First>,
    /// The problem that the log has already, and what failed: one that is tried again and again is told
    /// once, until that works.
    told: Option<(First, String)>,
}

impl State {
    /// The library to go over to and the one in use. Not one that was refused.
    fn next(&self) -> Option<(Library, Library)> {
        let used = self.used.filter(|used| *used != self.wanted)?;
        self.refused.is_none().then_some((self.wanted, used))
    }

    /// What a receiver that begins now uses. Without a replacement the refused one, which
    /// [`NdiLibraryChoice::nothing`] keeps from it.
    fn for_receivers(&self) -> Library {
        let instead = self.refused.as_ref().and(self.instead);
        instead.unwrap_or(self.wanted)
    }
}

#[derive(Debug)]
pub struct NdiLibraryChoice {
    state: Mutex<State>,
    mark: Arc<StartMark>,
}

impl NdiLibraryChoice {
    pub fn new(end: End, wanted: Library, mark: PathBuf) -> Self {
        Self::under(Arc::new(StartMark::new(end, mark)), wanted)
    }

    /// One of several under the same mark: what one of them finds wrong is no verdict for the others,
    /// but a library that ended the program is left alone by all.
    pub fn under(mark: Arc<StartMark>, wanted: Library) -> Self {
        Self::with(mark, wanted, Some(Library::Sdk))
    }

    /// [`Self::under`] for a program that has nstack and nothing to take its place. One that failed is
    /// tried again each time. One that ended the program is left alone until [`Self::want`]; where the
    /// receivers are all there is, until the program has run for [`AGAIN_AFTER`].
    pub fn only_nstack(mark: Arc<StartMark>) -> Self {
        Self::with(mark, Library::Nstack, None)
    }

    fn with(mark: Arc<StartMark>, wanted: Library, instead: Option<Library>) -> Self {
        let choice = Self {
            state: Mutex::new(State {
                wanted,
                instead,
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
    pub fn want(&self, library: Library) {
        let mut s = self.lock();
        s.wanted = library;
        (s.refused, s.no_sdk, s.told) = (None, None, None);
        self.mark.clear();
    }

    /// Whether the next start tries what was refused: nothing sends or receives without it.
    fn tries_again(&self, s: &State) -> bool {
        match s.refused {
            Some(Refused::Failed(_)) => s.instead.is_none() || s.no_sdk.is_some(),
            Some(Refused::EndedTheProgram) => {
                let alone = s.instead.is_none() && self.mark.end().is_all_there_is();
                alone && self.mark.age() >= AGAIN_AFTER
            }
            None => false,
        }
    }

    /// Why there is nothing to search or receive with, `None` = there is.
    fn nothing(&self) -> Option<String> {
        let (used, why) = self.now();
        why.filter(|_| used.is_none())
    }

    /// The program's function is off: nothing is used, and the next start tries what is wanted, but not
    /// a library that ended a process.
    pub fn stopped(&self) {
        let mut s = self.lock();
        (s.used, s.no_sdk, s.told) = (None, None, None);
        let ended = self.mark.names(s.wanted.name());
        s.refused = ended.then_some(Refused::EndedTheProgram);
    }

    /// The function starts: a sender of the wanted library, or of what takes its place when that cannot be
    /// used. With nothing in its place, the reason, which the log gets once.
    pub fn open<S, E: Display>(
        &self,
        mut open: impl FnMut(Library) -> Result<S, E>,
    ) -> Result<S, String> {
        let (wanted, instead, mut refused) = {
            let s = self.lock();
            let refused = s.refused.clone().filter(|_| !self.tries_again(&s));
            (s.wanted, s.instead, refused)
        };
        if wanted != Library::Sdk && refused.is_none() {
            match self.marked(wanted, || open(wanted)) {
                Ok(sender) => {
                    self.note(wanted, Some(wanted), None);
                    if self.mark.end() == End::Sender {
                        // it has no trial to come through after this
                        self.works(&mut self.lock(), First::Picture);
                    }
                    return Ok(sender);
                }
                Err(e) => refused = Some(Refused::Failed(e)),
            }
        }
        let Some(instead) = instead else {
            self.note(wanted, None, refused);
            self.tell(First::Search);
            return Err(self.problem().unwrap_or_default());
        };
        let sender = open(instead).map_err(|e| format!("{e:#}"))?;
        self.note(wanted, Some(instead), refused);
        Ok(sender)
    }

    /// Runs `start` of `library` under the mark.
    fn marked<S, E: Display>(
        &self,
        library: Library,
        start: impl FnOnce() -> Result<S, E>,
    ) -> Result<S, String> {
        let name = library.name();
        if self.lock().told.is_none() {
            tracing::info!(
                "{}: {name} starts; after {START_LIMIT_S} s without an end the program ends (exit {EXIT_CODE}) and comes back without it (vstack#154)",
                self.mark.end().name()
            );
        }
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
            Ok(()) => self.note(wanted, Some(wanted), None),
            Err(e) => self.note(wanted, Some(used), Some(Refused::Failed(e.clone()))),
        }
        Some((wanted, done))
    }

    /// Before each search of a receiver: the library to search with. One that is not the one in use is
    /// loaded first, by `load`; one that cannot be used leaves what takes its place. With nothing in its
    /// place it is given all the same, and [`Self::connect`] and [`Self::finder`] say why it is not used.
    pub fn for_search<E: Display>(&self, load: impl FnOnce(Library) -> Result<(), E>) -> Library {
        {
            let s = self.lock();
            if s.used == Some(s.for_receivers()) && !self.tries_again(&s) {
                return s.for_receivers();
            }
        }
        let mut load = Some(load);
        let ready = self.open(|library| match load.take() {
            Some(load) if library != Library::Sdk => load(library).map(|()| library),
            _ => Ok(library),
        });
        let used = ready.unwrap_or_else(|_| self.lock().for_receivers());
        if self.lock().told.is_none() {
            let whose = self.mark.end().name();
            tracing::info!("{whose}: now with {} (vstack#154)", used.name());
        }
        self.tell(First::Search);
        used
    }

    /// Tells the log that `what` failed, unless it has that problem already.
    fn tell(&self, what: First) {
        let (_, Some(why)) = self.now() else {
            return;
        };
        let told = Some((what, why.clone()));
        let mut s = self.lock();
        if s.told != told {
            tracing::warn!("{}: {why} (vstack#154)", self.mark.end().name());
            s.told = told;
        }
    }

    /// What is used did `what`. When it is what the config wants, a problem with that, or with what comes
    /// before it, is over.
    fn works(&self, s: &mut State, what: First) {
        let wanted = s.used == Some(s.wanted);
        let over = s.told.take_if(|(failed, _)| wanted && *failed <= what);
        if over.is_some() {
            let (whose, name) = (self.mark.end().name(), s.wanted.name());
            tracing::info!("{whose}: {name} works again (vstack#154)");
        }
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
        if let Some(why) = self.nothing() {
            anyhow::bail!(why);
        }
        let library = options.library;
        let stopped = Cell::new(false);
        let (mut searched, mut found) = (false, false);
        let trial = RefCell::new(self.first(library, First::Search));
        let connected = NdiReceiver::connect_while(
            timeout_secs,
            label,
            options,
            || {
                self.over(&mut trial.borrow_mut());
                let goes_on = keep() && !self.moves_on(library);
                stopped.set(!goes_on);
                goes_on
            },
            |sources, window_elapsed| {
                searched = true;
                if library == Library::Sdk {
                    self.lock().no_sdk = None;
                }
                let picked = pick(sources, window_elapsed);
                if picked.is_some() {
                    found = true;
                    // the mark stands from one trial to the next
                    let next = self.first(library, First::Receiver);
                    *trial.borrow_mut() = next;
                }
                picked
            },
        );
        match connected {
            Ok(ndi) => Ok(Receiver {
                ndi,
                trial: trial.into_inner(),
                pictures: false,
                choice: self,
            }),
            Err(e) => {
                // not for want of a source: the library gave no finder, or no receiver
                if !stopped.get() && (found || !searched) {
                    let what = if found {
                        First::Receiver
                    } else {
                        First::Search
                    };
                    self.failed(library, what, &e);
                }
                Err(e)
            }
        }
    }

    /// A finder of the library that [`Self::for_search`] gave, for a list of the sources.
    pub fn finder(&self, library: Library) -> anyhow::Result<NdiFinder> {
        if let Some(why) = self.nothing() {
            anyhow::bail!(why);
        }
        let finder = NdiFinder::with_library(library)
            .inspect_err(|e| self.failed(library, First::Search, e))?;
        self.works(&mut self.lock(), First::Search);
        Ok(finder)
    }

    /// The mark while `library` is searched with for the first time by something other than
    /// [`Self::connect`]. That is no trial it can come through.
    pub fn first_search(&self, library: Library) -> Option<Trial<'_>> {
        self.first(library, First::Search)
    }

    /// The trial of `what`, unless `library` came through it. It has the limit only where the receivers are
    /// all there is: elsewhere a hang ends no more than the receiver, but a crash ends the program. The
    /// mark of a hang stays there for the next process ([`crate::start_mark::take_back`]).
    fn first(&self, library: Library, what: First) -> Option<Trial<'_>> {
        let s = self.lock();
        let passed = s.used == Some(library) && s.passed >= Some(what);
        if library == Library::Sdk || passed {
            return None;
        }
        drop(s);
        let end = self.mark.end();
        let mark = self.mark.put(library.name(), end.is_all_there_is());
        let mark = mark.map_err(|e| tracing::warn!("{}: {e}", end.name()));
        Some(Trial {
            _mark: mark.ok()?,
            library,
            what,
            since: Instant::now(),
        })
    }

    /// Ends `trial` when its time is over: `library` came through it. Not after what it was about: a
    /// source that is not there, or sends nothing, is no fault, and what ends the program later is not
    /// the library's.
    fn over(&self, trial: &mut Option<Trial>) {
        if let Some(t) = trial.take_if(|t| t.since.elapsed() >= CRASHES_WITHIN) {
            let mut s = self.lock();
            if s.used == Some(t.library) {
                s.passed = s.passed.max(Some(t.what));
                self.works(&mut s, t.what);
            }
        }
    }

    /// `library` opens no longer, or gives no finder or no receiver. What takes its place does so until it
    /// is chosen anew, or it is tried again because that fails too, or because there is nothing.
    fn failed(&self, library: Library, what: First, why: impl Display) {
        let why = format!("{why:#}");
        if library == Library::Sdk {
            let mut s = self.lock();
            s.no_sdk = s.refused.is_some().then_some(why);
        } else {
            let instead = self.lock().instead;
            self.note(library, instead, Some(Refused::Failed(why)));
            self.tell(what);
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
    fn note(&self, tried: Library, used: Option<Library>, refused: Option<Refused>) {
        let mut s = self.lock();
        s.used = used;
        (s.passed, s.no_sdk) = (None, None);
        if s.wanted == tried {
            s.refused = refused;
        }
    }

    /// What is used, and why it is not what the config wants.
    pub fn now(&self) -> (Option<Library>, Option<String>) {
        let s = self.lock();
        let why = s.refused.as_ref().map(|refused| match refused {
            Refused::Failed(why) => why.clone(),
            Refused::EndedTheProgram => {
                let again = match s.instead {
                    Some(_) => "to try it again, set the library to sdk and back".into(),
                    None => self.mark.end().tried_again(),
                };
                format!("its last start ended the program or did not come back; {again}")
            }
        });
        let name = s.wanted.name();
        (s.used, why.map(|e| format!("{name} cannot be used: {e}")))
    }

    /// Why what the config wants is not used, and what is instead.
    pub fn problem(&self) -> Option<String> {
        let (used, why) = self.now();
        let (why, sdk) = (why?, Library::Sdk.name());
        Some(match &self.lock().no_sdk {
            Some(e) => format!("{why}; nor can {sdk}: {e}"),
            None if used == Some(Library::Sdk) => format!("{why}; {sdk} is used"),
            None => why,
        })
    }
}

/// The mark stands, because the library does something for the first time.
pub struct Trial<'a> {
    _mark: Standing<'a>,
    library: Library,
    what: First,
    since: Instant,
}

/// A receiver of the library that could be used.
pub struct Receiver<'a> {
    // dropped before the mark: its end is a part of what may crash
    pub ndi: NdiReceiver,
    trial: Option<Trial<'a>>,
    /// It had one.
    pictures: bool,
    choice: &'a NdiLibraryChoice,
}

impl Receiver<'_> {
    /// Whether another library has to take its place.
    pub fn moves_on(&self) -> bool {
        self.choice.moves_on(self.ndi.options().library)
    }

    /// After each look for a picture. One that comes late, after the receiver's trial, and crashes at once
    /// costs a start more: the next one meets it with the mark up, unless it is late again.
    pub fn goes_on(&mut self, picture: bool) {
        if picture && !self.pictures {
            self.pictures = true;
            let next = self
                .choice
                .first(self.ndi.options().library, First::Picture);
            // the mark stands from one trial to the next
            self.trial = next;
        }
        self.choice.over(&mut self.trial);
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
        assert_eq!(c.open(no), Err("no SDK".into()));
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
        let limits = std::fs::read_to_string("/proc/self/timers").unwrap();
        assert_eq!(limits, "", "no limit once it started");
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
        c.failed(Nstack, First::Receiver, "no receiver");
        assert_eq!(c.receives(), refused("no receiver"));
        assert!(c.moves_on(Nstack), "also for a second receiver");
        assert_eq!(c.for_search(refuse), Sdk);
        assert_eq!(tried.get(), 1);
        // the SDK has nothing to go back to
        c.want(Sdk);
        c.failed(Sdk, First::Receiver, "no receiver");
        assert_eq!(c.receives(), (Some(Sdk), None));
    }

    /// The rest of the trials is in `tests/library_trials.rs`, with a library.
    #[test]
    fn a_trial_counts_for_the_library_that_is_used() {
        let (c, dir) = choice(Nstack);
        let load = |_| Ok::<_, String>(());
        let passes = |trial: Option<Trial>| {
            let mut trial = trial;
            c.over(&mut trial);
            assert!(trial.is_some(), "it only began");
            trial.as_mut().unwrap().since -= CRASHES_WITHIN;
            c.over(&mut trial);
            assert!(trial.is_none());
        };
        let on_trial = |library| {
            let all = [First::Search, First::Receiver, First::Picture];
            all.map(|what| c.first(library, what).is_some())
        };
        c.for_search(load);
        assert_eq!((on_trial(Nstack), on_trial(Sdk)), ([true; 3], [false; 3]));
        assert!(c.first_search(Nstack).is_some());
        passes(c.first(Nstack, First::Receiver));
        assert_eq!(on_trial(Nstack), [false, false, true]);
        assert!(c.first_search(Nstack).is_none());
        passes(c.first(Nstack, First::Picture));
        assert_eq!(on_trial(Nstack), [false; 3]);
        // one that began with the library before this one
        c.want(Sdk);
        let old = c.first(Nstack, First::Picture);
        assert!(old.is_none());
        c.for_search(load);
        let old = c.first(Nstack, First::Picture);
        c.want(Nstack);
        c.for_search(load);
        c.want(Sdk);
        c.for_search(load);
        passes(old);
        c.want(Nstack);
        c.for_search(load);
        assert_eq!(on_trial(Nstack), [true; 3], "it may be another file by now");
        assert!(!dir.path().join("mark").exists());
    }

    /// Review of PR #165: one failed start was final on a box that has nothing but nstack.
    #[test]
    fn a_library_that_failed_is_tried_again_when_the_sdk_fails_too() {
        let (c, dir) = choice(Nstack);
        let refuse = |_| Err("no file");
        let load = |_| Ok::<_, String>(());
        assert_eq!(c.for_search(refuse), Sdk);
        let refused = "nstack cannot be used: no file";
        let problem = |rest: &str| Some(format!("{refused}{rest}"));
        assert_eq!(c.problem(), problem("; the NDI SDK is used"));
        let told = || c.lock().told.clone().map(|(_, why)| why);
        let works = |what| c.works(&mut c.lock(), what);
        assert_eq!(told().as_deref(), Some(refused));
        works(First::Picture);
        assert_eq!(told().as_deref(), Some(refused), "that was the SDK");
        c.failed(Sdk, First::Search, "none here");
        assert_eq!(c.problem(), problem("; nor can the NDI SDK: none here"));
        assert!(!c.changes() && !c.moves_on(Sdk), "not before a pause");
        // still nothing, then its file is there
        assert_eq!(c.for_search(refuse), Sdk);
        assert_eq!(c.problem(), problem("; the NDI SDK is used"));
        c.failed(Sdk, First::Search, "none here");
        assert_eq!(c.for_search(load), Nstack);
        assert_eq!(c.problem(), None);
        assert_eq!(told().as_deref(), Some(refused), "it only began");
        c.failed(Nstack, First::Receiver, "no receiver");
        assert_eq!(told(), Some("nstack cannot be used: no receiver".into()));
        c.failed(Sdk, First::Search, "none here");
        c.for_search(load);
        works(First::Search);
        assert!(told().is_some(), "it was no receiver");
        let mut trial = c.first(Nstack, First::Receiver);
        trial.as_mut().unwrap().since -= CRASHES_WITHIN;
        c.over(&mut trial);
        assert_eq!(told(), None, "the next one is news");
        // one that ended the program would end it again
        c.stopped();
        std::fs::write(dir.path().join("mark"), "nstack").unwrap();
        c.stopped();
        let ended = c.problem().unwrap();
        assert!(ended.ends_with("sdk and back"), "{ended}");
        assert_eq!(c.for_search(load), Sdk);
        c.failed(Sdk, First::Search, "none here");
        assert_eq!(c.for_search(load), Sdk);
        // off and on, or chosen anew
        c.failed(Sdk, First::Search, "none here");
        c.stopped();
        assert_eq!(c.problem(), Some(ended));
        c.want(Nstack);
        assert_eq!(c.problem(), None);
        // a config that wants the SDK has no other to try
        let (c, _dir) = choice(Sdk);
        c.for_search(load);
        c.failed(Sdk, First::Search, "none here");
        assert_eq!((c.problem(), c.now()), (None, (Some(Sdk), None)));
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

    /// A program's end that has nstack and nothing else, with the folder of its mark.
    fn only(end: End) -> (NdiLibraryChoice, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let mark = StartMark::new(end, dir.path().join("mark"));
        (NdiLibraryChoice::only_nstack(Arc::new(mark)), dir)
    }

    /// The same after nstack ended the process that began `ago`.
    fn ended(end: End, ago: Duration) -> (NdiLibraryChoice, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("mark"), "nstack").unwrap();
        let mark = StartMark::new(end, dir.path().join("mark")).made(ago);
        (NdiLibraryChoice::only_nstack(Arc::new(mark)), dir)
    }

    const NO_FILE: &str = "nstack cannot be used: no file";

    #[test]
    fn with_nothing_in_its_place_a_missing_library_is_told_and_tried_again() {
        let (c, dir) = only(End::Sender);
        let asked = RefCell::new(Vec::new());
        let open = |there: bool| {
            c.open(|library| {
                asked.borrow_mut().push(library);
                there.then_some(library).ok_or("no file")
            })
        };
        assert_eq!(
            [open(false), open(false)],
            [Err(NO_FILE.into()), Err(NO_FILE.into())]
        );
        assert_eq!(
            asked.take(),
            [Nstack; 2],
            "never another, and again each time"
        );
        assert_eq!(c.now(), (None, Some(NO_FILE.into())));
        assert_eq!(c.problem(), Some(NO_FILE.into()));
        assert!(c.lock().told.is_some(), "the log has it");
        assert_eq!(open(true), Ok(Nstack));
        assert_eq!((c.now(), c.problem()), ((Some(Nstack), None), None));
        assert!(c.lock().told.is_none(), "the next one is news");
        assert!(!dir.path().join("mark").exists());
    }

    #[test]
    fn with_nothing_in_its_place_a_library_that_ended_a_camera_waits_for_somebody() {
        for (end, how) in [
            (End::Sender, "switch the NDI output off and on"),
            (End::Monitor, "switch the camera off and on"),
        ] {
            let (c, _dir) = ended(end, Duration::from_secs(3600));
            let never = |_| -> Result<(), String> { panic!("it would end the program again") };
            let why = c.open(never).unwrap_err();
            assert!(why.starts_with("nstack cannot be used: its last start ended"));
            assert!(why.contains(how), "{why}");
            assert_eq!(c.for_search(never), Nstack, "there is no other");
            // the function ends for a reason of its own, and starts again
            c.stopped();
            assert_eq!(c.open(never), Err(why));
            c.want(Nstack);
            assert_eq!(c.open(there), Ok(Nstack));
        }
    }

    #[test]
    fn with_nothing_in_its_place_what_is_all_there_is_tries_again_by_itself() {
        let never = |_| -> Result<(), String> { panic!("not so soon") };
        let (c, _dir) = ended(End::Screens, AGAIN_AFTER - Duration::from_secs(5));
        assert_eq!(c.for_search(never), Nstack);
        let why = c.problem().unwrap();
        assert!(
            why.ends_with("it is tried again 60 s after the start"),
            "{why}"
        );
        let (c, dir) = ended(End::Screens, AGAIN_AFTER);
        let load = |library| {
            assert!(dir.path().join("mark").exists());
            there(library).map(drop)
        };
        assert_eq!(c.for_search(load), Nstack);
        assert_eq!((c.now(), c.problem()), ((Some(Nstack), None), None));
        assert!(!dir.path().join("mark").exists());
    }

    #[test]
    fn with_nothing_in_its_place_a_receiver_never_moves_on() {
        let (c, _dir) = only(End::Monitor);
        let tried = Cell::new(0);
        let refuse = |_| {
            tried.set(tried.get() + 1);
            Err::<(), _>("no file")
        };
        assert_eq!([c.for_search(refuse), c.for_search(refuse)], [Nstack; 2]);
        assert_eq!(tried.get(), 2);
        assert_eq!(c.receives(), (None, Some(NO_FILE.into())));
        assert!(!c.moves_on(Nstack));
        // it opened, and fails later
        assert_eq!(c.for_search(|l| there(l).map(drop)), Nstack);
        assert_eq!(c.receives(), (Some(Nstack), None));
        c.failed(Nstack, First::Receiver, "no receiver");
        let why = "nstack cannot be used: no receiver";
        assert_eq!(c.receives(), (None, Some(why.into())));
        assert!(!c.moves_on(Nstack));
        assert_eq!(c.for_search(|l| there(l).map(drop)), Nstack);
        assert_eq!(c.receives(), (Some(Nstack), None), "tried again");
    }
}
