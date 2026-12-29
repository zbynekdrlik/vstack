//! Keeps the memory of a program in the memory of the computer (vstack#202, from vswitcher `8d487db`).
//! Without it the kernel puts parts of it on the disk when another program takes a lot, and a picture
//! that needs them waits for the disk: on 27.12.2026 up to two seconds (vswitcher#80).
//!
//! A program calls [`keep`] once in `main`, first thing after its log is set up: the log says whether it
//! could. The computer has to allow it:
//!
//! - `LimitMEMLOCK=infinity` in the unit of the program. A unit of a user cannot have more than its
//!   `user@.service`, so that one needs it too: `[Service]` and `LimitMEMLOCK=infinity` in
//!   `/etc/systemd/system/user@.service.d/`. That holds from the next start of the computer on, or
//!   after `systemctl daemon-reload` from that of `user@UID.service`. With any other limit nothing is
//!   kept.
//! - `MemorySwapMax=0` in the unit of the program, for what it does before that and where the limit is
//!   not lifted. By itself that is not enough: the code of the program is not swapped but read again
//!   from its file.

use std::sync::atomic::{AtomicBool, Ordering};

use rustix::io;
use rustix::mm::{mlockall, MlockAllFlags};
use rustix::process::{getrlimit, Resource, Rlimit};
use thiserror::Error;
use tracing::{info, warn};

static KEPT: AtomicBool = AtomicBool::new(false);

/// Why the memory may be put on the disk.
#[derive(Debug, Error, PartialEq, Eq)]
enum NotKept {
    /// Every later wish for memory over the limit would be refused, and that ends a program.
    #[error(
        "only {0} bytes may be kept, and it takes LimitMEMLOCK=infinity, for user@.service too"
    )]
    Limited(u64),
    #[error("the kernel refused it: {0}")]
    Refused(#[from] io::Errno),
}

/// From now on what the program has used once stays in the memory, its code too. When that cannot be, the
/// log says so and everything goes on without it.
pub fn keep() {
    match lock(getrlimit(Resource::Memlock)) {
        Ok(()) => {
            KEPT.store(true, Ordering::Relaxed);
            info!("the memory stays in place");
        }
        Err(why) => warn!("the memory can be put on the disk: {why}"),
    }
}

/// Whether [`keep`] was asked and could do it.
pub fn is_kept() -> bool {
    KEPT.load(Ordering::Relaxed)
}

fn lock(limit: Rlimit) -> Result<(), NotKept> {
    if let Some(bytes) = limit.current {
        return Err(NotKept::Limited(bytes));
    }
    // Not filled at once: a stack of a thread and what the driver of the card only reserves would take
    // time and room.
    let used = MlockAllFlags::CURRENT | MlockAllFlags::FUTURE | MlockAllFlags::ONFAULT;
    Ok(mlockall(used)?)
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::sync::Arc;

    use super::*;

    /// In its own process, as every test of nextest: it holds for all of it.
    #[test]
    fn the_log_says_whether_the_memory_stays() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("log");
        let file = Arc::new(File::create(&path).unwrap());
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(file)
            .init();
        assert!(!is_kept());
        keep();
        assert_eq!(is_kept(), getrlimit(Resource::Memlock).current.is_none());
        let log = fs::read_to_string(&path).unwrap();
        let said = match getrlimit(Resource::Memlock).current {
            Some(bytes) => format!("can be put on the disk: only {bytes} bytes"),
            None => "the memory stays in place".into(),
        };
        assert!(log.contains(&said), "{log}");
    }

    #[test]
    fn nothing_is_kept_when_only_a_part_may_be() {
        let limit = Rlimit {
            current: Some(8 << 20),
            maximum: None,
        };
        assert_eq!(lock(limit), Err(NotKept::Limited(8 << 20)));
    }

    /// How much memory of this process is like that, in kB.
    fn memory(name: &str) -> u64 {
        let status = fs::read_to_string("/proc/self/status").unwrap();
        let line = status.lines().find(|line| line.starts_with(name)).unwrap();
        line.split_whitespace().nth(1).unwrap().parse().unwrap()
    }

    /// Under the real limit of this computer the kernel refuses more than it allows, and says so.
    #[test]
    fn the_kernel_is_asked_when_everything_may_be_kept() {
        const LATER: usize = 64 << 20;
        let room = getrlimit(Resource::Memlock).current;
        let endless = Rlimit {
            current: None,
            maximum: None,
        };
        let kept = lock(endless);
        assert!(
            kept.is_ok() || (room.is_some() && matches!(kept, Err(NotKept::Refused(_)))),
            "{kept:?} with {room:?}"
        );
        // It holds also for what is asked for later, and only what is used takes room.
        let before = ["VmLck", "VmRSS"].map(memory);
        let later = std::hint::black_box(vec![0_u8; LATER]);
        let [locked, used] = ["VmLck", "VmRSS"].map(memory);
        assert_eq!(locked >= before[0] + LATER as u64 / 1024, kept.is_ok());
        assert!(used < before[1] + LATER as u64 / 2048, "{used} kB");
        drop(later);
    }
}
