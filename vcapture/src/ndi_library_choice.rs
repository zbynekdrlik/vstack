//! vstack#154 -- which library the camera's NDI goes out with: what the config wants, what sends now,
//! and why it is not the same. Shared by the settings' API, the thread that owns the NDI sender and
//! the status. Pure: the sender comes in as closures.

use crate::camera_config::SenderLibrary;
use std::fmt::Display;
use std::sync::{Mutex, MutexGuard};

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

    /// The config's choice from now on. One that was refused is tried again: its file may be there
    /// by now.
    pub fn want(&self, library: SenderLibrary) {
        let mut s = self.lock();
        s.wanted = library;
        s.refused = None;
    }

    /// The camera starts: a sender of the wanted library, or of the NDI SDK when that cannot be used,
    /// so a missing file never costs the camera its NDI.
    pub fn open<S, E: Display>(
        &self,
        mut open: impl FnMut(SenderLibrary) -> Result<S, E>,
    ) -> Result<S, E> {
        let wanted = self.lock().wanted;
        let (sends, sender, refused) = match open(wanted) {
            Err(e) if wanted != SenderLibrary::Sdk => {
                let sender = open(SenderLibrary::Sdk)?;
                (SenderLibrary::Sdk, sender, Some(format!("{e:#}")))
            }
            sender => (wanted, sender?, None),
        };
        self.note(wanted, sends, refused);
        Ok(sender)
    }

    /// Between two frames: when the config wants another library than the one that sends, `change`
    /// goes over to it. `change` fails with the old one still sending. Tried once for each choice.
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

#[cfg(test)]
mod tests {
    use super::*;
    use SenderLibrary::{Nstack, Sdk};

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
        assert_eq!(c.open(|_| Err::<(), _>("no SDK")), Err("no SDK"));
        assert_eq!(c.now(), (None, None));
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
