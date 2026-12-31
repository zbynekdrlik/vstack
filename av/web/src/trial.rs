use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use tracing::{info, warn};

/// Pictures that are of use for so long are the proof. A card can fail also with the first one.
const PROOF: Duration = Duration::from_secs(10);
/// After a longer time without one the proof begins again. A page gives several every second.
const PAUSE: Duration = Duration::from_secs(1);
/// So many ends of X in a row, without the proof in between, are no fault of the card. More are, because a card
/// can take X with it.
const EXCUSED: usize = 2;
/// An X server answers within milliseconds.
const PATIENCE: Duration = Duration::from_secs(2);
/// How a client of X begins: the order of its bytes, the version 11, and no right to come in. That it has none
/// is an answer too.
const HELLO: [u8; 12] = [b'l', 0, 11, 0, 0, 0, 0, 0, 0, 0, 0, 0];

/// Whether Chromium can draw on the graphics card. When it cannot, it can take the whole program with it, so a
/// file says so: it is there from the first page until the pictures were of use for a while. A start that
/// finds it draws on the processor, and the one after that tries the card again.
///
/// The program also ends when its X server does, and that is not the fault of the card. So the file names the
/// X server, and a start that finds another one, or none, tries the card. Only the third end in a row counts.
pub struct Trial {
    /// The X server of this trial is its last line. Those before it ended in the trials before. It is empty
    /// when no end of X is an excuse.
    file: PathBuf,
    /// The socket of the X server. Each one makes its own.
    socket: PathBuf,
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
    /// The file is in this directory. The socket is that of the X server on which the card draws. When it is
    /// not there, nothing is known about an end of X.
    pub fn new(store: &Path, socket: &Path) -> Self {
        Self {
            file: store.join("card-in-doubt"),
            socket: socket.into(),
            state: Mutex::new(State::New),
        }
    }

    /// Whether the card was of no use the last time. It stays so until [`Self::forget`] or the next page.
    pub fn failed_last_time(&self) -> bool {
        let Ok(said) = fs::read_to_string(&self.file) else {
            return false;
        };
        let Some(x_server) = said.lines().last() else {
            return true;
        };
        if Some(x_server) == self.x_server().as_deref() && self.x_answers().is_ok() {
            return true;
        }
        info!("X has ended while the card was on trial, so the card is tried again");
        false
    }

    /// The next start tries the card.
    pub fn forget(&self) {
        let _ = fs::remove_file(&self.file);
    }

    /// A page is opened now.
    pub fn begin(&self) {
        self.change(|state| match state {
            State::New => {
                let ended = fs::read_to_string(&self.file).unwrap_or_default();
                let excuse = match self.x_server() {
                    Some(x_server) if ended.lines().count() < EXCUSED => {
                        format!("{ended}{x_server}\n")
                    }
                    _ => String::new(),
                };
                self.write(&excuse);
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
                self.forget();
                State::Passed
            }
            State::InDoubt(_) => State::InDoubt(Some((now, now))),
            other => other,
        });
    }

    /// The pictures of the card are of no use.
    pub fn fail(&self) {
        self.change(|_| {
            self.write("");
            State::Failed
        });
    }

    /// Somebody stops the program. That is not the fault of the card, also when there was no picture yet: the
    /// servers of the pages may be switched off.
    pub fn stopped(&self) {
        self.change(|state| {
            if let State::InDoubt(_) = state {
                self.forget();
            }
            state
        });
    }

    fn change(&self, to: impl FnOnce(State) -> State) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        *state = to(*state);
    }

    /// What tells this X server from the others: when it made its socket.
    fn x_server(&self) -> Option<String> {
        let made = fs::metadata(&self.socket).ok()?.modified().ok()?;
        let made = made.duration_since(SystemTime::UNIX_EPOCH).ok()?;
        Some(made.as_nanos().to_string())
    }

    /// Whether the X server is still there. One that ends sends its clients away first and closes its socket
    /// last. In between it answers nobody. One that was killed leaves its socket.
    fn x_answers(&self) -> io::Result<()> {
        let mut x = UnixStream::connect(&self.socket)?;
        x.set_read_timeout(Some(PATIENCE))?;
        x.write_all(&HELLO)?;
        x.read_exact(&mut [0])
    }

    fn write(&self, excuse: &str) {
        if let Err(why) = fs::write(&self.file, excuse) {
            warn!("{} cannot be written: {why}", self.file.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs::{self, FileTimes};
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::thread::{self, sleep, JoinHandle};

    use super::*;

    /// A computer with an X server. Its times are seconds.
    struct Computer {
        dir: tempfile::TempDir,
        x: RefCell<Option<JoinHandle<()>>>,
        x_has_to_end: Arc<AtomicBool>,
    }

    fn at(time: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000 + time)
    }

    impl Computer {
        fn new() -> Self {
            let computer = Self {
                dir: tempfile::tempdir().unwrap(),
                x: RefCell::default(),
                x_has_to_end: Arc::default(),
            };
            computer.starts_x(1);
            computer
        }

        fn socket(&self) -> PathBuf {
            self.dir.path().join("X0")
        }

        /// This one answers nobody.
        fn socket_of(&self, time: u64) -> UnixListener {
            let _ = fs::remove_file(self.socket());
            let x = UnixListener::bind(self.socket()).unwrap();
            let times = FileTimes::new().set_modified(at(time));
            fs::set_times(self.socket(), times).unwrap();
            x
        }

        fn starts_x(&self, time: u64) {
            let x = self.socket_of(time);
            let has_to_end = Arc::clone(&self.x_has_to_end);
            let answers = move || {
                for client in x.incoming() {
                    if has_to_end.swap(false, Ordering::SeqCst) {
                        return;
                    }
                    let mut client = client.unwrap();
                    if client.read_exact(&mut [0; 12]).is_ok() {
                        // It lets nobody in.
                        client.write_all(&[0]).unwrap();
                    }
                }
            };
            self.x.replace(Some(thread::spawn(answers)));
        }

        /// It has no time to take its socket away.
        fn kills_x(&self) {
            self.x_has_to_end.store(true, Ordering::SeqCst);
            drop(UnixStream::connect(self.socket()).unwrap());
            self.x.take().unwrap().join().unwrap();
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
        fn begins(&self) -> Trial {
            let trial = self.trial();
            trial.begin();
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
        computer.begins();
        assert!(start().failed_last_time());
        start().forget();
        assert!(!start().failed_last_time(), "the card is tried again");
    }

    #[test]
    fn an_end_of_x_is_not_the_fault_of_the_card() {
        let computer = Computer::new();
        for ends_x in [Computer::ends_x, Computer::kills_x] {
            computer.starts_x(1);
            computer.begins();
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
    fn an_x_server_that_is_ending_does_not_count_any_more() {
        let computer = Computer::new();
        computer.begins();
        computer.kills_x();
        // Chromium is gone at once, and this one still puts the card down.
        let x = computer.socket_of(1);
        let end = thread::spawn(move || {
            sleep(Duration::from_millis(100));
            drop(x);
        });
        assert!(!computer.trial().failed_last_time());
        end.join().unwrap();
    }

    #[test]
    fn a_card_that_takes_x_with_it_is_found_out() {
        let computer = Computer::new();
        let ends_x = |time| {
            computer.begins();
            computer.starts_x(time);
            computer.trial().failed_last_time()
        };
        assert_eq!([2, 3, 4].map(ends_x), [false, false, true]);
        // The processor drew once.
        computer.trial().forget();
        assert!(!ends_x(5));
        // The pictures were of use for a while, so it begins from the start.
        let (trial, first) = (computer.begins(), Instant::now());
        for tenth in 0..=100 {
            trial.works(first + PROOF * tenth / 100);
        }
        assert_eq!([6, 7, 8].map(ends_x), [false, false, true]);
    }

    #[test]
    fn a_card_that_failed_is_not_excused_by_an_end_of_x() {
        let computer = Computer::new();
        computer.begins().fail();
        computer.starts_x(3);
        assert!(computer.trial().failed_last_time());
    }

    #[test]
    fn without_a_socket_nothing_is_known_about_x() {
        let computer = Computer::new();
        computer.ends_x();
        computer.begins();
        assert!(computer.trial().failed_last_time());
    }

    #[test]
    fn the_card_has_to_work_for_a_while() {
        let computer = Computer::new();
        let first = Instant::now();
        // The times of the pictures in milliseconds.
        let fails_after = |pictures: &mut dyn Iterator<Item = u64>| {
            computer.trial().forget();
            let trial = computer.begins();
            for time in pictures {
                trial.works(first + Duration::from_millis(time));
            }
            trial.begin();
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
        let trial = computer.begins();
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
        let trial = computer.begins();
        trial.stopped();
        assert!(!trial.failed_last_time());
    }
}
