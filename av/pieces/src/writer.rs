//! Which tags belong to which piece, and when a piece is whole.

use std::collections::VecDeque;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use tracing::{debug, error, info, warn};

use crate::flv::{self, Kind, Tag};
use crate::form::{self, Begin, End, Numbers, Piece, PIECE_MS};
use crate::old::{self, Trouble};
use crate::Error;

/// How long a piece is kept that nobody takes, when there is no reason for another time.
pub const KEEP: Duration = Duration::from_secs(30 * 60);

/// When so much sound has come since the last picture, the pictures have stopped. What is there is written
/// then, and does not wait in memory for the end of the outage.
const STOPPED_MS: u32 = 10_000;

/// Which broadcast a [`Writer`] writes, and where.
#[derive(Clone, Copy, Debug)]
pub struct Setup<'a> {
    /// The folder with all broadcasts. Whoever reads needs its store on the same file system.
    pub root: &'a Path,
    /// The name of this one, which will be that of its folder. Who begins the broadcast gives it once, and
    /// after a crash of the writer it is the same.
    pub name: &'a str,
    /// Who makes it. A reader may take only what a certain program makes.
    pub program: &'a str,
    pub version: &'a str,
    /// What the decoder of the picture has to know first, as the body of an FLV tag (the sequence header).
    pub picture_header: &'a [u8],
    /// The same for the sound.
    pub sound_header: &'a [u8],
    /// What nobody has taken for so long, by the clock of the computer, is deleted, in all broadcasts. See
    /// [`KEEP`].
    pub keep: Duration,
}

/// Writes the pieces of one broadcast.
///
/// It takes the bodies of ready FLV tags, in the order of their times for the pictures and for the sound,
/// and the time of each in the broadcast, which is 0 at its very first picture and goes on through holes and
/// crashes. A piece begins where the caller says so, with a key picture.
///
/// ```
/// use broadcast_pieces::{Reader, Setup, Writer, KEEP};
///
/// # let dir = tempfile::tempdir().unwrap();
/// # let root = dir.path();
/// let mut writer = Writer::open(&Setup {
///     root,
///     name: "2027-01-03_08-55-12",
///     program: "streamer",
///     version: "1.3.0",
///     picture_header: &[0x17, 0, 0, 0, 0, 1, 0x64],
///     sound_header: &[0xaf, 0, 0x11, 0x90],
///     keep: KEEP,
/// })?;
/// // The two seconds since 1970 as numbers: after a crash nobody has to remember one.
/// let number = 899_456_288;
/// writer.piece(number, 1_798_912_576_000, 0, &[0x17, 1, 0, 0, 0, 1])?;
/// writer.sound(10, &[0xaf, 1, 2])?;
/// writer.picture(33, &[0x27, 1, 0, 0, 0, 3])?;
/// writer.piece(number + 1, 1_798_912_578_000, 2000, &[0x17, 1, 0, 0, 0, 4])?;
/// writer.end()?;
///
/// let reader = Reader::new(root);
/// let broadcast = reader.broadcasts()?.remove(0)?;
/// assert_eq!(broadcast.end.unwrap().last, Some(number + 1));
/// assert_eq!(reader.pieces(&broadcast)?.len(), 2);
/// # Ok::<(), broadcast_pieces::Error>(())
/// ```
///
/// **When a piece is there:** it needs all its sound, which is that from its first picture up to the next
/// piece's. So it is written when the sound has come that far, and at the latest when the piece after the
/// next one begins. Before a hole, and at the end of the broadcast, the sound goes as far as the pictures.
///
/// **On the thread of the caller:** a call may take as long as the disk does, which has to have a piece
/// before it is one. Every other call only keeps what it gets.
///
/// Dropping it is like a crash: what is not written yet, up to two pieces, is gone, and the broadcast does
/// not end. There may be only one of these for a broadcast at a time.
pub struct Writer {
    root: PathBuf,
    folder: PathBuf,
    program: String,
    version: String,
    keep: Duration,
    /// What every piece begins with.
    head: Vec<u8>,
    first: Option<u64>,
    /// The broadcast can be seen.
    is_begun: bool,
    /// The biggest number that has begun, and the last one that is on the disk.
    newest: Option<u64>,
    last: Option<u64>,
    /// The pieces that are not written yet: that which the pictures go to, and before it at most one that
    /// waits for its sound.
    open: VecDeque<Open>,
    /// Whether the pictures that come belong to the newest piece.
    takes: bool,
    /// Sound that is in no piece yet, in the order of its times.
    sound: VecDeque<Tag>,
    /// The time of the sound that came last.
    sounded: u32,
    /// Sound from before this time has no piece any more.
    until: u32,
    /// How long the pictures of the piece before were.
    picture_ms: u32,
    deleted: u64,
    late: u64,
    trouble: Trouble,
}

/// A piece that is not written yet.
struct Open {
    number: u64,
    began_ms: i64,
    at_ms: u32,
    /// There is always one.
    pictures: Vec<Tag>,
}

impl Open {
    /// The time of its last picture.
    fn last_ms(&self) -> u32 {
        self.pictures.last().map_or(self.at_ms, |it| it.at_ms)
    }

    /// The end of its last picture when no piece follows that would say it. A picture is as long as the
    /// others are on average, or as `picture_ms` when there is no other, but where some are missing the piece
    /// does not become longer than it was meant to be.
    fn end(&self, picture_ms: u32) -> u32 {
        let (span, pictures) = (self.last_ms() - self.at_ms, self.pictures.len() as u64);
        let ms = match pictures - 1 {
            0 => picture_ms,
            steps => ((u64::from(span) * pictures + steps / 2) / steps) as u32,
        };
        self.at_ms
            + if span < PIECE_MS {
                ms.min(PIECE_MS)
            } else {
                ms
            }
    }
}

impl Writer {
    /// Begins the broadcast of that name. When it is there already and has not ended, this goes on with it,
    /// and what a crash left half written goes away.
    ///
    /// Nothing can be seen of a new broadcast before its first piece begins.
    ///
    /// # Errors
    ///
    /// - [`Error::Ended`], [`Error::OtherProgram`] and [`Error::OtherHeaders`]: it cannot go on. A program
    ///   that wants to go on all the same has to begin another broadcast.
    /// - [`Error::Name`] when the name is not that of a folder, and [`Error::TooLong`] for a header.
    /// - When something cannot be read or deleted.
    pub fn open(setup: &Setup) -> Result<Self, Error> {
        let Setup {
            root,
            name,
            program,
            version,
            picture_header,
            sound_header,
            keep,
        } = *setup;
        let mut writer = Self {
            root: root.into(),
            folder: form::folder(root, name)?,
            program: program.into(),
            version: version.into(),
            keep,
            head: flv::head(picture_header, sound_header)?,
            first: None,
            is_begun: false,
            newest: None,
            last: None,
            open: VecDeque::new(),
            takes: false,
            sound: VecDeque::new(),
            sounded: 0,
            until: 0,
            picture_ms: 0,
            deleted: 0,
            late: 0,
            trouble: Trouble::default(),
        };
        writer.go_on()?;
        writer.delete_old();
        Ok(writer)
    }

    /// With what there is already.
    fn go_on(&mut self) -> Result<(), Error> {
        let folder = &self.folder;
        let begin = Begin::of(folder)?;
        if End::of(folder)?.is_some() {
            return Err(Error::Ended {
                path: folder.clone(),
            });
        }
        let Some(begin) = begin else {
            return Ok(());
        };
        let other = self.begin(begin.first);
        if begin.program != other.program {
            let (path, program) = (folder.clone(), begin.program);
            return Err(Error::OtherProgram { path, program });
        }
        if begin.headers != other.headers {
            return Err(Error::OtherHeaders {
                path: folder.clone(),
            });
        }
        let numbers = Numbers::of(folder)?;
        for &number in &numbers.halves {
            form::delete(folder, number)?;
        }
        self.first = Some(begin.first);
        self.is_begun = true;
        self.last = numbers.last();
        self.newest = self.last;
        info!(
            "goes on with the broadcast {}: {} pieces lie there, the last is {:?}, {} were not whole",
            folder.display(),
            numbers.pieces.len(),
            self.last,
            numbers.halves.len(),
        );
        Ok(())
    }

    fn begin(&self, first: u64) -> Begin {
        Begin::new(first, &self.program, &self.version, &self.head)
    }

    /// A piece begins with this key picture, and the one before it has all its pictures. `began_ms` is the
    /// time of the picture on the clock of the wall, in ms since 1970, and `at_ms` that in the broadcast.
    ///
    /// The number of a piece is one more than that of the piece before. When it is more than that, there is a
    /// hole: whenever something is missing between the two, the number has to say so.
    ///
    /// # Errors
    ///
    /// - [`Error::Lost`]: a piece before this one could not be written and is a hole now. This one has begun.
    /// - Any other: this one has not begun, and the pictures that follow are left out until the next one does.
    pub fn piece(
        &mut self,
        number: u64,
        began_ms: i64,
        at_ms: u32,
        body: &[u8],
    ) -> Result<(), Error> {
        self.takes = false;
        if !flv::is_key(body) {
            return Err(Error::NoKeyPicture { number });
        }
        if let Some(before) = self.newest.filter(|it| *it >= number) {
            return Err(Error::Number { number, before });
        }
        self.in_time(at_ms)?;
        let pictures = vec![Tag::new(Kind::Picture, at_ms, body)?];
        self.open.push_back(Open {
            number,
            began_ms,
            at_ms,
            pictures,
        });
        self.takes = true;
        self.newest = Some(number);
        self.first.get_or_insert(number);
        if let Err(why) = self.show() {
            // It is tried again with the piece itself.
            warn!(
                "the broadcast {} cannot be begun: {why}",
                self.folder.display()
            );
        }
        self.settle()
    }

    /// The next picture of the piece. Before the first piece has begun it is left out.
    ///
    /// # Errors
    ///
    /// When its time is before that of the picture before it, or it is too long. It is left out then.
    pub fn picture(&mut self, at_ms: u32, body: &[u8]) -> Result<(), Error> {
        if !self.takes {
            return Ok(());
        }
        self.in_time(at_ms)?;
        let tag = Tag::new(Kind::Picture, at_ms, body)?;
        if let Some(piece) = self.open.back_mut() {
            piece.pictures.push(tag);
        }
        Ok(())
    }

    fn in_time(&self, at_ms: u32) -> Result<(), Error> {
        match self.open.back().map_or(self.until, Open::last_ms) {
            before_ms if at_ms < before_ms => Err(Error::Backwards { at_ms, before_ms }),
            _ => Ok(()),
        }
    }

    /// Some sound, which goes to the piece that its time is in. It may come before the pictures of that time
    /// or after them, up to the length of a piece.
    ///
    /// # Errors
    ///
    /// - [`Error::Lost`]: a piece could not be written and is a hole now.
    /// - [`Error::TooLong`]: it is left out.
    pub fn sound(&mut self, at_ms: u32, body: &[u8]) -> Result<(), Error> {
        let tag = Tag::new(Kind::Sound, at_ms, body)?;
        self.sounded = at_ms;
        if at_ms < self.until {
            self.late += 1;
            return Ok(());
        }
        let place = self.sound.partition_point(|it| it.at_ms <= at_ms);
        self.sound.insert(place, tag);
        let result = self.settle();
        let Some(newest) = self.open.back() else {
            // No piece that is still to begin goes back further than this.
            let from = at_ms.saturating_sub(PIECE_MS);
            let old = self.sound.partition_point(|it| it.at_ms < from);
            self.sound.drain(..old);
            return result;
        };
        if at_ms < newest.last_ms().saturating_add(STOPPED_MS) {
            return result;
        }
        warn!(
            "no picture for {STOPPED_MS} ms, the piece {} ends",
            newest.number
        );
        self.takes = false;
        let piece = self.open.pop_front();
        result.and(piece.map_or(Ok(()), |it| self.write(it)))
    }

    /// Somebody has ended the broadcast. What is there becomes the last piece.
    ///
    /// # Errors
    ///
    /// [`Error::Lost`] when a piece could not be written. The broadcast has ended all the same. After any
    /// other error it has not: [`open`](Self::open) it again and end that.
    pub fn end(mut self) -> Result<(), Error> {
        let mut result = Ok(());
        while let Some(piece) = self.open.pop_front() {
            result = result.and(self.write(piece));
        }
        if !self.is_begun {
            return result;
        }
        let end = End { last: self.last };
        end.put(&self.folder)
            .map_err(|why| Error::file(&self.folder, why))?;
        info!(
            "the broadcast {} has ended with {:?}",
            self.folder.display(),
            self.last
        );
        result
    }

    /// The number of the first piece of the broadcast, also of one that this only goes on with. Its first
    /// picture has the time 0.
    pub fn first(&self) -> Option<u64> {
        self.first
    }

    /// The number of the last piece that was written, also before a crash. Who counts the pieces goes on from
    /// here.
    pub fn last(&self) -> Option<u64> {
        self.last
    }

    /// So many pieces were deleted since this was opened, because nobody has taken them.
    pub fn deleted(&self) -> u64 {
        self.deleted
    }

    /// So many pieces of sound came when their piece was written already, and are missing in it.
    pub fn late_sounds(&self) -> u64 {
        self.late
    }

    /// Writes the piece that waits for its sound when that is there, or when it has waited long enough.
    fn settle(&mut self) -> Result<(), Error> {
        let mut result = Ok(());
        while let Some(piece) = self.whole() {
            result = result.and(self.write(piece));
        }
        result
    }

    /// The oldest piece, when another one has begun and it has all its sound, or no more time for it.
    fn whole(&mut self) -> Option<Open> {
        let next = self.open.get(1)?;
        if self.open.len() == 2 && self.sounded < next.at_ms {
            return None;
        }
        self.open.pop_front()
    }

    /// Writes a piece that was the oldest one open.
    fn write(&mut self, piece: Open) -> Result<(), Error> {
        let next = self.open.front().filter(|it| it.number == piece.number + 1);
        let end = next.map_or_else(|| piece.end(self.picture_ms), |it| it.at_ms);
        self.until = end;
        let before = self.sound.partition_point(|it| it.at_ms < piece.at_ms);
        self.sound.drain(..before);
        let own = self.sound.partition_point(|it| it.at_ms < end);
        let sounds: Vec<_> = self.sound.drain(..own).collect();
        let (ms, pictures) = (end - piece.at_ms, piece.pictures.len() as u32);
        self.picture_ms = ms / pictures;
        let file = flv::file(&self.head, &piece.pictures, &sounds);
        let Open {
            number,
            began_ms,
            at_ms,
            ..
        } = piece;
        let piece = Piece::new(number, began_ms, at_ms, ms, pictures, &file);

        // It may need the room.
        self.delete_old();
        let written = self
            .show()
            .and_then(|()| piece.put(&self.folder, &file, self.last));
        written.map_err(|why| {
            error!("the piece {number} is lost: {why}");
            if let Err(why) = form::delete(&self.folder, number) {
                warn!("what there is of the piece {number} stays: {why}");
            }
            Error::Lost { number, why }
        })?;
        self.last = Some(number);
        debug!(
            "wrote the piece {number}: {ms} ms, {pictures} pictures, {} bytes",
            file.len()
        );
        Ok(())
    }

    /// Lets others see the broadcast.
    fn show(&mut self) -> io::Result<()> {
        let Some(first) = self.first.filter(|_| !self.is_begun) else {
            return Ok(());
        };
        fs::create_dir_all(&self.folder)?;
        form::sync(&self.root)?;
        self.begin(first).put(&self.folder)?;
        self.is_begun = true;
        info!(
            "the broadcast {} has begun with {first}",
            self.folder.display()
        );
        Ok(())
    }

    fn delete_old(&mut self) {
        let (gone, result) = old::delete(&self.root, self.keep, SystemTime::now());
        if let Some(gone) = gone {
            self.deleted += gone.get();
            warn!(
                "deleted {gone} pieces that nobody has taken, {} so far",
                self.deleted
            );
        }
        if let Some(trouble) = self.trouble.news(result) {
            warn!("what nobody has taken cannot be deleted: {trouble}");
        }
    }
}
