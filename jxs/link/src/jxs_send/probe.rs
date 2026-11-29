//! vstack#35: the per-frame readings that split a slow frame into "the encoder worked" and "the
//! encoder's threads (or the whole process) did not run". Syscalls only: no /proc, no file I/O,
//! no lock, no allocation, no formatting. The status window formats them every 5 s.

use std::time::Instant;

use crate::jxs_link::Usage;

/// `getrusage(who)`, `None` when the kernel refuses it.
fn usage(who: libc::c_int) -> Option<Usage> {
    // SAFETY: an all-zero rusage is a valid value for the kernel to fill in.
    let mut r: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out-pointer for the call.
    if unsafe { libc::getrusage(who, &mut r) } != 0 {
        return None;
    }
    Some(Usage {
        minflt: r.ru_minflt as u64,
        majflt: r.ru_majflt as u64,
        nivcsw: r.ru_nivcsw as u64,
    })
}

/// The calling thread's counters.
pub(super) fn thread_usage() -> Option<Usage> {
    usage(libc::RUSAGE_THREAD)
}

/// The whole process's counters (every thread: in OBS also its UI, sources and NDI).
pub(super) fn process_usage() -> Option<Usage> {
    usage(libc::RUSAGE_SELF)
}

/// The readings at one end of a frame's interval, and what taking them cost.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Mark {
    pub(super) pool_cpu_ns: Option<u64>,
    pub(super) process: Option<Usage>,
    pub(super) cost_ns: u64,
}

impl Mark {
    /// Read the encoder pool's CPU (through `pool_cpu_ns`) and the process counters now.
    pub(super) fn take(pool_cpu_ns: impl FnOnce() -> Option<u64>) -> Mark {
        let t = Instant::now();
        let pool_cpu_ns = pool_cpu_ns();
        let process = process_usage();
        Mark {
            pool_cpu_ns,
            process,
            cost_ns: t.elapsed().as_nanos() as u64,
        }
    }

    /// The pool CPU from `start` to `self` in ms (`None` if either end is unavailable).
    pub(super) fn pool_cpu_ms_since(&self, start: &Mark) -> Option<f64> {
        match (start.pool_cpu_ns, self.pool_cpu_ns) {
            (Some(a), Some(b)) if b >= a => Some((b - a) as f64 / 1e6),
            _ => None,
        }
    }

    /// The process counters from `start` to `self` (`None` if either end is unavailable).
    pub(super) fn process_since(&self, start: &Mark) -> Option<Usage> {
        Some(self.process?.since(start.process?))
    }
}

/// The calling thread's counters with what reading them cost.
pub(super) fn thread_mark() -> (Option<Usage>, u64) {
    let t = Instant::now();
    let u = thread_usage();
    (u, t.elapsed().as_nanos() as u64)
}

/// One frame's reading cost: the sum of its parts' costs.
pub(super) fn cost_ns(parts: [u64; 4]) -> u64 {
    parts.iter().sum()
}

/// The change of the calling thread's counters since `start` (`None` if either is unavailable).
pub(super) fn thread_since(start: Option<Usage>, now: Option<Usage>) -> Option<Usage> {
    Some(now?.since(start?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_end_reads_unavailable_never_zero() {
        let full = Mark {
            pool_cpu_ns: Some(5_000_000),
            process: Some(Usage {
                minflt: 3,
                majflt: 1,
                nivcsw: 4,
            }),
            cost_ns: 0,
        };
        let later = Mark {
            pool_cpu_ns: Some(17_500_000),
            process: Some(Usage {
                minflt: 10,
                majflt: 1,
                nivcsw: 6,
            }),
            cost_ns: 0,
        };
        assert_eq!(later.pool_cpu_ms_since(&full), Some(12.5));
        assert_eq!(
            later.process_since(&full),
            Some(Usage {
                minflt: 7,
                majflt: 0,
                nivcsw: 2
            })
        );
        let none = Mark::default();
        assert_eq!(none.pool_cpu_ms_since(&full), None);
        assert_eq!(full.pool_cpu_ms_since(&none), None);
        assert_eq!(none.process_since(&full), None);
        assert_eq!(full.process_since(&none), None);
        // a clock that read lower at the end (another session's clocks) is no reading
        assert_eq!(full.pool_cpu_ms_since(&later), None);
        assert_eq!(thread_since(None, full.process), None);
        assert_eq!(thread_since(full.process, None), None);
        assert_eq!(
            thread_since(full.process, later.process),
            later.process_since(&full)
        );
    }

    #[test]
    fn the_thread_counters_are_this_threads_and_the_process_counts_every_thread() {
        let t0 = thread_usage().expect("getrusage(RUSAGE_THREAD)");
        let p0 = process_usage().expect("getrusage(RUSAGE_SELF)");
        // another thread faults in fresh pages: the process sees it, this thread does not
        std::thread::spawn(|| {
            let mut v = vec![0u8; 64 << 20];
            for i in (0..v.len()).step_by(4096) {
                v[i] = 1;
            }
            std::hint::black_box(&v);
        })
        .join()
        .expect("join");
        let t = thread_usage().expect("again").since(t0);
        let p = process_usage().expect("again").since(p0);
        assert!(p.minflt >= 10_000, "64 MiB of fresh pages: {p:?}");
        assert!(t.minflt < 1_000, "not this thread's faults: {t:?}");
        // this thread's own fresh pages are its own faults
        let (before, _) = thread_mark();
        let mut v = vec![0u8; 64 << 20];
        for i in (0..v.len()).step_by(4096) {
            v[i] = 1;
        }
        std::hint::black_box(&v);
        let own = thread_usage()
            .expect("again")
            .since(before.expect("readable"));
        assert!(own.minflt >= 10_000, "this thread's 64 MiB: {own:?}");
    }

    #[test]
    fn a_frames_cost_is_the_sum_of_its_readings() {
        assert_eq!(cost_ns([1, 20, 300, 4000]), 4321);
    }

    #[test]
    fn a_mark_measures_its_own_cost() {
        let m = Mark::take(|| Some(1));
        assert_eq!(m.pool_cpu_ns, Some(1));
        assert!(m.process.is_some());
        assert!(m.cost_ns > 0 && m.cost_ns < 50_000_000, "{}", m.cost_ns);
        let (u, ns) = thread_mark();
        assert!(u.is_some() && ns > 1, "{ns}");
    }
}
