//! Where a source is found again.
//!
//! NDI gives a source the first free port, and a receiver that has lost its source goes back to
//! the port where it was. When the ports are dealt out in another order meanwhile, it gets another
//! source there, whatever its name, and keeps it (measured on the songs PC, wall-songs#23). So sources that
//! somebody receives for months have to come back to the port that they had.

use std::fs::File;
use std::net::{Ipv4Addr, TcpListener};
use std::ops::{Range, RangeInclusive};
use std::path::Path;
use std::time::{Duration, Instant};

/// The ports that NDI deals out, the lowest free one first. The one below belongs to NDI itself.
/// When all are taken, a source gets any port, another one each time. So nstack does it.
pub const PORTS: RangeInclusive<u16> = 5961..=6060;
/// A program that hangs in the middle must not hold up the others.
const PATIENCE: Duration = Duration::from_secs(2);

/// As long as this lives, the free ports of NDI before one look busy, so a source gets that one,
/// or the next when the system still keeps it for the program before. Far enough up nobody else
/// gets there: that would take as many sources on one computer. When a source of another program on
/// a lower port ends at that moment, ours gets that port.
#[derive(Debug)]
pub struct Apart {
    _held: Vec<TcpListener>,
    _turn: Option<File>,
}

impl Apart {
    /// Before the first of [`PORTS`] and before any other port none is held.
    pub fn before(port: u16) -> Apart {
        // Another source that is made at this moment would get the port that is meant for ours.
        Apart::of(ports_before(port), turn())
    }

    fn of(ports: Range<u16>, turn: Option<File>) -> Apart {
        let hold = |port| TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).ok();
        Apart {
            _held: ports.filter_map(hold).collect(),
            _turn: turn,
        }
    }
}

fn ports_before(port: u16) -> Range<u16> {
    let first = *PORTS.start();
    first..if PORTS.contains(&port) { port } else { first }
}

/// Whether nobody listens there.
pub(crate) fn is_free(port: u16) -> bool {
    TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).is_ok()
}

/// Our programs make their sources one after the other: the next one waits until this is dropped.
/// Without it they go on as well, so it is never an error. On Windows only programs of the same
/// user meet here, because each user has a folder for temporary files.
pub fn turn() -> Option<File> {
    turn_at(&std::env::temp_dir().join("wall-songs-ndi.lock"), PATIENCE)
}

fn turn_at(path: &Path, patience: Duration) -> Option<File> {
    // Another user's file can only be read, which is enough to lock it.
    let file = File::create(path).or_else(|_| File::open(path)).ok()?;
    let start = Instant::now();
    while file.try_lock().is_err() {
        // Nothing when its patience is over.
        patience.checked_sub(start.elapsed())?;
        std::thread::sleep(Duration::from_millis(5));
    }
    Some(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ports_before_ours_are_busy_while_it_lives() {
        // No computer deals these out by itself, so no other test gets one of them meanwhile.
        let mut places = (30_000..32_000).step_by(4).map(|first| first..first + 4);
        let ports = places.find(|ports| ports.clone().all(is_free)).unwrap();
        let busy = ports.end - 1;
        let _somebody = TcpListener::bind((Ipv4Addr::UNSPECIFIED, busy)).unwrap();
        let free = ports.start..busy;
        let apart = Apart::of(ports, None);
        assert_eq!(
            apart._held.len(),
            free.len(),
            "the one of somebody else is left out"
        );
        assert!(!free.clone().any(is_free));
        drop(apart);
        assert!(free.clone().all(is_free));
        assert_eq!(ports_before(5961), 5961..5961);
        assert_eq!(ports_before(6060), 5961..6060);
        for other in [0, 5960, 6061, u16::MAX] {
            assert!(ports_before(other).is_empty(), "{other}");
        }
    }

    #[test]
    fn one_source_is_made_after_the_other() {
        let path = std::env::temp_dir().join(format!("ndi-stream-turn-{}", std::process::id()));
        let short = Duration::from_millis(50);
        let first = turn_at(&path, short).unwrap();
        let before = Instant::now();
        assert!(turn_at(&path, short).is_none(), "it goes on without it");
        assert!(before.elapsed() >= short);
        let next = std::thread::scope(|scope| {
            let next = scope.spawn(|| turn_at(&path, PATIENCE));
            std::thread::sleep(short);
            assert!(!next.is_finished());
            drop(first);
            next.join().unwrap()
        });
        assert!(next.is_some());
        std::fs::remove_file(&path).unwrap();
        // The one that all of our programs have.
        let all = turn().unwrap();
        assert!(all.metadata().unwrap().is_file());
    }

    /// On a computer with a user for each program it belongs to the first one.
    #[test]
    fn the_file_of_another_user_is_good_for_the_turn() {
        let path = std::env::temp_dir().join(format!("ndi-stream-other-{}", std::process::id()));
        let mut rights = File::create(&path)
            .unwrap()
            .metadata()
            .unwrap()
            .permissions();
        let mine = rights.clone();
        rights.set_readonly(true);
        std::fs::set_permissions(&path, rights).unwrap();
        assert!(File::create(&path).is_err());
        let first = turn_at(&path, Duration::ZERO);
        assert!(first.is_some());
        assert!(turn_at(&path, Duration::ZERO).is_none());
        drop(first);
        std::fs::set_permissions(&path, mine).unwrap();
        std::fs::remove_file(&path).unwrap();
    }
}
