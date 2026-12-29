//! The end of the sources. A library may hold the thread of one for ever, and it must not hold up the rest.

use std::sync::OnceLock;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Sources that end together share one: the first that is dropped tells it to all of them, so that they end at once.
/// One that is replaced while the others go on needs its own.
#[derive(Debug)]
pub struct Ending {
    patience: Duration,
    told: OnceLock<Instant>,
}

impl Ending {
    /// A thread is left alone when it still runs so long after the end was told first. JPEG XS ends within 100 ms;
    /// a library that searches may need more.
    pub fn new(patience: Duration) -> Self {
        Self {
            patience,
            told: OnceLock::new(),
        }
    }

    pub fn is_told(&self) -> bool {
        self.told.get().is_some()
    }

    /// Tells it, and waits until `thread` ends or the patience is over.
    pub fn wait(&self, thread: JoinHandle<()>) {
        let told = self.told.get_or_init(Instant::now);
        while !thread.is_finished() {
            if told.elapsed() >= self.patience {
                let name = thread.thread().name().unwrap_or_default();
                tracing::warn!("{name} does not end, so it is left alone");
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
        // A panic of the thread is already in the log, and here nothing is left to save.
        let _ = thread.join();
    }
}
