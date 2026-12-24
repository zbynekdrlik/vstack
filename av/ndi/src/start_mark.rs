//! vstack#154 -- a start that may hang or crash, under a mark on the disk: the file is there while the
//! start runs, so the next process knows about a start that ended this one.
//!
//! The limit is an alarm of the system and its handler. A thread would wait for the loader's lock
//! before it counts, and a library that hangs while it is loaded holds that; so does `exit`.

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, Once};

/// How long a start may take. An NDI library takes about a second, with the end of the one before it.
pub const START_LIMIT_S: u32 = 10;
/// The process ends with it at the limit: systemd starts it again.
pub const EXIT_CODE: c_int = 82;

/// The end of a program's NDI that starts a library. Each has a mark of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Sender,
    /// The receivers of the picture on the operator's monitor.
    Monitor,
    /// The receivers of vdisplay's screens.
    Screens,
}

impl End {
    /// For the log.
    pub fn name(self) -> &'static str {
        match self {
            Self::Sender => "NDI sender",
            Self::Monitor => "NDI display",
            Self::Screens => "input",
        }
    }
}

const ENDS: usize = 3;

/// The marks that stand now, by [`End`], for [`take_back`], which may not allocate.
static STANDING: [AtomicPtr<c_char>; ENDS] = [const { AtomicPtr::new(null_mut()) }; ENDS];

/// The marks that were taken back, by [`End`]: none goes up any more.
static TAKEN: [AtomicBool; ENDS] = [const { AtomicBool::new(false) }; ENDS];

/// The limit is the process's: one start waits for the other.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
/// The [`End`] that the limit is for.
static LIMITED: AtomicUsize = AtomicUsize::new(0);

/// Removes the marks that stand: the process ends for a reason that has nothing to do with
/// the library that starts there. Safe in a signal handler.
pub fn take_back() {
    (0..STANDING.len()).for_each(take_back_at);
}

fn take_back_at(end: usize) {
    // before the look at what stands: a mark that goes up after that sees it
    TAKEN[end].store(true, Ordering::SeqCst);
    // SAFETY: `unlink` takes any pointer that is null or a path, and these live for ever
    unsafe { libc::unlink(STANDING[end].load(Ordering::SeqCst)) };
}

/// The limit (SIGALRM) ends the process and leaves the mark of what took too long. A stop from outside
/// (SIGTERM) says nothing about what starts: it takes the marks along, then ends the process as it
/// would anyway.
extern "C" fn ended(signal: c_int) {
    let to_blame = (signal == libc::SIGALRM).then(|| LIMITED.load(Ordering::Acquire));
    for end in 0..STANDING.len() {
        if to_blame != Some(end) {
            take_back_at(end);
        }
    }
    // SAFETY: only calls that a signal handler may make
    unsafe {
        if signal == libc::SIGALRM {
            libc::_exit(EXIT_CODE);
        }
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
    }
}

#[derive(Debug)]
pub struct StartMark {
    end: End,
    file: PathBuf,
    /// `file` for the handler. It stays: the handler may read it at any time, and there are two.
    path: &'static CStr,
    /// So many starts hold the mark up.
    starts: Mutex<u32>,
}

/// The mark is up until this is dropped, or until the last of them is.
#[derive(Debug)]
pub struct Standing<'a>(&'a StartMark);

impl Drop for Standing<'_> {
    fn drop(&mut self) {
        let mut starts = self.0.starts();
        *starts -= 1;
        if *starts == 0 {
            STANDING[self.0.end as usize].store(null_mut(), Ordering::Release);
            self.0.remove();
        }
    }
}

impl StartMark {
    pub fn new(end: End, file: PathBuf) -> Self {
        let path = CString::new(file.as_os_str().as_bytes()).unwrap_or_default();
        Self {
            end,
            file,
            path: Box::leak(path.into_boxed_c_str()),
            starts: Mutex::new(0),
        }
    }

    pub fn end(&self) -> End {
        self.end
    }

    fn starts(&self) -> MutexGuard<'_, u32> {
        self.starts.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether a start of `name` ended the process before.
    pub fn names(&self, name: &str) -> bool {
        let starts = self.starts();
        *starts == 0 && std::fs::read_to_string(&self.file).is_ok_and(|m| m == name)
    }

    /// Forgets a start that ended the process before.
    pub fn clear(&self) {
        let starts = self.starts();
        if *starts == 0 {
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

    /// Puts the mark up for a start of `name`. Without a mark there is no start: nothing would end the
    /// restarts.
    pub fn put(&self, name: &str) -> Result<Standing<'_>, String> {
        static CATCH: Once = Once::new();
        CATCH.call_once(|| {
            let handler = ended as extern "C" fn(c_int) as libc::sighandler_t;
            // SAFETY: a handler that keeps to what a handler may do. With no mark it ends the process
            // as without it.
            unsafe {
                // a program with an end of its own calls `take_back` there
                let mut own: libc::sigaction = std::mem::zeroed();
                libc::sigaction(libc::SIGTERM, null(), &mut own);
                if own.sa_sigaction == libc::SIG_DFL {
                    libc::signal(libc::SIGTERM, handler);
                }
                libc::signal(libc::SIGALRM, handler);
            }
        });
        let end = self.end as usize;
        let ends = || TAKEN[end].load(Ordering::SeqCst);
        {
            let mut starts = self.starts();
            if *starts == 0 {
                STANDING[end].store(self.path.as_ptr().cast_mut(), Ordering::SeqCst);
                // looked at before the write too: after it the process may not live to take it back
                let written = if ends() {
                    Ok(())
                } else {
                    std::fs::write(&self.file, name)
                };
                if let Err(e) = written {
                    STANDING[end].store(null_mut(), Ordering::SeqCst);
                    self.remove();
                    return Err(format!("{} not written: {e}", self.file.display()));
                }
            }
            *starts += 1;
        }
        // its drop needs the count
        let standing = Standing(self);
        if ends() {
            return Err("the program ends".into());
        }
        Ok(standing)
    }

    /// Runs `start` of `name` under the mark and the limit, one at a time in the process.
    pub fn run<T>(&self, name: &str, start: impl FnOnce() -> T) -> Result<T, String> {
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let _mark = self.put(name)?;
        LIMITED.store(self.end as usize, Ordering::Release);
        // SAFETY: the alarm is only this start's
        unsafe { libc::alarm(START_LIMIT_S) };
        let started = start();
        // SAFETY: takes the alarm back
        unsafe { libc::alarm(0) };
        Ok(started)
    }
}

/// Each test needs a process of its own, as nextest gives it: `take_back` is for good.
#[cfg(test)]
mod tests {
    use super::*;

    /// The limit is the process's: a second start under it would take the first one's away when it
    /// ends.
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
        let names = [End::Sender, End::Monitor, End::Screens].map(End::name);
        assert_eq!(names, ["NDI sender", "NDI display", "input"]);
    }

    /// Review of PR #165: the end of the thread took the mark down, so the next process began the same
    /// again. And what it leaves is no other thread's to take back.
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
        let first = mark.put("ours").unwrap();
        let second = mark.put("ours").unwrap();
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
        let _both = (sender.put("ours").unwrap(), monitor.put("ours").unwrap());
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
            let up_and_down = s.spawn(|| (0..20_000).any(|_| mark.put("ours").is_err()));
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
        let dir = tempfile::tempdir().unwrap();
        let mark = StartMark::new(End::Monitor, dir.path().join("missing/mark"));
        take_back();
        assert_eq!(mark.put("ours").unwrap_err(), "the program ends");
    }

    #[test]
    fn two_starts_at_once_have_no_mark_that_cannot_be_written() {
        let dir = tempfile::tempdir().unwrap();
        let mark = StartMark::new(End::Monitor, dir.path().join("missing/mark"));
        let started = || (0..20_000).filter(|_| mark.put("ours").is_ok()).count();
        std::thread::scope(|s| {
            let both = [s.spawn(started), s.spawn(started)];
            assert_eq!(both.map(|t| t.join().unwrap()), [0, 0]);
        });
    }
}
