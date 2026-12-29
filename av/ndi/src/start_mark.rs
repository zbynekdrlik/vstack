//! vstack#154 -- a start that may hang or crash, under a mark on the disk: the file is there while the
//! start runs, so the next process knows about a start that ended this one.
//!
//! The limit is a timer of the system and a signal handler. A thread would wait for the loader's lock
//! before it counts, and a library that hangs while it is loaded holds that; so does `exit`.

use crate::library_choice::AGAIN_AFTER;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicPtr, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Mutex, MutexGuard, Once};
use std::time::{Duration, Instant};

/// How long a start may take. An NDI library takes about a second, with the end of the one before it.
pub const START_LIMIT_S: u32 = 10;
/// The process ends with it at the limit: systemd starts it again.
pub const EXIT_CODE: c_int = 82;

/// A start without the limit that takes this long hangs (vstack#168). Twice the limit: it may have waited
/// for one at the other end, which has av-ndi's own lock until its limit and is to blame then.
const HANGS_AFTER: Duration = Duration::from_secs(2 * START_LIMIT_S as u64);

/// The end of a program's NDI that starts a library. Each has a mark of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Sender,
    /// The receivers of the picture on the operator's monitor.
    Monitor,
    /// The receivers of vdisplay's screens.
    Screens,
    /// The outputs of a program that has nothing else (vstack#200).
    Outputs,
}

impl End {
    /// For the log.
    pub fn name(self) -> &'static str {
        match self {
            Self::Sender => "NDI sender",
            Self::Monitor => "NDI display",
            Self::Screens => "input",
            Self::Outputs => "NDI output",
        }
    }

    /// What it takes until a library that ended the program is tried again, where nothing takes its place
    /// ([`crate::library_choice::NdiLibraryChoice::only_nstack`]). For the status.
    pub(crate) fn tried_again(self) -> String {
        match self {
            Self::Sender => "to try it again, switch the NDI output off and on".into(),
            Self::Monitor => "to try it again, switch the camera off and on".into(),
            Self::Screens | Self::Outputs => format!(
                "it is tried again {} s after the start",
                AGAIN_AFTER.as_secs()
            ),
        }
    }

    /// Whether the program is nothing without it: vdisplay has nothing to show, a camera goes on without
    /// its monitor.
    pub(crate) fn is_all_there_is(self) -> bool {
        matches!(self, Self::Screens | Self::Outputs)
    }

    /// Whether the program ends when a thread of it panics. The outputs begin anew.
    fn ends_with_a_panic(self) -> bool {
        self == Self::Screens
    }

    /// Whether it sends. What only receives has more to come through than its start.
    pub(crate) fn sends(self) -> bool {
        matches!(self, Self::Sender | Self::Outputs)
    }
}

const ENDS: usize = 4;

/// The marks that stand now, by [`End`], for [`take_back`], which may not allocate.
static STANDING: [AtomicPtr<c_char>; ENDS] = [const { AtomicPtr::new(null_mut()) }; ENDS];

/// When the oldest start began that holds the mark up, by [`End`], in [`now_ms`]. 0 without one.
static BEGAN: [AtomicI64; ENDS] = [const { AtomicI64::new(0) }; ENDS];

/// The system's clock that only goes on. Safe in a signal handler.
fn now_ms() -> i64 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: a plain struct for the answer
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    now.tv_sec * 1000 + now.tv_nsec / 1_000_000
}

/// The marks that were taken back, by [`End`]: none goes up any more.
static TAKEN: [AtomicBool; ENDS] = [const { AtomicBool::new(false) }; ENDS];

/// One start waits for the other: they would share the loader and av-ndi's own lock, and the one that
/// waits there gets the blame for the other's time.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// Removes the marks that stand: the process ends for a reason that has nothing to do with
/// the library that starts there. Not the mark of one that hangs: whoever ends the process then does so
/// because of it, and the next one would hang again. Safe in a signal handler.
pub fn take_back() {
    (0..STANDING.len()).for_each(take_back_at);
}

fn take_back_at(end: usize) {
    // before the look at what stands: a mark that goes up after that sees it
    TAKEN[end].store(true, Ordering::SeqCst);
    let began = BEGAN[end].load(Ordering::SeqCst);
    if began != 0 && now_ms() - began >= HANGS_AFTER.as_millis() as i64 {
        return;
    }
    // SAFETY: `unlink` takes any pointer that is null or a path, and these live for ever
    unsafe { libc::unlink(STANDING[end].load(Ordering::SeqCst)) };
}

/// The limit (SIGALRM) ends the process and leaves the mark of what took too long.
extern "C" fn too_long(_: c_int, info: *mut libc::siginfo_t, _: *mut c_void) {
    // SAFETY: the system gives the signal's info, with the value that [`Limit::new`] put in
    let to_blame = unsafe { (*info).si_value() }.sival_ptr as usize;
    (0..STANDING.len())
        .filter(|end| *end != to_blame)
        .for_each(take_back_at);
    const WHY: &[u8] =
        b"a library did not come back in time: the program ends and leaves it alone (vstack#154)\n";
    let mut there = libc::pollfd {
        fd: libc::STDERR_FILENO,
        events: libc::POLLOUT,
        revents: 0,
    };
    // SAFETY: a signal handler may call all three
    unsafe {
        // only with room for it: nothing may hold the end up
        if libc::poll(&mut there, 1, 0) == 1 {
            libc::write(libc::STDERR_FILENO, WHY.as_ptr().cast(), WHY.len());
        }
        libc::_exit(EXIT_CODE)
    };
}

/// A stop from outside (SIGTERM) says nothing about what starts: it takes the marks along, then ends the
/// process as it would anyway.
extern "C" fn stopped(signal: c_int) {
    take_back();
    // SAFETY: only calls that a signal handler may make
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
    }
}

/// Ends the process after [`START_LIMIT_S`], unless it is dropped before. Each has a timer of its own:
/// several receivers may be on trial at once.
#[derive(Debug)]
struct Limit(libc::timer_t);

// SAFETY: the timer is the process's, any thread may delete it
unsafe impl Send for Limit {}
// SAFETY: a shared one has nothing to call
unsafe impl Sync for Limit {}

impl Limit {
    fn new(end: End) -> std::io::Result<Self> {
        // SAFETY: plain structs of the system, filled in as it asks
        unsafe {
            let mut what: libc::sigevent = std::mem::zeroed();
            what.sigev_notify = libc::SIGEV_SIGNAL;
            what.sigev_signo = libc::SIGALRM;
            what.sigev_value.sival_ptr = end as usize as *mut c_void;
            let mut timer: libc::timer_t = std::mem::zeroed();
            if libc::timer_create(libc::CLOCK_MONOTONIC, &mut what, &mut timer) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            let limit = Self(timer);
            let mut when: libc::itimerspec = std::mem::zeroed();
            when.it_value.tv_sec = START_LIMIT_S.into();
            if libc::timer_settime(timer, 0, &when, null_mut()) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(limit)
        }
    }
}

impl Drop for Limit {
    fn drop(&mut self) {
        // SAFETY: made by `new`, deleted once
        unsafe { libc::timer_delete(self.0) };
    }
}

#[derive(Debug)]
pub struct StartMark {
    end: End,
    file: PathBuf,
    /// `file` for the handler. It stays: the handler may read it at any time, and there are two.
    path: &'static CStr,
    /// When the starts began that hold the mark up, the oldest first.
    starts: Mutex<Vec<i64>>,
    /// With the program's start.
    made: Instant,
}

/// The mark is up until this is dropped, or until the last of them is. It stays for good when this
/// thread panics and the program ends with it: what the library gave may have caused it.
#[derive(Debug)]
pub struct Standing<'a> {
    mark: &'a StartMark,
    began: i64,
    limit: Option<Limit>,
    /// Its end tells [`watch`] that the start is over.
    _watched: Option<Sender<()>>,
}

/// Says once in the log that a start of `name` hangs, while the program goes on, until what it gives ends.
fn watch(end: End, name: &str) -> Option<Sender<()>> {
    let (standing, over) = channel::<()>();
    let (whose, name, began) = (end.name(), name.to_string(), Instant::now());
    let watches = move || {
        if over.recv_timeout(HANGS_AFTER) != Err(RecvTimeoutError::Timeout) {
            return;
        }
        let after = HANGS_AFTER.as_secs();
        tracing::warn!("{whose}: {name} has not come back for {after} s; the next start of the program leaves it alone (vstack#168)");
        let _ = over.recv();
        let after = began.elapsed().as_secs();
        tracing::info!("{whose}: {name} came back after {after} s");
    };
    let watcher = std::thread::Builder::new().name("ndi-library".into());
    watcher.spawn(watches).ok().map(|_| standing)
}

impl Drop for Standing<'_> {
    fn drop(&mut self) {
        // first: a mark that is down says nothing about a limit that ends the process
        self.limit = None;
        let mut starts = self.mark.starts();
        if let Some(this) = starts.iter().position(|began| *began == self.began) {
            starts.remove(this);
        }
        let standing = &STANDING[self.mark.end as usize];
        if std::thread::panicking() && self.mark.end.ends_with_a_panic() {
            standing.store(null_mut(), Ordering::SeqCst);
        } else if starts.is_empty() {
            // the file first: a stop in between finds nothing to take back, not a mark that stays
            self.mark.remove();
            standing.store(null_mut(), Ordering::SeqCst);
        }
        self.mark.note_the_oldest(&starts);
    }
}

impl StartMark {
    pub fn new(end: End, file: PathBuf) -> Self {
        let path = CString::new(file.as_os_str().as_bytes()).unwrap_or_default();
        Self {
            end,
            file,
            path: Box::leak(path.into_boxed_c_str()),
            starts: Mutex::new(Vec::new()),
            made: Instant::now(),
        }
    }

    /// The same as if it were made `ago`.
    #[cfg(test)]
    pub(crate) fn made(mut self, ago: Duration) -> Self {
        self.made -= ago;
        self
    }

    /// How long ago it was made.
    pub(crate) fn age(&self) -> Duration {
        self.made.elapsed()
    }

    pub fn end(&self) -> End {
        self.end
    }

    fn starts(&self) -> MutexGuard<'_, Vec<i64>> {
        self.starts.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn note_the_oldest(&self, starts: &[i64]) {
        let oldest = starts.first().copied().unwrap_or(0);
        BEGAN[self.end as usize].store(oldest, Ordering::SeqCst);
    }

    /// Whether a start of `name` ended the process before.
    pub fn names(&self, name: &str) -> bool {
        let starts = self.starts();
        starts.is_empty() && std::fs::read_to_string(&self.file).is_ok_and(|m| m == name)
    }

    /// Forgets a start that ended the process before.
    pub fn clear(&self) {
        let starts = self.starts();
        if starts.is_empty() {
            self.remove();
        }
    }

    fn remove(&self) {
        let removed = std::fs::remove_file(&self.file);
        if self.file.exists() {
            tracing::warn!(
                "{} stays, the next start will not try what it names: {removed:?}",
                self.file.display()
            );
        }
    }

    /// Puts the mark up for a start of `name`, with the limit when it is `limited`. Without a mark there
    /// is no start: nothing would end the restarts.
    pub fn put(&self, name: &str, limited: bool) -> Result<Standing<'_>, String> {
        static CATCH: Once = Once::new();
        CATCH.call_once(|| {
            let handler = stopped as extern "C" fn(c_int) as libc::sighandler_t;
            // SAFETY: handlers that keep to what a handler may do. With no mark `stopped` ends the
            // process as without it.
            unsafe {
                // a program with an end of its own calls `take_back` there
                let mut own: libc::sigaction = std::mem::zeroed();
                libc::sigaction(libc::SIGTERM, null(), &mut own);
                if own.sa_sigaction == libc::SIG_DFL {
                    libc::signal(libc::SIGTERM, handler);
                }
                let mut limit: libc::sigaction = std::mem::zeroed();
                let too_long: extern "C" fn(c_int, *mut libc::siginfo_t, *mut c_void) = too_long;
                limit.sa_sigaction = too_long as libc::sighandler_t;
                limit.sa_flags = libc::SA_SIGINFO;
                libc::sigaction(libc::SIGALRM, &limit, null_mut());
            }
        });
        let end = self.end as usize;
        let ends = || TAKEN[end].load(Ordering::SeqCst);
        let began = {
            let mut starts = self.starts();
            if starts.is_empty() {
                STANDING[end].store(self.path.as_ptr().cast_mut(), Ordering::SeqCst);
                // looked at before the write too: after it the process may not live to take it back
                let written = if ends() {
                    Ok(())
                } else {
                    // a new box has no folder for its state yet (vstack#184)
                    let folder = self.file.parent().map_or(Ok(()), std::fs::create_dir_all);
                    folder.and_then(|()| std::fs::write(&self.file, name))
                };
                if let Err(e) = written {
                    STANDING[end].store(null_mut(), Ordering::SeqCst);
                    self.remove();
                    return Err(format!("{} not written: {e}", self.file.display()));
                }
            }
            let began = now_ms();
            starts.push(began);
            self.note_the_oldest(&starts);
            began
        };
        // its drop needs the count
        let mut standing = Standing {
            mark: self,
            began,
            limit: None,
            _watched: None,
        };
        if ends() {
            return Err("the program ends".into());
        }
        if limited {
            let limit = Limit::new(self.end).map_err(|e| format!("no limit for the start: {e}"))?;
            standing.limit = Some(limit);
        } else {
            standing._watched = watch(self.end, name);
        }
        Ok(standing)
    }

    /// Runs `start` of `name` under the mark and the limit, one at a time in the process.
    pub fn run<T>(&self, name: &str, start: impl FnOnce() -> T) -> Result<T, String> {
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let _mark = self.put(name, true)?;
        Ok(start())
    }
}

/// Each test needs a process of its own, as nextest gives it: `take_back` is for good.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_wait_for_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let busy = AtomicBool::new(false);
        std::thread::scope(|s| {
            for (name, end) in [("one", End::Sender), ("two", End::Monitor)] {
                let (mark, busy) = (StartMark::new(end, dir.path().join(name)), &busy);
                s.spawn(move || {
                    for _ in 0..5 {
                        mark.run(name, || {
                            assert!(!busy.swap(true, Ordering::SeqCst), "{name} did not wait");
                            std::thread::sleep(std::time::Duration::from_millis(10));
                            assert!(dir_has(&mark, name));
                            busy.store(false, Ordering::SeqCst);
                        })
                        .unwrap();
                    }
                });
            }
        });
    }

    #[test]
    fn the_log_says_which_end_it_is() {
        let all = [End::Sender, End::Monitor, End::Screens, End::Outputs];
        assert_eq!(all.len(), ENDS);
        let names = all.map(End::name);
        assert_eq!(names, ["NDI sender", "NDI display", "input", "NDI output"]);
    }

    /// Review of PR #165: the end of the thread took the mark down, so the next process began the same
    /// again. And what it leaves is no other thread's to take back.
    /// vstack#184: three new cameras in Poprad had no settings folder, so nstack did not start there.
    #[test]
    fn the_first_mark_of_a_new_box_makes_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let mark = StartMark::new(End::Monitor, dir.path().join("state/vcapture/mark"));
        mark.run("ours", || assert!(dir_has(&mark, "ours")))
            .unwrap();
        assert!(!mark.file.exists());
    }

    #[test]
    fn a_panic_under_a_mark_leaves_it() {
        let dir = tempfile::tempdir().unwrap();
        let mark = StartMark::new(End::Screens, dir.path().join("mark"));
        let start = || mark.run("ours", || panic!("the library gave something odd"));
        let panicked = std::thread::scope(|s| s.spawn(start).join());
        assert!(panicked.is_err());
        take_back();
        assert!(mark.names("ours"));
    }

    /// Second review of PR #165: a camera goes on without the thread of its monitor.
    #[test]
    fn a_panic_that_ends_no_program_takes_the_mark_down() {
        let dir = tempfile::tempdir().unwrap();
        let mark = StartMark::new(End::Monitor, dir.path().join("mark"));
        let start = || mark.run("ours", || panic!("the picture could not be drawn"));
        assert!(std::thread::scope(|s| s.spawn(start).join()).is_err());
        assert!(!mark.file.exists());
    }

    /// A program that ends in its own way at a SIGTERM goes on to do so.
    #[test]
    fn a_program_s_own_end_stays() {
        extern "C" fn own(_: c_int) {}
        let handler = || {
            let mut now: libc::sigaction = unsafe { std::mem::zeroed() };
            unsafe { libc::sigaction(libc::SIGTERM, null(), &mut now) };
            now.sa_sigaction
        };
        let own = own as extern "C" fn(c_int) as libc::sighandler_t;
        unsafe { libc::signal(libc::SIGTERM, own) };
        let dir = tempfile::tempdir().unwrap();
        let mark = StartMark::new(End::Screens, dir.path().join("mark"));
        mark.run("ours", || ()).unwrap();
        assert_eq!(handler(), own);
    }

    fn dir_has(mark: &StartMark, name: &str) -> bool {
        std::fs::read_to_string(&mark.file).is_ok_and(|m| m == name)
    }

    #[test]
    fn a_mark_stands_until_the_last_start_ends() {
        let dir = tempfile::tempdir().unwrap();
        let mark = StartMark::new(End::Monitor, dir.path().join("mark"));
        let first = mark.put("ours", false).unwrap();
        let second = mark.put("ours", false).unwrap();
        drop(first);
        mark.clear();
        assert!(dir_has(&mark, "ours"), "the other start still runs");
        assert!(!mark.names("ours"), "it did not end this process");
        drop(second);
        assert!(!mark.file.exists());
        // one that a process before this one left
        std::fs::write(&mark.file, "ours").unwrap();
        assert!(mark.names("ours") && !mark.names("another"));
        mark.clear();
        assert!(!mark.names("ours"));
    }

    /// Review of v1.9.45: the camera's card could not be opened while the monitor's library started,
    /// and the library got the blame.
    #[test]
    fn a_mark_is_taken_back_when_the_process_ends_for_another_reason() {
        let dir = tempfile::tempdir().unwrap();
        let sender = StartMark::new(End::Sender, dir.path().join("sender"));
        let monitor = StartMark::new(End::Monitor, dir.path().join("monitor"));
        let _both = (
            sender.put("ours", false).unwrap(),
            monitor.put("ours", false).unwrap(),
        );
        take_back();
        assert!(!sender.file.exists() && !monitor.file.exists());
        // nor by a start that begins while the process is on its way out
        assert!(monitor.run("ours", || panic!("it started")).is_err());
        assert!(!monitor.file.exists());
    }

    #[test]
    fn a_mark_of_a_process_before_this_one_is_not_taken_back() {
        let dir = tempfile::tempdir().unwrap();
        let mark = StartMark::new(End::Monitor, dir.path().join("mark"));
        std::fs::write(&mark.file, "ours").unwrap();
        take_back();
        assert!(mark.names("ours"));
    }

    /// Review of v1.9.45: a card that refuses at once ended the process while the mark was written.
    #[test]
    fn no_mark_stays_that_goes_up_while_the_process_ends() {
        let dir = tempfile::tempdir().unwrap();
        let mark = StartMark::new(End::Monitor, dir.path().join("mark"));
        let refused = std::thread::scope(|s| {
            let up_and_down = s.spawn(|| (0..20_000).any(|_| mark.put("ours", false).is_err()));
            std::thread::sleep(std::time::Duration::from_millis(20));
            take_back();
            up_and_down.join().unwrap()
        });
        assert!(refused, "no start after the end");
        assert!(!mark.file.exists());
    }

    /// Review of v1.9.45: the process could end between the write and the look at whether it ends. A
    /// file that cannot be written shows which came first.
    #[test]
    fn no_mark_is_written_once_the_process_ends() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let mark = StartMark::new(End::Monitor, file.path().join("mark"));
        take_back();
        assert_eq!(mark.put("ours", false).unwrap_err(), "the program ends");
    }

    #[test]
    fn two_starts_at_once_have_no_mark_that_cannot_be_written() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let mark = StartMark::new(End::Monitor, file.path().join("mark"));
        let started = || {
            (0..20_000)
                .filter(|_| mark.put("ours", false).is_ok())
                .count()
        };
        std::thread::scope(|s| {
            let both = [s.spawn(started), s.spawn(started)];
            assert_eq!(both.map(|t| t.join().unwrap()), [0, 0]);
        });
    }
}
