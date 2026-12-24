//! vstack#154 -- the libraries of the process's receivers and of its list of sources. nstack is used
//! while it can be: one that is missing, gives no receiver or ended a vdisplay at its start leaves its
//! screens to the NDI SDK ([`av_ndi::library_choice`]), until a screen gets it anew.

use crate::config::{Config, VideoLibrary};
use av_ndi::library_choice::NdiLibraryChoice;
use av_ndi::ndi::{NdiFinder, NdiLibrary};
use av_ndi::start_mark::End;
use std::path::PathBuf;
use std::sync::Arc;

/// What the receivers of each library use. Receivers of one library share it.
#[derive(Clone)]
pub struct Libraries {
    sdk: Arc<NdiLibraryChoice>,
    nstack: Arc<NdiLibraryChoice>,
}

impl Libraries {
    /// `mark` is the file that stands while nstack starts.
    pub fn new(mark: PathBuf) -> Self {
        let choice = |library| {
            let choice = NdiLibraryChoice::new(End::Screens, library, mark.clone());
            Arc::new(choice)
        };
        Self {
            sdk: choice(NdiLibrary::Sdk),
            nstack: choice(NdiLibrary::Nstack),
        }
    }

    /// What a receiver uses that wants `library`.
    pub fn of(&self, library: VideoLibrary) -> &Arc<NdiLibraryChoice> {
        match library {
            VideoLibrary::Sdk => &self.sdk,
            VideoLibrary::Nstack => &self.nstack,
        }
    }

    /// Why `library` is not used although screens want it.
    pub fn problem(&self, library: VideoLibrary) -> Option<String> {
        self.of(library).problem()
    }

    /// The service is off: what failed is tried again when it is on, but not what ended a vdisplay.
    pub fn stopped(&self) {
        self.nstack.stopped();
    }

    /// The config changes from `old` to `new`: a screen that gets nstack tries it again.
    pub fn follow(&self, old: &Config, new: &Config) {
        let has = |c: &Config, key: &str| {
            let screen = c.screens.get(key);
            screen.is_some_and(|s| s.video.library == VideoLibrary::Nstack)
        };
        if new.screens.keys().any(|k| has(new, k) && !has(old, k)) {
            self.nstack.want(NdiLibrary::Nstack);
        }
    }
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
    fn a_screen_that_gets_nstack_tries_it_again() {
        use VideoLibrary::{Nstack, Sdk};
        let dir = tempfile::tempdir().unwrap();
        let mark = dir.path().join("mark");
        std::fs::write(&mark, "nstack").unwrap();
        let l = Libraries::new(mark);
        let refused = || l.problem(Nstack).is_some();
        assert!(refused(), "it ended the process before this one");
        assert_eq!(l.problem(Sdk), None);
        let one = config(&[("A", Nstack), ("B", Sdk)]);
        for (old, new) in [
            (&one, &one),
            (&one, &config(&[("A", Nstack)])),
            (&one, &config(&[("A", Sdk), ("B", Sdk)])),
        ] {
            l.follow(old, new);
            assert!(refused());
        }
        // the first one still has it
        l.follow(&one, &config(&[("A", Nstack), ("B", Nstack)]));
        assert!(!refused());
        for old in [config(&[("A", Sdk)]), config(&[])] {
            l.of(Nstack).for_search(|_| Err("no file"));
            assert!(refused());
            l.follow(&old, &config(&[("A", Nstack)]));
            assert!(!refused());
        }
    }
}
