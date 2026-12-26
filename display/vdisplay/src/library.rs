//! vstack#154 -- nstack for the process's receivers and for its list of sources. Nothing takes its place
//! ([`av_ndi::library_choice`]): a receiver for which it is missing or gives nothing tries it again until
//! it works, and the status says why. One that ended a vdisplay is left alone by all for a minute.

use av_ndi::library_choice::NdiLibraryChoice;
use av_ndi::ndi::{NdiFinder, NdiLibrary};
use av_ndi::start_mark::{End, StartMark};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone)]
pub struct Library {
    /// It stands while the library is on trial, for whichever receiver.
    mark: Arc<StartMark>,
    list: Arc<NdiLibraryChoice>,
}

impl Library {
    /// `mark` is the file that stands while the library is on trial.
    pub fn new(mark: PathBuf) -> Self {
        let mark = Arc::new(StartMark::new(End::Screens, mark));
        Self {
            list: Arc::new(NdiLibraryChoice::only_nstack(mark.clone())),
            mark,
        }
    }

    /// For a new receiver. It is its own: one that the library gives nothing takes no picture from the
    /// others.
    pub fn receiver(&self) -> NdiLibraryChoice {
        NdiLibraryChoice::only_nstack(self.mark.clone())
    }

    /// For the list of sources.
    pub fn list(&self) -> &NdiLibraryChoice {
        &self.list
    }

    /// The service is off, and the receivers are gone with it: the next on tries it at once, also one
    /// that ended a vdisplay.
    pub fn switched_off(&self) {
        self.list.want(NdiLibrary::Nstack);
        self.list.stopped();
    }
}

/// Starts the library for `choice` where it is not in use yet.
pub fn start(choice: &NdiLibraryChoice) -> NdiLibrary {
    choice.for_search(|library| NdiFinder::with_library(library).map(drop))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_library_that_ended_the_program_is_refused_by_all_and_one_that_failed_by_one() {
        let dir = tempfile::tempdir().unwrap();
        let mark = dir.path().join("mark");
        std::fs::write(&mark, "nstack").unwrap();
        let l = Library::new(mark.clone());
        let refused = |c: &NdiLibraryChoice| c.problem().is_some();
        assert!(refused(l.list()) && refused(&l.receiver()));
        l.switched_off();
        assert!(!refused(l.list()) && !refused(&l.receiver()));
        assert!(!mark.exists());
        let (one, other) = (l.receiver(), l.receiver());
        one.for_search(|_| Err("no receiver"));
        assert!(refused(&one) && !refused(&other) && !refused(l.list()));
        l.list().for_search(|_| Err("no file"));
        assert!(refused(l.list()));
        l.switched_off();
        assert_eq!(l.list().now(), (None, None));
    }
}
