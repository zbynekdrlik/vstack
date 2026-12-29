use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use tracing::warn;

/// Pictures that are of use for so long are the proof. A card can fail also with the first one.
const PROOF: Duration = Duration::from_secs(10);
/// After a longer time without one the proof begins again. A page gives several every second.
const PAUSE: Duration = Duration::from_secs(1);

/// Whether Chromium can draw on the graphics card. When it cannot, it can take the whole program with it, so a
/// file says so: it is there from the first page until the pictures were of use for a while. A start that
/// finds it draws on the processor, and the one after that tries the card again.
pub struct Trial {
    file: PathBuf,
    state: Mutex<State>,
}

#[derive(Clone, Copy)]
enum State {
    /// There was no page yet.
    New,
    /// The time of the first picture that was of use, and of the last one.
    InDoubt(Option<(Instant, Instant)>),
    Passed,
    Failed,
}

impl Trial {
    /// The file is in this directory.
    pub fn new(store: &Path) -> Self {
        Self {
            file: store.join("card-in-doubt"),
            state: Mutex::new(State::New),
        }
    }

    /// Whether the card was of no use the last time. Only the first who asks hears it.
    pub fn failed_last_time(&self) -> bool {
        std::fs::remove_file(&self.file).is_ok()
    }

    /// A page is opened now.
    pub fn begin(&self) {
        self.change(|state| match state {
            State::New => {
                self.write();
                State::InDoubt(None)
            }
            other => other,
        });
    }

    /// A picture of the card was of use.
    pub fn works(&self, now: Instant) {
        self.change(|state| match state {
            State::InDoubt(Some((first, last))) if now - last < PAUSE => {
                if now - first < PROOF {
                    return State::InDoubt(Some((first, now)));
                }
                self.failed_last_time();
                State::Passed
            }
            State::InDoubt(_) => State::InDoubt(Some((now, now))),
            other => other,
        });
    }

    /// The pictures of the card are of no use.
    pub fn fail(&self) {
        self.change(|_| {
            self.write();
            State::Failed
        });
    }

    /// Somebody stops the program. That is not the fault of the card, also when there was no picture yet: the
    /// servers of the pages may be switched off.
    pub fn stopped(&self) {
        self.change(|state| {
            if let State::InDoubt(_) = state {
                self.failed_last_time();
            }
            state
        });
    }

    fn change(&self, to: impl FnOnce(State) -> State) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        *state = to(*state);
    }

    fn write(&self) {
        if let Err(why) = std::fs::write(&self.file, "") {
            warn!("{} cannot be written: {why}", self.file.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn after_a_start_without_a_picture_the_processor_draws_once() {
        let store = tempfile::tempdir().unwrap();
        let start = || Trial::new(store.path());
        assert!(!start().failed_last_time(), "nothing is known yet");
        // Before the first page nobody can expect a picture.
        drop(start());
        assert!(!start().failed_last_time());
        start().begin();
        assert!(start().failed_last_time());
        assert!(!start().failed_last_time(), "the card is tried again");
    }

    #[test]
    fn the_card_has_to_work_for_a_while() {
        let store = tempfile::tempdir().unwrap();
        let first = Instant::now();
        // The times of the pictures in milliseconds.
        let fails_after = |pictures: &mut dyn Iterator<Item = u64>| {
            let trial = Trial::new(store.path());
            trial.begin();
            for time in pictures {
                trial.works(first + Duration::from_millis(time));
            }
            trial.begin();
            Trial::new(store.path()).failed_last_time()
        };
        assert!(fails_after(&mut (0..10_000).step_by(200)));
        assert!(!fails_after(&mut (0..=10_000).step_by(200)));
        // It is not the same when it gives a picture now and then, for every new tab one.
        assert!(fails_after(&mut (0..60_000).step_by(7_000)));
        // After a pause of a second it begins again.
        let late = (0..5_000).chain(5_800..15_800);
        assert!(fails_after(&mut late.step_by(200)));
        let later = (0..5_000).chain(5_800..=15_800);
        assert!(!fails_after(&mut later.step_by(200)));
    }

    #[test]
    fn a_card_that_failed_does_not_pass_any_more() {
        let store = tempfile::tempdir().unwrap();
        let trial = Trial::new(store.path());
        let works = |from: Instant| {
            for tenth in 0..=100 {
                trial.works(from + PROOF * tenth / 100);
            }
        };
        let first = Instant::now();
        trial.begin();
        works(first);
        trial.fail();
        works(first + PROOF);
        trial.stopped();
        assert!(trial.failed_last_time());
    }

    #[test]
    fn a_stop_says_nothing_about_the_card() {
        let store = tempfile::tempdir().unwrap();
        let trial = Trial::new(store.path());
        trial.begin();
        trial.stopped();
        assert!(!trial.failed_last_time());
    }
}
