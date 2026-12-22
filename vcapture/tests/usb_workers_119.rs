//! vstack#119: which kernel tasks get the realtime policy, and what a refusal does.
#![cfg(target_os = "linux")]

use camera_box::usb_workers::{nice_and_policy, ordinary_copy_worker, raise_workers, set_fifo};
use std::io;
use std::path::Path;

/// A `/proc/<pid>/stat` line as the kernel writes it.
fn stat(pid: i32, comm: &str, nice: i32, policy: i32) -> String {
    let rt = i32::from(policy == 1);
    format!(
        "{pid} ({comm}) I 2 0 0 0 -1 69238880 0 0 0 0 0 903 0 0 0 {nice} 1 0 88120 0 0 \
         18446744073709551615 0 0 0 0 0 0 0 2147483647 0 0 0 0 17 2 {rt} {policy} 0 0 0 0 0 0 0 0 0 0 0\n"
    )
}

fn proc_of(tasks: &[(i32, &str, i32, i32)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for &(pid, comm, nice, policy) in tasks {
        let task = dir.path().join(pid.to_string());
        std::fs::create_dir(&task).unwrap();
        std::fs::write(task.join("stat"), stat(pid, comm, nice, policy)).unwrap();
    }
    std::fs::create_dir(dir.path().join("sys")).unwrap();
    std::fs::write(dir.path().join("uptime"), "1 1").unwrap();
    // a task that ended between the listing and the read
    std::fs::create_dir(dir.path().join("999")).unwrap();
    dir
}

#[test]
fn only_an_unbound_nice_20_worker_with_the_ordinary_policy_counts() {
    let is = |comm, nice, policy| ordinary_copy_worker(&stat(77, comm, nice, policy));
    assert_eq!(is("kworker/u19:4-uvcvideo", -20, 0), Some(77));
    assert_eq!(is("kworker/u9:0", -20, 0), Some(77), "idle, on 2 cores");
    assert_eq!(is("kworker/u19:4-uvcvideo", -20, 1), None, "FIFO already");
    assert_eq!(is("kworker/u18:2-events_unbound", 0, 0), None);
    assert_eq!(is("kworker/2:1H-kblockd", -20, 0), None, "bound to a CPU");
    assert_eq!(is("a) kworker/u19:4 (b", -20, 0), None);
    assert_eq!(ordinary_copy_worker(""), None);
    assert_eq!(ordinary_copy_worker("77 (kworker/u19:4) I 2"), None);
}

#[test]
fn a_real_stat_line_reads_as_what_the_scheduler_says() {
    // the field positions, on a thread whose nice and policy differ from every neighbour's 0
    let read = std::thread::spawn(|| {
        let param = libc::sched_param { sched_priority: 0 };
        // SAFETY: plain syscalls on this thread, `param` lives through them
        unsafe {
            assert_eq!(libc::sched_setscheduler(0, libc::SCHED_BATCH, &param), 0);
            assert_eq!(libc::setpriority(libc::PRIO_PROCESS, 0, 19), 0);
        }
        let stat = std::fs::read_to_string("/proc/thread-self/stat").unwrap();
        nice_and_policy(stat.rsplit_once(") ").unwrap().1)
    });
    assert_eq!(read.join().unwrap(), Some((19, libc::SCHED_BATCH)));
    assert_eq!(nice_and_policy("I 2 0"), None);
}

#[test]
fn setting_a_task_that_is_not_there_says_so() {
    let e = set_fifo(i32::MAX).unwrap_err();
    assert_eq!(e.raw_os_error(), Some(libc::ESRCH));
}

#[test]
fn the_capture_keeps_them_raised() {
    let main = include_str!("../src/main.rs");
    assert_eq!(
        main.matches("camera_box::usb_workers::keep_raised(Arc::clone(running))")
            .count(),
        1
    );
}

#[test]
fn every_ordinary_copy_worker_is_raised_and_nothing_else() {
    let proc = proc_of(&[
        (11, "kworker/u19:0-uvcvideo", -20, 0),
        (12, "kworker/u19:1-uvcvideo", -20, 1),
        (13, "kworker/u19:2+i915_flip", -20, 0),
        (14, "vcapture", -10, 0),
    ]);
    let mut raised = Vec::new();
    let n = raise_workers(proc.path(), |pid| {
        raised.push(pid);
        Ok(())
    });
    raised.sort_unstable();
    assert_eq!((n.unwrap(), raised), (2, vec![11, 13]));
}

#[test]
fn a_worker_that_ended_is_no_error_and_a_refusal_is() {
    let proc = proc_of(&[(11, "kworker/u19:0", -20, 0), (12, "kworker/u19:1", -20, 0)]);
    let gone = |_| Err(io::Error::from_raw_os_error(libc::ESRCH));
    assert_eq!(raise_workers(proc.path(), gone).unwrap(), 0);
    let refused = |_| Err(io::Error::from_raw_os_error(libc::EPERM));
    let e = raise_workers(proc.path(), refused).unwrap_err();
    assert_eq!(e.raw_os_error(), Some(libc::EPERM));
    assert!(raise_workers(Path::new("/nonexistent"), |_| Ok(())).is_err());
}
