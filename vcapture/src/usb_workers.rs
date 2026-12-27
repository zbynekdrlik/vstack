//! vstack#119, vstack#95: the kernel workers that copy the USB card's pictures run ahead of every
//! ordinary task.
//!
//! uvcvideo copies the card's data on unbound kernel workers at nice -20 and gives each USB request
//! back to the card after the copy. A request that comes back a millisecond late makes the card
//! re-time (`#1482 capture phase step`). Nice -20 does not stop that: a running task keeps the CPU
//! for up to 2 ms, and `process_srcu` (the kernel's clean-up after systemd starts or stops a unit)
//! uses all of it. At SCHED_FIFO 1 the workers never waited over 250 us
//! in two 60 s runs (cam5, 22.12.2026); the
//! scheduler's `NO_RUN_TO_PARITY` changed nothing.
//!
//! The kernel starts and ends these workers as it needs them, and has no setting for their policy,
//! so a thread looks for new ones. FIFO 1 is below the realtime threads of the capture, the
//! painter, dsync and the JPEG XS encoder, which takes its FIFO only where these workers run on
//! other cores (vstack#182, `jxs_send::camera_fifo`).
//!
//! The pool is the kernel's for all its unbound high-priority work (display flips too), not only
//! uvcvideo's; that work already ran ahead of ordinary tasks at nice -20.

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

/// How often new workers are looked for. A new one starts only when all others are busy.
const LOOK_EVERY: Duration = Duration::from_secs(5);

/// The realtime priority the workers get: the lowest there is.
pub const WORKER_FIFO_PRIORITY: i32 = 1;
const _: () = assert!(WORKER_FIFO_PRIORITY < crate::affinity::JXS_ENCODER_FIFO_PRIORITY);

/// The worker's pid when `stat` (`/proc/<pid>/stat`) is an unbound nice -20 kernel worker that
/// still has the ordinary policy.
pub fn ordinary_copy_worker(stat: &str) -> Option<i32> {
    let (pid, rest) = stat.split_once(" (")?;
    // the name may hold spaces and brackets itself
    let (name, after) = rest.rsplit_once(") ")?;
    let (nice, policy) = nice_and_policy(after)?;
    (name.starts_with("kworker/u") && nice == -20 && policy == libc::SCHED_OTHER)
        .then(|| pid.parse().ok())
        .flatten()
}

/// The nice value and the policy in what follows the name in a `stat` line.
pub fn nice_and_policy(after_name: &str) -> Option<(i32, i32)> {
    // proc(5) counts from 1 and this starts at field 3: nice is 19, the policy 41
    let mut fields = after_name.split(' ');
    let nice = fields.nth(16)?.parse().ok()?;
    let policy = fields.nth(21)?.parse().ok()?;
    Some((nice, policy))
}

/// Give every ordinary copy worker under `proc` to `set`; how many took it. A worker that ended
/// meanwhile is no error, any other refusal is.
pub fn raise_workers(proc: &Path, mut set: impl FnMut(i32) -> io::Result<()>) -> io::Result<usize> {
    let mut raised = 0;
    for task in std::fs::read_dir(proc)? {
        // not a task, or one that ended
        let Ok(stat) = std::fs::read_to_string(task?.path().join("stat")) else {
            continue;
        };
        let Some(pid) = ordinary_copy_worker(&stat) else {
            continue;
        };
        match set(pid) {
            Ok(()) => raised += 1,
            Err(e) if e.raw_os_error() == Some(libc::ESRCH) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(raised)
}

/// Set `pid` to SCHED_FIFO [`WORKER_FIFO_PRIORITY`].
pub fn set_fifo(pid: i32) -> io::Result<()> {
    let param = libc::sched_param {
        sched_priority: WORKER_FIFO_PRIORITY,
    };
    // SAFETY: a plain syscall on a pid, `param` lives through it
    if unsafe { libc::sched_setscheduler(pid, libc::SCHED_FIFO, &param) } == 0 {
        return Ok(());
    }
    Err(io::Error::last_os_error())
}

/// Keep the workers at FIFO 1 while `running`, on a thread of its own (it waits parked). They stay
/// so after it ends, until the kernel ends them.
pub fn keep_raised(running: Arc<AtomicBool>) -> Option<JoinHandle<()>> {
    let spawned = std::thread::Builder::new()
        .name("usb-workers".into())
        .spawn(move || {
            crate::affinity::pin_off_capture_core("usb-workers");
            let mut failed = false;
            while running.load(Ordering::Relaxed) {
                match raise_workers(Path::new("/proc"), set_fifo) {
                    Ok(0) => {}
                    Ok(n) => tracing::info!(
                        "usb workers: {n} kernel copy worker(s) set to SCHED_FIFO {WORKER_FIFO_PRIORITY} (vstack#119)"
                    ),
                    Err(e) if e.raw_os_error() == Some(libc::EPERM) => {
                        tracing::warn!(
                            "usb workers: SCHED_FIFO refused ({e}), the card may re-time more often (vstack#119)"
                        );
                        return;
                    }
                    Err(e) => {
                        if !std::mem::replace(&mut failed, true) {
                            tracing::warn!("usb workers: {e}, trying again (vstack#119)");
                        }
                    }
                }
                std::thread::park_timeout(LOOK_EVERY);
            }
        });
    spawned
        .map_err(|e| tracing::warn!("usb workers: cannot start the thread: {e} (vstack#119)"))
        .ok()
}
