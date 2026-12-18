//! vstack#101: say who aborted the capture program before it dies.
//!
//! PP cam7's capture died on 18.12.2026 with SIGABRT and not one line before it: no panic, no
//! glibc or C++ message, no core. [`install`] puts a SIGABRT handler in place that writes one line
//! to stderr (the journal): whether another process sent the signal (`kill`, its pid and uid) or
//! this process raised it (`abort()`), and the thread it hit, then the stack as glibc's
//! `backtrace_symbols_fd` prints it (module and offset, resolved offline against the release
//! binary). Then the signal's default action runs as before: the process dies with SIGABRT and the
//! unit restarts it.
//!
//! The handler allocates nothing and takes no lock: an abort from inside `malloc` (a heap check)
//! holds the allocator's lock, and a handler that allocated there would hang the capture instead of
//! letting it restart. It writes with `write(2)` from a stack buffer only, and the backtrace library
//! is loaded at [`install`] (its first use may allocate).

use std::os::raw::{c_int, c_void};

/// The most frames the backtrace prints.
const MAX_FRAMES: usize = 64;

extern "C" {
    fn backtrace(buffer: *mut *mut c_void, size: c_int) -> c_int;
    fn backtrace_symbols_fd(buffer: *const *mut c_void, size: c_int, fd: c_int);
}

/// Who raised the signal, from its `siginfo`: this process (its own `abort()` or `raise`) or
/// another one (`kill`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sender {
    ThisProcess,
    Other { pid: i32, uid: u32 },
}

/// The sender of a signal whose `siginfo` names `si_pid`/`si_uid`, in a process `own_pid`.
pub fn sender(si_pid: i32, si_uid: u32, own_pid: i32) -> Sender {
    if si_pid == own_pid {
        Sender::ThisProcess
    } else {
        Sender::Other {
            pid: si_pid,
            uid: si_uid,
        }
    }
}

/// A fixed buffer the handler formats its line into, with no allocation.
pub struct Line {
    buf: [u8; 256],
    len: usize,
}

impl Default for Line {
    fn default() -> Self {
        Self {
            buf: [0; 256],
            len: 0,
        }
    }
}

impl Line {
    /// Append bytes; what does not fit is cut (the line stays whole up to its end).
    pub fn push(&mut self, b: &[u8]) {
        let n = b.len().min(self.buf.len() - self.len);
        self.buf[self.len..self.len + n].copy_from_slice(&b[..n]);
        self.len += n;
    }

    /// Append a number in decimal.
    pub fn num(&mut self, v: i64) {
        let mut digits = [0u8; 20];
        let mut i = digits.len();
        let mut u = v.unsigned_abs();
        loop {
            i -= 1;
            digits[i] = b'0' + (u % 10) as u8;
            u /= 10;
            if u == 0 {
                break;
            }
        }
        if v < 0 {
            self.push(b"-");
        }
        self.push(&digits[i..]);
    }

    pub fn bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

/// The handler's line: `vcapture: SIGABRT <who> (si_code <c>) in thread <tid> '<name>'`.
pub fn abort_line(sender: Sender, si_code: i32, tid: i64, thread: &[u8]) -> Line {
    let mut l = Line::default();
    l.push(b"vcapture: SIGABRT ");
    match sender {
        Sender::ThisProcess => l.push(b"raised by this process (abort)"),
        Sender::Other { pid, uid } => {
            l.push(b"sent by another process: pid ");
            l.num(i64::from(pid));
            l.push(b" uid ");
            l.num(i64::from(uid));
        }
    }
    l.push(b" (si_code ");
    l.num(i64::from(si_code));
    l.push(b") in thread ");
    l.num(tid);
    l.push(b" '");
    let name = thread.split(|c| *c == 0).next().unwrap_or(&[]);
    l.push(name);
    l.push(b"'; its stack follows (vstack#101)\n");
    l
}

/// One `write(2)` of the whole line: a line this short (< PIPE_BUF) goes to the journal's stream
/// in one piece, and a handler has nothing better to do with a failed write.
fn write_line(fd: c_int, b: &[u8]) {
    // SAFETY: a valid buffer of b.len() bytes.
    unsafe { libc::write(fd, b.as_ptr().cast(), b.len()) };
}

extern "C" fn on_abort(_sig: c_int, info: *mut libc::siginfo_t, _ctx: *mut c_void) {
    // SAFETY (whole handler): the kernel passes a valid siginfo; every call below is
    // async-signal-safe (getpid, gettid, prctl, write) or was made safe by `install` (backtrace).
    unsafe {
        let (si_pid, si_uid, si_code) = if info.is_null() {
            (0, 0, 0)
        } else {
            ((*info).si_pid(), (*info).si_uid(), (*info).si_code)
        };
        let mut name = [0u8; 17];
        libc::prctl(libc::PR_GET_NAME, name.as_mut_ptr(), 0, 0, 0);
        let tid = libc::syscall(libc::SYS_gettid);
        let line = abort_line(sender(si_pid, si_uid, libc::getpid()), si_code, tid, &name);
        write_line(libc::STDERR_FILENO, line.bytes());
        let mut frames = [std::ptr::null_mut::<c_void>(); MAX_FRAMES];
        let n = backtrace(frames.as_mut_ptr(), MAX_FRAMES as c_int);
        backtrace_symbols_fd(frames.as_ptr(), n, libc::STDERR_FILENO);
        // the handler was reset (SA_RESETHAND): a signal another process sent is delivered again
        // with its default action when this returns; this process's own abort() raises it again
        libc::raise(libc::SIGABRT);
    }
}

/// Install the SIGABRT handler (once, at the start). An error leaves the default action.
pub fn install() -> std::io::Result<()> {
    // the first backtrace loads its unwinder (it may allocate): do it here, never in the handler
    let mut frames = [std::ptr::null_mut::<c_void>(); 4];
    // SAFETY: a valid buffer of 4 frames.
    unsafe { backtrace(frames.as_mut_ptr(), 4) };
    // SAFETY: a zeroed sigaction with our handler and flags; the old action is not needed.
    let r = unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = on_abort as *const () as usize;
        sa.sa_flags = libc::SA_SIGINFO | libc::SA_RESETHAND;
        libc::sigemptyset(&mut sa.sa_mask);
        libc::sigaction(libc::SIGABRT, &sa, std::ptr::null_mut())
    };
    if r != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
#[path = "abort_trace_tests.rs"]
mod tests;
