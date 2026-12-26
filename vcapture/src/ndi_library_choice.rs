//! vstack#154 -- how vcapture opens the library of a camera's NDI while the camera runs. Whether it can be
//! used and why not: [`av_ndi::library_choice`].

pub use av_ndi::library_choice::{NdiLibraryChoice, Receiver, CRASHES_WITHIN};

/// How the thread runs that makes the camera's first NDI sender: its cores and its nice. The threads
/// that a library starts take both over.
#[derive(Debug, Clone)]
pub struct AtTheStart {
    cores: Vec<usize>,
    nice: libc::c_int,
}

impl AtTheStart {
    pub fn this_thread() -> Self {
        Self {
            cores: crate::affinity::current_thread_cores().unwrap_or_default(),
            // SAFETY: a read of the calling thread's own nice
            nice: unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) },
        }
    }

    /// Runs `open` as that thread did, while the caller waits. Without the realtime priority of the
    /// `ndi-send` thread, loading a library holds up no JPEG XS thread.
    pub fn run<T: Send>(&self, open: impl FnOnce() -> T + Send) -> T {
        let thread = std::thread::scope(|s| {
            s.spawn(|| {
                crate::affinity::pin_current_thread_to(&self.cores);
                // a thread of a realtime one begins with nice 0
                if let Err(e) = crate::affinity::set_current_thread_nice(self.nice) {
                    tracing::warn!("NDI library: {e}");
                }
                open()
            })
            .join()
        });
        thread.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_later_open_runs_as_the_thread_of_the_start() {
        use crate::affinity::{current_thread_cores, pin_current_thread_to};
        let nice = || unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
        let cores = current_thread_cores().unwrap();
        // a thread may only raise its nice, and the tests may run at a high one
        let raised = (nice() + 2).min(19);
        let start = std::thread::spawn(move || {
            crate::affinity::set_current_thread_nice(raised).unwrap();
            AtTheStart::this_thread()
        });
        let start = start.join().unwrap();
        let one = vec![cores[0]];
        assert!(pin_current_thread_to(&one));
        assert_eq!(
            start.run(|| (current_thread_cores(), nice())),
            (Some(cores), raised)
        );
        assert_eq!(
            current_thread_cores(),
            Some(one),
            "the caller stays where it is"
        );
    }
}
