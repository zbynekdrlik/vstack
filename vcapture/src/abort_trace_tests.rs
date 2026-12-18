use super::*;
use std::io::Read;
use std::os::fd::FromRawFd;

#[test]
fn the_sender_is_this_process_only_when_it_names_our_pid() {
    assert_eq!(sender(41, 0, 41), Sender::ThisProcess);
    assert_eq!(sender(7, 1000, 41), Sender::Other { pid: 7, uid: 1000 });
}

#[test]
fn numbers_and_cut_lines_format_without_allocation() {
    let mut l = Line::default();
    l.num(0);
    l.push(b" ");
    l.num(-12);
    l.push(b" ");
    l.num(i64::MAX);
    assert_eq!(l.bytes(), b"0 -12 9223372036854775807");
    let mut l = Line::default();
    l.push(&[b'x'; 300]);
    assert_eq!(l.bytes().len(), 256, "cut at the buffer, never past it");
    // a second push past what is left is cut to what is left
    let mut l = Line::default();
    l.push(&[b'a'; 200]);
    l.push(&[b'b'; 100]);
    assert_eq!(l.bytes().len(), 256);
    assert_eq!(&l.bytes()[198..202], b"aabb");
}

#[test]
fn the_line_names_the_sender_the_code_and_the_thread() {
    let l = abort_line(Sender::ThisProcess, -6, 182559, b"jxs-send\0\0\0");
    assert_eq!(
        std::str::from_utf8(l.bytes()).unwrap(),
        "vcapture: SIGABRT raised by this process (abort) (si_code -6) in thread 182559 'jxs-send'; its stack follows (vstack#101)\n"
    );
    let l = abort_line(Sender::Other { pid: 4321, uid: 0 }, 0, 7, b"camera-box");
    assert_eq!(
        std::str::from_utf8(l.bytes()).unwrap(),
        "vcapture: SIGABRT sent by another process: pid 4321 uid 0 (si_code 0) in thread 7 'camera-box'; its stack follows (vstack#101)\n"
    );
}

/// Fork a child whose stderr is a pipe, run `child` in it, run `parent` with its pid, then return
/// what the child wrote and how it ended.
fn in_child(child: impl FnOnce(), parent: impl FnOnce(libc::pid_t)) -> (String, c_int) {
    install().expect("installed");
    let mut fds = [0 as c_int; 2];
    // SAFETY: a valid array for the two ends.
    // O_CLOEXEC: no other process this test binary spawns keeps the write end open (dup2 clears
    // the flag on the child's stderr)
    assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
    // SAFETY: the child only redirects stderr and runs `child`, which ends it.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork");
    if pid == 0 {
        // SAFETY: the write end becomes stderr in the child.
        unsafe {
            libc::dup2(fds[1], libc::STDERR_FILENO);
            libc::close(fds[0]);
        }
        child();
        // SAFETY: never reached when `child` aborts; a child that returns exits plainly.
        unsafe { libc::_exit(0) };
    }
    // SAFETY: the parent's copy of the write end, closed so EOF comes when the child dies.
    unsafe { libc::close(fds[1]) };
    // a panic in `parent` must not leave the child running: killed and reaped on unwind
    struct Reap(libc::pid_t, bool);
    impl Drop for Reap {
        fn drop(&mut self) {
            if self.1 {
                // SAFETY: our child, killed and reaped once.
                unsafe {
                    libc::kill(self.0, libc::SIGKILL);
                    libc::waitpid(self.0, std::ptr::null_mut(), 0);
                }
            }
        }
    }
    let mut reap = Reap(pid, true);
    parent(pid);
    // a child that never dies (a handler that swallows the signal) is killed after 5 s, so a
    // broken handler fails here instead of hanging the test
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut pfd = libc::pollfd {
        fd: fds[0],
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        // SAFETY: one valid pollfd.
        let ready = unsafe { libc::poll(&mut pfd, 1, 100) };
        if ready > 0 && pfd.revents & (libc::POLLIN | libc::POLLHUP) != 0 {
            break;
        }
        if std::time::Instant::now() >= deadline {
            // SAFETY: our child.
            unsafe { libc::kill(pid, libc::SIGKILL) };
            break;
        }
    }
    let mut out = String::new();
    // SAFETY: the read end is ours alone from here; it ends when the child is gone.
    let mut f = unsafe { std::fs::File::from_raw_fd(fds[0]) };
    // the child may still be writing: wait for it, killing it at the deadline
    let mut status = 0;
    loop {
        // SAFETY: our child.
        let r = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if r == pid {
            break;
        }
        if std::time::Instant::now() >= deadline {
            // SAFETY: our child.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    reap.1 = false;
    f.read_to_string(&mut out).expect("read");
    (out, status)
}

fn died_of_abort(status: c_int) -> bool {
    libc::WIFSIGNALED(status) && libc::WTERMSIG(status) == libc::SIGABRT
}

#[test]
fn an_abort_names_this_process_and_still_kills_it() {
    let (out, status) = in_child(
        || {
            // SAFETY: the child's own abort, what the handler is for.
            unsafe { libc::abort() }
        },
        |_| {},
    );
    assert!(died_of_abort(status), "status {status:#x}: {out}");
    assert!(
        out.starts_with("vcapture: SIGABRT raised by this process (abort)"),
        "{out}"
    );
    assert!(out.lines().count() > 1, "the stack follows: {out}");
}

#[test]
fn a_kill_from_outside_names_the_sender_and_still_kills() {
    let (out, status) = in_child(
        || loop {
            // SAFETY: wait for the parent's signal.
            unsafe { libc::pause() };
        },
        |pid| {
            std::thread::sleep(std::time::Duration::from_millis(200));
            // SAFETY: our child.
            assert_eq!(unsafe { libc::kill(pid, libc::SIGABRT) }, 0);
        },
    );
    assert!(died_of_abort(status), "status {status:#x}: {out}");
    // SAFETY: plain call.
    let me = unsafe { libc::getpid() };
    assert!(
        out.starts_with(&format!(
            "vcapture: SIGABRT sent by another process: pid {me} uid "
        )),
        "{out}"
    );
}
