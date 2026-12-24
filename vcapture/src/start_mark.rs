//! vstack#154 -- a start that may hang or crash, under a mark on the disk: the file is there while the
//! start runs, so the next process knows about a start that ended this one.
//!
//! The limit is an alarm of the system and its handler. A thread would wait for the loader's lock
//! before it counts, and a library that hangs while it is loaded holds that; so does `exit`.

use std::ffi::CString;
use std::os::raw::{c_char, c_int};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::Mutex;

/// How long a start may take. An NDI library takes about a second, with the end of the one before it.
pub const START_LIMIT_S: u32 = 10;
/// The process ends with it at the limit, as at a wedged NDI send: systemd starts it again.
pub const EXIT_CODE: c_int = crate::ndi_send_thread::NDI_SEND_WEDGE_EXIT_CODE;

/// The limit and the signals are the process's, so one start waits for the other.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// The mark's path for [`ended`], which may not allocate.
static MARK: AtomicPtr<c_char> = AtomicPtr::new(null_mut());

/// The limit (SIGALRM) ends the process and leaves the mark. A stop from outside (SIGTERM) says
/// nothing about what starts: it takes the mark along, then ends the process as it would anyway.
extern "C" fn ended(signal: c_int) {
    // SAFETY: only calls that a signal handler may make; `unlink` takes any pointer that is null or
    // a path
    unsafe {
        if signal == libc::SIGALRM {
            libc::_exit(EXIT_CODE);
        }
        libc::unlink(MARK.load(Ordering::Acquire));
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
    }
}

#[derive(Debug)]
pub struct StartMark(PathBuf);

impl StartMark {
    pub fn new(file: PathBuf) -> Self {
        Self(file)
    }

    /// Whether a start of `name` ended the process before.
    pub fn names(&self, name: &str) -> bool {
        std::fs::read_to_string(&self.0).is_ok_and(|m| m == name)
    }

    pub fn clear(&self) {
        let removed = std::fs::remove_file(&self.0);
        if self.0.exists() {
            tracing::warn!(
                "{} stays, the next start will not try what it names: {removed:?}",
                self.0.display()
            );
        }
    }

    /// Runs `start` of `name` under the mark, one at a time in the process. Without a mark there is no
    /// start: nothing would end the restarts.
    pub fn run<T>(&self, name: &str, start: impl FnOnce() -> T) -> Result<T, String> {
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let handler = ended as extern "C" fn(c_int) as libc::sighandler_t;
        MARK.store(c_path(&self.0), Ordering::Release);
        // SAFETY: a handler that keeps to what a handler may do
        let stop = unsafe { libc::signal(libc::SIGTERM, handler) };
        let done = std::fs::write(&self.0, name)
            .map_err(|e| format!("{} not written: {e}", self.0.display()))
            .map(|()| {
                // SAFETY: as above, and the alarm is only this start's
                unsafe {
                    libc::signal(libc::SIGALRM, handler);
                    libc::alarm(START_LIMIT_S);
                }
                let started = start();
                // SAFETY: takes the alarm back
                unsafe { libc::alarm(0) };
                started
            });
        self.clear();
        // SAFETY: what was there before
        unsafe { libc::signal(libc::SIGTERM, stop) };
        done
    }
}

/// `path` for the handler. It stays: the handler may read it at any time, and starts are few.
fn c_path(path: &Path) -> *mut c_char {
    CString::new(path.as_os_str().as_bytes()).map_or(null_mut(), CString::into_raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    /// The limit and the signals are the process's: a second start under them would take the first
    /// one's limit away when it ends.
    #[test]
    fn starts_wait_for_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let busy = AtomicBool::new(false);
        std::thread::scope(|s| {
            for name in ["one", "two", "three"] {
                let (mark, busy) = (StartMark::new(dir.path().join(name)), &busy);
                s.spawn(move || {
                    mark.run(name, || {
                        assert!(!busy.swap(true, Ordering::SeqCst), "{name} did not wait");
                        std::thread::sleep(std::time::Duration::from_millis(20));
                        assert!(mark.names(name));
                        busy.store(false, Ordering::SeqCst);
                    })
                    .unwrap();
                });
            }
        });
    }
}
