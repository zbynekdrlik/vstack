//! vstack#154 -- the libraries of the process's receivers and of its list of sources. nstack is used
//! while it can be: a receiver for which it is missing or gives nothing goes on with the NDI SDK
//! ([`av_ndi::library_choice`]). One that ended a vdisplay is left alone by all, until a screen gets it
//! anew.

use crate::config::{Config, VideoLibrary};
use crate::pipeline::ndi_library;
use av_ndi::library_choice::NdiLibraryChoice;
use av_ndi::ndi::{NdiFinder, NdiLibrary};
use av_ndi::start_mark::{End, StartMark};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone)]
pub struct Libraries {
    /// It stands while nstack is on trial, for whichever receiver.
    mark: Arc<StartMark>,
    /// The lists of sources: the SDK's and nstack's.
    lists: [Arc<NdiLibraryChoice>; 2],
}

impl Libraries {
    /// `mark` is the file that stands while nstack is on trial.
    pub fn new(mark: PathBuf) -> Self {
        let mark = Arc::new(StartMark::new(End::Screens, mark));
        let list = |library| Arc::new(NdiLibraryChoice::under(mark.clone(), library));
        Self {
            lists: [NdiLibrary::Sdk, NdiLibrary::Nstack].map(list),
            mark,
        }
    }

    /// For a new receiver that wants `library`. It is its own: one that nstack gives nothing takes no
    /// picture from the others.
    pub fn receiver(&self, library: VideoLibrary) -> NdiLibraryChoice {
        NdiLibraryChoice::under(self.mark.clone(), ndi_library(library))
    }

    /// For a list of the sources that `library` sees.
    pub fn list(&self, library: VideoLibrary) -> &NdiLibraryChoice {
        let [sdk, nstack] = &self.lists;
        match library {
            VideoLibrary::Sdk => sdk,
            VideoLibrary::Nstack => nstack,
        }
    }

    /// The service is off: a list tries again what failed when it is on, but not what ended a vdisplay.
    /// The receivers are gone with it.
    pub fn stopped(&self) {
        self.list(VideoLibrary::Nstack).stopped();
    }

    /// nstack is chosen anew: also what ended a vdisplay is tried again.
    pub fn try_again(&self) {
        self.list(VideoLibrary::Nstack).want(NdiLibrary::Nstack);
    }
}

/// Whether a screen gets nstack by the change from `old` to `new`.
pub fn chosen_anew(old: &Config, new: &Config) -> bool {
    let has = |c: &Config, key: &str| {
        let screen = c.screens.get(key);
        screen.is_some_and(|s| s.video.library == VideoLibrary::Nstack)
    };
    new.screens.keys().any(|k| has(new, k) && !has(old, k))
}

/// The library to search and receive with now. One that is not in use yet starts here.
pub fn for_search(choice: &NdiLibraryChoice) -> VideoLibrary {
    match choice.for_search(|library| NdiFinder::with_library(library).map(drop)) {
        NdiLibrary::Sdk => VideoLibrary::Sdk,
        NdiLibrary::Nstack => VideoLibrary::Nstack,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ScreenConfig;

    fn config(libraries: &[(&str, VideoLibrary)]) -> Config {
        let screen = |library| {
            let mut c = ScreenConfig::default();
            c.video.library = library;
            c
        };
        Config {
            screens: libraries
                .iter()
                .map(|(key, l)| (key.to_string(), screen(*l)))
                .collect(),
            ..Config::default()
        }
    }

    #[test]
    fn a_screen_that_gets_nstack_chooses_it_anew() {
        use VideoLibrary::{Nstack, Sdk};
        let one = config(&[("A", Nstack), ("B", Sdk)]);
        for (old, new, anew) in [
            (&one, &one, false),
            (&one, &config(&[("A", Nstack)]), false),
            (&one, &config(&[("A", Sdk), ("B", Sdk)]), false),
            // the first one still has it
            (&one, &config(&[("A", Nstack), ("B", Nstack)]), true),
            (&config(&[("A", Sdk)]), &one, true),
            (&config(&[]), &one, true),
        ] {
            assert_eq!(chosen_anew(old, new), anew, "{old:?} {new:?}");
        }
    }

    #[test]
    fn a_library_that_ended_the_program_is_refused_by_all_and_one_that_failed_by_one() {
        use VideoLibrary::{Nstack, Sdk};
        let dir = tempfile::tempdir().unwrap();
        let mark = dir.path().join("mark");
        std::fs::write(&mark, "nstack").unwrap();
        let l = Libraries::new(mark);
        let refused = |c: &NdiLibraryChoice| c.problem().is_some();
        assert!(refused(l.list(Nstack)) && refused(&l.receiver(Nstack)));
        assert!(!refused(l.list(Sdk)) && !refused(&l.receiver(Sdk)));
        l.stopped();
        assert!(refused(l.list(Nstack)), "an off and on does not try it");
        l.try_again();
        assert!(!refused(l.list(Nstack)));
        let (one, other) = (l.receiver(Nstack), l.receiver(Nstack));
        one.for_search(|_| Err("no receiver"));
        assert!(refused(&one) && !refused(&other) && !refused(l.list(Nstack)));
        l.list(Nstack).for_search(|_| Err("no file"));
        assert!(refused(l.list(Nstack)));
        l.stopped();
        assert!(!refused(l.list(Nstack)));
    }
}
