//! The thread that writes a file, so that a disk that is busy for a moment stops nobody.

use std::fs::File;
use std::io::{self, ErrorKind, Seek, SeekFrom, Write};
use std::mem;
use std::os::unix::fs::FileExt;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tracing::warn;

/// How much is written to the disk at once.
const PIECE: usize = 1_000_000;
/// How many pieces of a file can wait for the disk. A second of a film has one for each MB, one for
/// the rest and a small one for the size of its block.
const WAITING: usize = 64;
/// How often what was written is made sure of. A power failure takes no more than that and the block
/// that is not closed yet.
const SURE: Duration = Duration::from_secs(1);
/// A disk that takes longer for that is worth a line in the log.
const SLOW: Duration = Duration::from_millis(500);

/// What the thread writes to. An application needs one of its own only for its tests: a disk that
/// stands or breaks when the test wants it.
pub trait Target {
    fn put(&self, bytes: &[u8], at: u64) -> io::Result<()>;
    /// Waits until everything is really there.
    fn make_sure(&self) -> io::Result<()>;
}

/// A new file.
pub type Begun = Box<dyn Target + Send>;

impl Target for File {
    fn put(&self, bytes: &[u8], at: u64) -> io::Result<()> {
        self.write_all_at(bytes, at)
    }

    fn make_sure(&self) -> io::Result<()> {
        self.sync_data()
    }
}

#[derive(Default)]
struct Piece {
    at: u64,
    bytes: Vec<u8>,
}

impl Piece {
    fn end(&self) -> u64 {
        self.at + self.bytes.len() as u64
    }
}

/// Since when the disk works on one and the same thing.
#[derive(Debug, Default)]
pub struct Busy(Mutex<Option<Instant>>);

impl Busy {
    /// Whether the disk has worked on it for so long. A disk that has nothing to do has not.
    pub fn is_for(&self, long: Duration) -> bool {
        self.since().is_some_and(|since| since.elapsed() >= long)
    }

    /// Does something that waits for the disk. The thread of the file does so by itself.
    pub fn with<T>(&self, work: impl FnOnce() -> T) -> T {
        *self.since() = Some(Instant::now());
        let done = work();
        *self.since() = None;
        done
    }

    fn since(&self) -> MutexGuard<'_, Option<Instant>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A file whose bytes a thread of its own writes. While the disk stands, 64 pieces of at most 1 MB
/// wait for it, and only then the caller does: with a [`Film`](crate::Film) after some 4 seconds at
/// 120 Mb/s, 16 at 20 Mb/s and 30 at 2 Mb/s.
pub struct Later {
    pieces: SyncSender<Piece>,
    failed: Arc<OnceLock<(ErrorKind, String)>>,
    /// What is not full yet.
    piece: Piece,
    /// Where the file ends.
    end: u64,
}

/// The thread that writes. It ends when the [`Later`] is gone and everything is on the disk.
#[must_use = "only `end` says whether the file is on the disk"]
pub struct Writing(JoinHandle<io::Result<()>>);

impl Later {
    /// Tells `busy` what the disk does.
    pub fn new(file: Begun, busy: Arc<Busy>) -> io::Result<(Self, Writing)> {
        let (pieces, waiting) = sync_channel(WAITING);
        let failed = Arc::new(OnceLock::new());
        let thread = thread::Builder::new().name("disk".into()).spawn({
            let failed = Arc::clone(&failed);
            move || {
                let written = write(&*file, &waiting, SURE, &busy);
                if let Err(why) = &written {
                    // Before the queue goes, so that whoever finds it gone finds the reason, too.
                    let _ = failed.set((why.kind(), why.to_string()));
                }
                written
            }
        })?;
        let later = Self {
            pieces,
            failed,
            piece: Piece::default(),
            end: 0,
        };
        Ok((later, Writing(thread)))
    }
}

impl Writing {
    /// Waits until everything is on the disk. First the [`Later`] has to go, with
    /// [`Film::end`](crate::Film::end) or by dropping the film: as long as it is there this waits.
    pub fn end(self) -> io::Result<()> {
        let ended = self.0.join();
        ended.unwrap_or_else(|_| Err(io::Error::other("the thread of the disk is gone")))
    }
}

/// Writes what comes, and makes sure of it at the end and `every` so often.
fn write(
    file: &dyn Target,
    pieces: &Receiver<Piece>,
    every: Duration,
    busy: &Busy,
) -> io::Result<()> {
    let mut sure = Instant::now();
    for Piece { at, bytes } in pieces {
        busy.with(|| file.put(&bytes, at))?;
        if sure.elapsed() >= every {
            let start = Instant::now();
            busy.with(|| file.make_sure())?;
            let took = start.elapsed();
            if (SLOW..).contains(&took) {
                warn!("the disk took {} ms", took.as_millis());
            }
            sure = Instant::now();
        }
    }
    busy.with(|| file.make_sure())
}

impl Later {
    /// Why the thread writes no more.
    fn failure(&self) -> Option<io::Error> {
        let (kind, why) = self.failed.get()?;
        Some(io::Error::new(*kind, why.as_str()))
    }
}

impl Write for Later {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if let Some(why) = self.failure() {
            return Err(why);
        }
        let room = PIECE - self.piece.bytes.len();
        let bytes = &bytes[..bytes.len().min(room)];
        self.piece.bytes.extend(bytes);
        self.end = self.end.max(self.piece.end());
        if bytes.len() == room {
            self.flush()?;
        }
        Ok(bytes.len())
    }

    /// Gives the thread what it has. Nobody waits until that is on the disk.
    fn flush(&mut self) -> io::Result<()> {
        if self.piece.bytes.is_empty() {
            return Ok(());
        }
        let next = Piece {
            at: self.piece.end(),
            bytes: Vec::new(),
        };
        let sent = self.pieces.send(mem::replace(&mut self.piece, next));
        sent.map_err(|_| {
            let gone = || io::Error::other("the thread of the disk is gone");
            self.failure().unwrap_or_else(gone)
        })
    }
}

impl Seek for Later {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let is = self.piece.end();
        let at = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::End(by) => self.end.checked_add_signed(by),
            SeekFrom::Current(by) => is.checked_add_signed(by),
        };
        let at = at.ok_or_else(|| io::Error::from(ErrorKind::InvalidInput))?;
        if at != is {
            self.flush()?;
            self.piece.at = at;
        }
        Ok(at)
    }
}

impl Drop for Later {
    fn drop(&mut self) {
        // When this fails, the thread has the reason, and the end of `Writing` tells it.
        let _ = self.flush();
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::fs;

    use super::*;

    #[test]
    fn what_is_written_later_is_the_same_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        let file = Box::new(File::create(&path).unwrap());
        let (mut later, writing) = Later::new(file, Arc::default()).unwrap();
        later.write_all(b"0123456789").unwrap();
        assert_eq!(later.seek(SeekFrom::Start(2)).unwrap(), 2);
        later.write_all(b"ab").unwrap();
        assert_eq!(later.seek(SeekFrom::Current(1)).unwrap(), 5);
        later.write_all(b"c").unwrap();
        assert_eq!(later.seek(SeekFrom::End(-1)).unwrap(), 9);
        later.write_all(b"de").unwrap();
        assert_eq!(later.stream_position().unwrap(), 11);
        let before = later.seek(SeekFrom::End(-12)).unwrap_err();
        assert_eq!(before.kind(), ErrorKind::InvalidInput);
        later.flush().unwrap();
        drop(later);
        writing.end().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"01ab4c678de");
    }

    /// Keeps the length of what it gets.
    struct Lengths(Arc<Mutex<Vec<usize>>>);

    impl Target for Lengths {
        fn put(&self, bytes: &[u8], _: u64) -> io::Result<()> {
            self.0.lock().unwrap().push(bytes.len());
            Ok(())
        }

        fn make_sure(&self) -> io::Result<()> {
            Ok(())
        }
    }

    /// The pieces that can wait are counted, so half a piece would be half of the time.
    #[test]
    fn a_piece_is_full_before_it_goes() {
        let lengths = Arc::<Mutex<Vec<usize>>>::default();
        let target = Box::new(Lengths(Arc::clone(&lengths)));
        let (mut later, writing) = Later::new(target, Arc::default()).unwrap();
        for _ in 0..4 {
            later.write_all(&[1; 600_000]).unwrap();
            // To ask where it is changes nothing.
            later.stream_position().unwrap();
        }
        drop(later);
        writing.end().unwrap();
        assert_eq!(*lengths.lock().unwrap(), [PIECE, PIECE, 400_000]);
    }

    /// Counts how often somebody made sure of it.
    #[derive(Default)]
    struct Counting(Cell<u32>);

    impl Target for Counting {
        fn put(&self, _: &[u8], _: u64) -> io::Result<()> {
            Ok(())
        }

        fn make_sure(&self) -> io::Result<()> {
            self.0.set(self.0.get() + 1);
            Ok(())
        }
    }

    #[test]
    fn what_was_written_is_made_sure_of_now_and_then() {
        let times = |every| {
            let (to, pieces) = sync_channel(WAITING);
            for at in 0..5 {
                to.send(Piece { at, bytes: vec![1] }).unwrap();
            }
            drop(to);
            let target = Counting::default();
            write(&target, &pieces, every, &Busy::default()).unwrap();
            target.0.get()
        };
        assert_eq!(times(Duration::ZERO), 5 + 1);
        assert_eq!(times(Duration::from_secs(3600)), 1, "only at the end");
    }

    #[test]
    fn a_file_that_cannot_be_made_sure_of_says_so() {
        let device = File::options().write(true).open("/dev/full").unwrap();
        let why = device.make_sure().unwrap_err();
        assert_eq!(why.kind(), ErrorKind::InvalidInput);
    }

    #[test]
    fn the_disk_is_busy_as_long_as_it_works_on_one_thing() {
        let busy = Busy::default();
        assert!(!busy.is_for(Duration::ZERO));
        busy.with(|| {
            assert!(busy.is_for(Duration::ZERO));
            assert!(!busy.is_for(Duration::from_secs(60)));
        });
        assert!(!busy.is_for(Duration::ZERO));
    }

    #[test]
    fn a_thread_that_panics_is_an_error() {
        struct Panics;
        impl Target for Panics {
            fn put(&self, _: &[u8], _: u64) -> io::Result<()> {
                panic!("a test wants it");
            }

            fn make_sure(&self) -> io::Result<()> {
                Ok(())
            }
        }
        let (mut later, writing) = Later::new(Box::new(Panics), Arc::default()).unwrap();
        later.write_all(b"x").unwrap();
        drop(later);
        let why = writing.end().unwrap_err();
        assert_eq!(why.to_string(), "the thread of the disk is gone");
    }
}
