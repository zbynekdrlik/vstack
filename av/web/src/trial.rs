use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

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
    pub fn new(store: &Path, _socket: &Path) -> Self {
        Self {
            file: store.join("card-in-doubt"),
            state: Mutex::new(State::New),
        }
    }

    /// Whether the card was of no use the last time. Only the first who asks hears it.
    pub fn failed_last_time(&self) -> bool {
        std::fs::remove_file(&self.file).is_ok()
    }

    /// The next start tries the card again.
    pub fn forget(&self) {
        let _ = std::fs::remove_file(&self.file);
    }

    /// A page is opened now.
    pub fn begin(&self, _now: SystemTime) {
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
    use std::cell::RefCell;
    use std::fs::{self, File, FileTimes};
    use std::os::unix::net::UnixListener;

    use super::*;

    /// A computer with an X server. Its times are seconds.
    struct Computer {
        dir: tempfile::TempDir,
        x: RefCell<Option<UnixListener>>,
    }

    fn at(time: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000 + time)
    }

    impl Computer {
        fn new() -> Self {
            let computer = Self {
                dir: tempfile::tempdir().unwrap(),
                x: RefCell::default(),
            };
            computer.starts_x(1);
            computer
        }

        fn socket(&self) -> PathBuf {
            self.dir.path().join("X0")
        }

        fn starts_x(&self, time: u64) {
            let _ = fs::remove_file(self.socket());
            self.x
                .replace(Some(UnixListener::bind(self.socket()).unwrap()));
            let times = FileTimes::new().set_modified(at(time));
            fs::set_times(self.socket(), times).unwrap();
        }

        /// It has no time to take its socket away.
        fn kills_x(&self) {
            self.x.take().unwrap();
        }

        fn ends_x(&self) {
            self.kills_x();
            fs::remove_file(self.socket()).unwrap();
        }

        /// The program is started.
        fn trial(&self) -> Trial {
            Trial::new(self.dir.path(), &self.socket())
        }

        /// The program is started, and it opens a page.
        fn begins(&self, time: u64) -> Trial {
            let trial = self.trial();
            trial.begin(at(time));
            let file = File::options().append(true).open(&trial.file).unwrap();
            file.set_modified(at(time)).unwrap();
            trial
        }
    }

    #[test]
    fn after_a_start_without_a_picture_the_processor_draws_once() {
        let computer = Computer::new();
        let start = || computer.trial();
        assert!(!start().failed_last_time(), "nothing is known yet");
        // Before the first page nobody can expect a picture.
        drop(start());
        assert!(!start().failed_last_time());
        computer.begins(2);
        assert!(start().failed_last_time());
        start().forget();
        assert!(!start().failed_last_time(), "the card is tried again");
    }

    #[test]
    fn an_end_of_x_is_not_the_fault_of_the_card() {
        let computer = Computer::new();
        for ends_x in [Computer::ends_x, Computer::kills_x] {
            computer.starts_x(1);
            computer.begins(200);
            ends_x(&computer);
            assert!(!computer.trial().failed_last_time());
            // That start ends too, because there is no X server yet. The next one still has to know.
            computer.starts_x(201);
            assert!(!computer.trial().failed_last_time());
            computer.starts_x(1);
            assert!(computer.trial().failed_last_time(), "it was not X");
            computer.trial().forget();
        }
    }

    #[test]
    fn a_card_that_takes_x_with_it_is_found_out() {
        let computer = Computer::new();
        let ends_x_after = |time| {
            computer.begins(time);
            computer.starts_x(time + 1);
            computer.trial().failed_last_time()
        };
        // The desktop is started anew now and then, while no page can be loaded.
        assert_eq!([100, 160, 220].map(ends_x_after), [false; 3]);
        // It ends again just after a page was opened.
        assert!(ends_x_after(279));
        computer.trial().forget();
        // The clock was set back in between.
        assert_eq!([500, 400].map(ends_x_after), [false, true]);
    }

    #[test]
    fn a_card_that_failed_is_not_excused_by_an_end_of_x() {
        let computer = Computer::new();
        computer.begins(2).fail();
        computer.starts_x(3);
        assert!(computer.trial().failed_last_time());
    }

    #[test]
    fn a_card_that_takes_the_computer_with_it_is_found_out() {
        let computer = Computer::new();
        let file = computer.begins(100).file;
        // The computer was started anew.
        let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap();
        let said = fs::read_to_string(&file).unwrap();
        fs::write(&file, said.replace(boot.trim(), "the last one")).unwrap();
        computer.starts_x(200);
        assert!(computer.trial().failed_last_time());
    }

    #[test]
    fn without_a_socket_nothing_is_known_about_x() {
        let computer = Computer::new();
        computer.ends_x();
        computer.begins(2);
        assert!(computer.trial().failed_last_time());
    }

    #[test]
    fn the_card_has_to_work_for_a_while() {
        let computer = Computer::new();
        let first = Instant::now();
        // The times of the pictures in milliseconds.
        let fails_after = |pictures: &mut dyn Iterator<Item = u64>| {
            computer.trial().forget();
            let trial = computer.begins(2);
            for time in pictures {
                trial.works(first + Duration::from_millis(time));
            }
            trial.begin(at(3));
            computer.trial().failed_last_time()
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
        let computer = Computer::new();
        let trial = computer.begins(2);
        let works = |from: Instant| {
            for tenth in 0..=100 {
                trial.works(from + PROOF * tenth / 100);
            }
        };
        let first = Instant::now();
        works(first);
        trial.fail();
        works(first + PROOF);
        trial.stopped();
        assert!(trial.failed_last_time());
    }

    #[test]
    fn a_stop_says_nothing_about_the_card() {
        let computer = Computer::new();
        let trial = computer.begins(2);
        trial.stopped();
        assert!(!trial.failed_last_time());
    }
}
