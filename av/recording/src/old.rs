//! Makes room on the disk: when too little is free, the oldest recordings go, also while others are
//! being written.

use std::fs::{self, DirEntry, Metadata, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use jiff::civil::{Date, DateTime};
use jiff::{SignedDuration, Timestamp, ZonedDateTime};
use rustix::fs::OFlags;
use signal_hook::consts::SIGIO;
use tracing::{info, warn};

use crate::alone::is_alone;
use crate::{Folder, MORE, NAMED};

/// A file that was written so lately stays.
const QUIET: SignedDuration = SignedDuration::from_hours(1);
/// No file takes longer. One that seems to had a wrong clock, or somebody touched it.
const LONGEST: SignedDuration = SignedDuration::from_hours(24);
/// How long a name is as far as it is in the form of [`NAMED`].
const TIME: usize = "2026-12-20 10-00-00".len();

/// How often it is looked whether there is enough room.
const EVERY: Duration = Duration::from_secs(5);
/// How long the disk may take until a deleted file has given its room.
const WAIT: Duration = Duration::from_secs(10);
/// How long the last look counts when no other comes to its end.
const HOLDS: Duration = Duration::from_secs(60);

/// A kind of recording of the application. Its files have names in the form of [`NAMED`] and then an
/// ending, as [`Folder::begin`] makes them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Kind {
    /// Of the recordings that were begun on one day, those with the lowest rank go first.
    pub rank: u8,
    /// How the names go on, after the same time, of files that are worth nothing without this one.
    /// They go with it, also those that were written lately, unless somebody has them open. An ending
    /// that is a kind of its own is left alone. What belongs to two recordings of one time goes with the
    /// first of them.
    pub beside: &'static [&'static str],
}

/// Says by the ending of a name what it is a recording of, and nothing when it is none.
type Kinds = Box<dyn Fn(&str) -> Option<Kind> + Send>;

/// A recording that is gone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Deleted {
    pub name: String,
    pub bytes: u64,
    /// When it went, in ns since 1970.
    pub at_ns: i64,
}

/// The time at the beginning of a name, and its ending. Nothing when the name is not exactly in the
/// form of [`NAMED`]: `jiff` also takes blanks and signs in it.
fn named(name: &str) -> Option<(DateTime, &str)> {
    let (at, ending) = name.split_at_checked(TIME)?;
    let start = DateTime::strptime(NAMED, at).ok()?;
    (start.strftime(NAMED).to_string() == at).then_some((start, ending))
}

/// A file as it lies in the folder.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Found {
    name: String,
    /// Another file under the same name has another one.
    inode: u64,
    bytes: u64,
    /// When it was written the last time.
    written: Timestamp,
    /// With a second name somewhere, deleting this one gives no room.
    names: u64,
}

impl Found {
    /// Nothing when it is no file, or one whose name does not begin with a time. Of those nothing else
    /// is asked: they may be anything, also a disk of somebody that does not answer.
    fn of(entry: &DirEntry) -> io::Result<Option<Self>> {
        let name = entry.file_name().into_string().ok();
        let Some(name) = name.filter(|it| named(it).is_some()) else {
            return Ok(None);
        };
        match entry.metadata() {
            Ok(about) => Self::with(name, &about),
            // Applications put small files there under another name first, and that one goes again.
            Err(gone) if gone.kind() == ErrorKind::NotFound => Ok(None),
            Err(why) => Err(why),
        }
    }

    /// Nothing when it is no file.
    fn with(name: String, about: &Metadata) -> io::Result<Option<Self>> {
        let written = about.modified()?.try_into().map_err(io::Error::other)?;
        Ok(about.is_file().then_some(Self {
            name,
            inode: about.ino(),
            bytes: about.len(),
            written,
            names: about.nlink(),
        }))
    }
}

/// A recording that may go.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Old {
    file: Found,
    /// What goes with it, as far as it is there.
    beside: Vec<Found>,
}

/// A recording, by its name.
struct Taken<'a> {
    file: &'a Found,
    day: Date,
    kind: Kind,
    /// Nobody has written it for a while, as far as its times can be right.
    is_quiet: bool,
}

impl<'a> Taken<'a> {
    /// Nothing when the file is no recording of the application.
    fn of(file: &'a Found, kinds: &Kinds, now: &ZonedDateTime) -> Option<Self> {
        let (start, ending) = named(&file.name)?;
        let kind = kinds(ending)?;
        let start = start.to_zoned_datetime(now.time_zone().clone()).ok()?;
        let took = file.written.duration_since(start.timestamp());
        let since = now.timestamp().duration_since(file.written);
        let is_right = (SignedDuration::ZERO..=LONGEST).contains(&took);
        Some(Self {
            file,
            day: start.date(),
            kind,
            is_quiet: is_right && since >= QUIET,
        })
    }
}

/// What may go, in the order in which it goes.
fn plan(files: &[Found], kinds: &Kinds, now: &ZonedDateTime) -> Vec<Old> {
    let recordings = files.iter().filter_map(|it| Taken::of(it, kinds, now));
    let mut old: Vec<_> = recordings
        .filter(|it| it.is_quiet && it.file.names == 1)
        .collect();
    old.sort_by_key(|it| (it.day, it.kind.rank, &it.file.name));
    let old = old.into_iter().map(|it| {
        let at = &it.file.name[..TIME];
        let endings = it.kind.beside.iter().filter(|it| kinds(it).is_none());
        let names: Vec<_> = endings.map(|it| format!("{at}{it}")).collect();
        let beside = files.iter().filter(|it| names.contains(&it.name));
        Old {
            file: it.file.clone(),
            beside: beside.cloned().collect(),
        }
    });
    old.collect()
}

/// The place where the recordings lie.
trait Shelf: Send {
    /// The bytes that are left.
    fn left(&self) -> io::Result<u64>;
    fn files(&self) -> io::Result<Vec<Found>>;
    /// `false` when somebody has the file open, or when it is not as it was found any more. Then it
    /// stays.
    fn delete(&self, file: &Found) -> io::Result<bool>;
}

impl Shelf for Folder {
    fn left(&self) -> io::Result<u64> {
        Folder::left(self)
    }

    fn files(&self) -> io::Result<Vec<Found>> {
        let entries = fs::read_dir(self.path())?;
        let found = entries.map(|entry| Found::of(&entry?));
        found.filter_map(Result::transpose).collect()
    }

    fn delete(&self, file: &Found) -> io::Result<bool> {
        let path = self.path().join(&file.name);
        // Whatever has its name now must not lead elsewhere or make this wait.
        let flags = OFlags::NOFOLLOW.union(OFlags::NONBLOCK);
        let open = OpenOptions::new()
            .read(true)
            .custom_flags(flags.bits() as i32)
            .open(&path);
        let open = match open {
            Ok(open) => open,
            // Somebody has a lease on it, such as a server that lends the folder to others.
            Err(used) if used.kind() == ErrorKind::WouldBlock => return Ok(false),
            Err(why) => return Err(why),
        };
        // From here on nobody can open it unseen. Much may have happened since it was found.
        let may_go = is_alone(&open)?
            && Found::with(file.name.clone(), &open.metadata()?)?.as_ref() == Some(file);
        if may_go {
            fs::remove_file(path)?;
        }
        Ok(may_go)
    }
}

/// How it is on the disk, as a [`Cleaner`] saw it at its last look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Told {
    /// So many bytes were free,
    pub left: u64,
    /// and so many could still be deleted then, if nobody has them open.
    pub may_go: u64,
    /// There is too little room, and what should give it does not: it cannot be deleted, or the disk
    /// has no more room after it, or nobody knows how it is. People have to look at it. It is not said
    /// when there is simply nothing left that may go, or when somebody has all of that open: `left` and
    /// `may_go` tell it.
    pub stays: bool,
}

impl Default for Told {
    /// Nothing may go, and what is free counts.
    fn default() -> Self {
        Self {
            left: u64::MAX,
            may_go: 0,
            stays: false,
        }
    }
}

impl Told {
    fn new(left: u64, old: impl Iterator<Item = Old>) -> Self {
        Self {
            left,
            may_go: old.map(|it| it.file.bytes).sum(),
            stays: false,
        }
    }

    /// The room for recordings, with what may go, when so many bytes are free now. First ask the
    /// [`Cleaner`] and then read what is free: a file that goes meanwhile must not count twice.
    pub fn room(self, left: u64) -> u64 {
        left.min(self.left).saturating_add(self.may_go)
    }
}

/// What the last look that came to its end found.
struct Word {
    told: Told,
    until: Instant,
}

impl Word {
    fn new(told: Told, holds: Duration) -> Self {
        let until = Instant::now() + holds;
        Self { told, until }
    }

    fn holds(&self) -> bool {
        Instant::now().checked_duration_since(self.until).is_none()
    }
}

/// What a [`Cleaner`] and its thread share.
struct Shared {
    word: Mutex<Word>,
    deleted: Mutex<Vec<Deleted>>,
    /// The cleaner is gone, so nothing else goes.
    is_over: AtomicBool,
}

impl Shared {
    fn new(word: Word) -> Self {
        Self {
            word: Mutex::new(word),
            deleted: Mutex::default(),
            is_over: AtomicBool::new(false),
        }
    }
}

fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Whoever holds one only puts whole values there, so a panic has broken nothing.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Deletes the oldest recordings when too little room is free, one after the other and no more than
/// is needed, also while others are written. What goes is gone, no folder keeps it. It looks at once and
/// then every 5 seconds, on a thread of its own. When it is dropped nothing else goes, except for the
/// file that it is just at.
///
/// Only files that lie in the folder itself count, and all that is needed comes from them, also when
/// something else fills the disk. The oldest day goes first, of a day the lowest [`Kind::rank`], and of
/// one rank the first by its name. What is no recording of the application stays, whatever its name
/// begins with, and of the recordings
///
/// - one that was written within the last hour,
/// - one that somebody has open, in any program,
/// - one with a second name (a hard link), which would give no room,
/// - and one whose last change does not lie within a day after the time in its name: a clock was
///   wrong, or somebody has worked on it.
///
/// A computer whose clock was years behind all the time cannot be told from one that recorded years
/// ago: what it recorded goes first. And when a clock jumps forward, the hour after the last change is
/// over sooner.
///
/// After each one it reads whether the disk has more room. When it has less than half of what was
/// deleted, nothing else goes until that is there, and [`Told::stays`] says so. That is judged from 1 GB
/// on, because others write meanwhile.
///
/// Whether somebody has a file open, only the owner of the file can know (or a program with the right
/// `CAP_LEASE`), and only on a file system that has leases, such as ext4, xfs and tmpfs. Elsewhere
/// nothing goes and [`Told::stays`] says so.
///
/// ```no_run
/// use recording_file::{Cleaner, Folder, Kind};
///
/// // Files such as `2026-12-20 10-00-00.mkv`, and of a day those of a camera go first.
/// let kind = |ending: &str| match ending {
///     ".mkv" => Some(Kind { rank: 1, beside: &[" cuts.json"] }),
///     " cam2.mkv" => Some(Kind::default()),
///     _ => None,
/// };
/// let folder = Folder::new("/srv/_REC");
/// let cleaner = Cleaner::start(folder.clone(), 60_000_000_000, kind)?;
/// // First what the cleaner says and then the disk.
/// let told = cleaner.told();
/// println!("room for {} bytes", told.room(folder.left()?));
/// # Ok::<(), std::io::Error>(())
/// ```
pub struct Cleaner {
    shared: Arc<Shared>,
    _ends: Sender<()>,
}

impl Cleaner {
    /// Sees to it that `least` bytes are free on the disk of the `folder`. One for each folder is
    /// enough. It reads the folder before it returns.
    ///
    /// `kind` says what a file is whose name begins with a time, by what comes after that, such as
    /// `.mkv`. What it says nothing of never goes, so it has to know the endings exactly: people name
    /// cuts of their own after the recording.
    ///
    /// From then on the process takes the signal `SIGIO`, which would end it otherwise, and goes on. The
    /// kernel sends it when somebody opens a file just as it goes. A call that waits at that moment may
    /// return [`ErrorKind::Interrupted`], as with every signal.
    pub fn start(
        folder: Folder,
        least: u64,
        kind: impl Fn(&str) -> Option<Kind> + Send + 'static,
    ) -> io::Result<Self> {
        Self::start_on(folder, least, Box::new(kind))
    }

    fn start_on(shelf: impl Shelf + 'static, least: u64, kinds: Kinds) -> io::Result<Self> {
        take_the_signal()?;
        let mut work = Work::new(shelf, least, kinds, WAIT);
        // Who records needs to know it from the beginning. When it cannot be read, the first look
        // says why.
        let told = work.read(&ZonedDateTime::now());
        let told = told.map_or_else(|_| Told::default(), |(left, old)| Told::new(left, old));
        let shared = Arc::new(Shared::new(Word::new(told, HOLDS)));
        let (ends, ended) = channel();
        thread::Builder::new().name("old".into()).spawn({
            let shared = Arc::clone(&shared);
            move || work.run(&shared, &ended)
        })?;
        Ok(Self {
            shared,
            _ends: ends,
        })
    }

    /// How it was at the last look. When none came to its end for a minute, nobody may count on more
    /// room any longer, and [`Told::stays`] says so.
    pub fn told(&self) -> Told {
        let word = held(&self.shared.word);
        if word.holds() {
            word.told
        } else {
            Told {
                stays: true,
                ..Told::default()
            }
        }
    }

    /// What it has deleted since its start, the last one at the end.
    pub fn deleted(&self) -> Vec<Deleted> {
        held(&self.shared.deleted).clone()
    }
}

impl Drop for Cleaner {
    fn drop(&mut self) {
        self.shared.is_over.store(true, Relaxed);
    }
}

/// It is enough that somebody takes it, once for the process.
fn take_the_signal() -> io::Result<()> {
    static IS_TAKEN: Mutex<bool> = Mutex::new(false);
    let mut is_taken = held(&IS_TAKEN);
    if !*is_taken {
        signal_hook::flag::register(SIGIO, Arc::default())?;
        *is_taken = true;
    }
    Ok(())
}

/// A trouble that is said once and not with every look.
#[derive(Default)]
struct Said(String);

impl Said {
    /// Whether it is another one than the last time. An empty one is said when the trouble is over.
    fn is_new(&mut self, trouble: &str) -> bool {
        let is_new = self.0 != trouble;
        self.0 = trouble.to_owned();
        is_new
    }
}

/// Something was deleted and the room did not come.
struct Missing {
    /// The least that was free since.
    least: u64,
    /// So much more has to be there.
    bytes: u64,
}

struct Work<S> {
    shelf: S,
    /// So many bytes are to be free.
    least: u64,
    kinds: Kinds,
    /// So long the disk may take to give the room of a file.
    wait: Duration,
    missing: Option<Missing>,
    trouble: Said,
}

impl<S: Shelf> Work<S> {
    fn new(shelf: S, least: u64, kinds: Kinds, wait: Duration) -> Self {
        Self {
            shelf,
            least,
            kinds,
            wait,
            missing: None,
            trouble: Said::default(),
        }
    }

    fn run(&mut self, shared: &Shared, ended: &Receiver<()>) {
        loop {
            self.tell(shared, &ZonedDateTime::now());
            if ended.recv_timeout(EVERY) != Err(RecvTimeoutError::Timeout) {
                return;
            }
        }
    }

    /// Looks, and says what it found. After a look that fails the last word holds, but no longer than
    /// it would have: it is no reason to end a recording, and nobody may count on it for ever.
    fn tell(&mut self, shared: &Shared, now: &ZonedDateTime) {
        if let Some(told) = self.look(shared, now) {
            *held(&shared.word) = Word::new(told, HOLDS);
        }
    }

    /// What is free, and what may go.
    fn read(&self, now: &ZonedDateTime) -> io::Result<(u64, std::vec::IntoIter<Old>)> {
        let old = plan(&self.shelf.files()?, &self.kinds, now);
        Ok((self.shelf.left()?, old.into_iter()))
    }

    /// Makes room when it is needed, and says how it is then. Nothing when the disk does not say it.
    fn look(&mut self, shared: &Shared, now: &ZonedDateTime) -> Option<Told> {
        let mut troubles = Vec::new();
        let told = self.make_room(shared, now, &mut troubles);
        let told = told.map_err(|why| troubles.push(format!("the disk does not answer: {why}")));
        let trouble = troubles.join(", ");
        if self.trouble.is_new(&trouble) {
            match trouble.as_str() {
                "" => info!("room for recordings can be made again"),
                why => warn!("making room for recordings: {why}"),
            }
        }
        told.ok()
    }

    fn make_room(
        &mut self,
        shared: &Shared,
        now: &ZonedDateTime,
        troubles: &mut Vec<String>,
    ) -> io::Result<Told> {
        let (before, mut old) = self.read(now)?;
        if !self.is_there(before) {
            troubles.push("what was deleted gave no room".into());
            return Ok(Told {
                stays: before < self.least,
                ..Told::new(before, [].into_iter())
            });
        }
        let (mut left, mut gone, mut stays) = (before, 0, false);
        while left < self.least && self.missing.is_none() && !shared.is_over.load(Relaxed) {
            let Some(Old { file, beside }) = old.next() else {
                break;
            };
            let Found { name, bytes, .. } = &file;
            match self.shelf.delete(&file) {
                Ok(true) => {
                    self.delete_beside(&beside);
                    held(&shared.deleted).push(Deleted {
                        name: name.clone(),
                        bytes: *bytes,
                        at_ns: Timestamp::now().as_nanosecond() as i64,
                    });
                    gone += bytes;
                    left = self.left_after(before, gone)?;
                    info!("deleted {name} with {bytes} bytes, now {left} are free");
                    continue;
                }
                Ok(false) => troubles.push(format!("somebody uses {name}")),
                // Somebody else was faster.
                Err(gone) if gone.kind() == ErrorKind::NotFound => {}
                Err(why) => {
                    troubles.push(format!("{name} cannot be deleted: {why}"));
                    stays = true;
                }
            }
            // Others may have made room since the last look at it.
            left = self.shelf.left()?;
        }
        if self.missing.is_some() {
            return self.make_room(shared, now, troubles);
        }
        Ok(Told {
            stays: stays && left < self.least,
            ..Told::new(left, old)
        })
    }

    fn delete_beside(&self, files: &[Found]) {
        for file in files {
            match self.shelf.delete(file) {
                Ok(true) => info!("deleted {} with it", file.name),
                Ok(false) => warn!("{} stays, somebody uses it", file.name),
                Err(why) => warn!("{} cannot be deleted: {why}", file.name),
            }
        }
    }

    /// Whether the room of what was deleted is there, with so many bytes free now.
    fn is_there(&mut self, left: u64) -> bool {
        let Some(missing) = &mut self.missing else {
            return true;
        };
        missing.least = missing.least.min(left);
        let is_there = left >= missing.least + missing.bytes;
        if is_there {
            info!("the room of what was deleted is there");
            self.missing = None;
        }
        is_there
    }

    /// The bytes that are free after so many were deleted. Waits a little for them.
    fn left_after(&mut self, before: u64, gone: u64) -> io::Result<u64> {
        // Others write meanwhile, so it is never all of it, and of a little nobody can tell.
        let bytes = if gone < MORE { 0 } else { gone / 2 };
        let until = Instant::now() + self.wait;
        loop {
            let left = self.shelf.left()?;
            if bytes == 0 || left >= before + bytes {
                return Ok(left);
            }
            if Instant::now() >= until {
                self.missing = Some(Missing { least: left, bytes });
                return Ok(left);
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
}

#[cfg(test)]
#[path = "old_tests.rs"]
mod tests;
