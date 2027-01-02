//! Which tags belong to which piece, and when a piece is whole.

use std::collections::VecDeque;
use std::fs::{self, File};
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
/// The same when no piece begins for so long, because there are no key pictures.
const LONGEST_MS: u32 = 30_000;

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
    /// What nobody has taken for so long, by the clock of the computer, is deleted, in all broadcasts. So
    /// everything goes when that clock jumps ahead by more. See [`KEEP`].
    pub keep: Duration,
}

/// Writes the pieces of one broadcast.
///
/// It takes the bodies of ready FLV tags, in the order of their times for the pictures and for the sound,
/// and the time of each in the broadcast, which is 0 at its very first picture and goes on through holes and
/// crashes. A piece begins where the caller says so, with a key picture. What the decoders have to know first is
/// in [`Setup`] and stays the same. The same header among the pictures or the sound is passed over, and another
/// one is an error: then another broadcast has to begin.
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
/// // The two seconds since 1970, and from then on one more for each piece.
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
/// A piece also ends when the pictures have stopped (10 s of sound without one) or when no key picture comes
/// any more (30 s). The pictures after that are left out until the next piece begins.
///
/// **Numbers and times only go up**, and a piece that goes back is refused. So neither of them may come from a
/// clock that somebody can set back: until it has caught up again there would be no piece at all. Such a clock
/// is good for the very first number and for how much is missing after a crash. From then on the time comes
/// from the pictures, and the number is one more for each piece. When something is missing, a number has to
/// be left out. [`next_number`](Self::next_number) knows when.
///
/// **After a crash** [`open`](Self::open) goes on with the same broadcast, and the time in it goes on by as much
/// as has passed. [`last`](Self::last) has the last piece, whose two times say how the clock of the wall and
/// the time in the broadcast belong together. When the time that comes out lies before the end of that piece,
/// take its end. When there is no last one nobody has seen any, so this may begin again with the number
/// [`first`](Self::first) and the time 0.
///
/// **On the thread of the caller:** a call may take as long as the disk does, which has to have a piece
/// before it is one. Every other call only keeps what it gets.
///
/// Dropping it is like a crash: what is not written yet, up to two pieces, is gone, and the broadcast does
/// not end. Without another writer [`end_abandoned`] can end it then.
pub struct Writer {
    root: PathBuf,
    folder: PathBuf,
    program: String,
    version: String,
    keep: Duration,
    /// What every piece begins with.
    head: Vec<u8>,
    picture_header: Vec<u8>,
    sound_header: Vec<u8>,
    /// Nobody else may write the broadcast. It is there from when the broadcast can be seen.
    lock: Option<File>,
    first: Option<u64>,
    /// A piece has to have a bigger number than this.
    newest: Option<u64>,
    /// Something is missing between that one and the next.
    has_hole: bool,
    /// What was written last.
    last: Option<Piece>,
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
    lost_pictures: u64,
    late_sounds: u64,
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
        let most = if span < PIECE_MS { PIECE_MS } else { ms };
        self.at_ms.saturating_add(ms.min(most))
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
    /// - [`Error::InUse`]: another writer, which may hang, still has it. On Windows that may be so for a moment
    ///   after it was killed.
    /// - [`Error::Name`] when the name cannot be that of a folder, and [`Error::TooLong`] for a header.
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
            picture_header: picture_header.into(),
            sound_header: sound_header.into(),
            lock: None,
            first: None,
            newest: None,
            has_hole: false,
            last: None,
            open: VecDeque::new(),
            takes: false,
            sound: VecDeque::new(),
            sounded: 0,
            until: 0,
            picture_ms: 0,
            deleted: 0,
            lost_pictures: 0,
            late_sounds: 0,
            trouble: Trouble::default(),
        };
        writer.go_on()?;
        writer.delete_old();
        Ok(writer)
    }

    /// With what there is already.
    fn go_on(&mut self) -> Result<(), Error> {
        let path = self.folder.clone();
        let Some(found) = Found::of(&path, &self.program)? else {
            // Somebody may have been gone while they took it away.
            let end = End::of(&path)?;
            return end.map_or(Ok(()), |_| Err(Error::Ended { path }));
        };
        if found.end.is_some() {
            return Err(Error::Ended { path });
        }
        let first = found.begin.first;
        if found.begin.headers != self.begin(first).headers {
            return Err(Error::OtherHeaders { path });
        }
        found.delete_halves(&path)?;
        info!(
            "goes on with the broadcast {}, which began with {first}, after {:?}",
            path.display(),
            found.last.as_ref().map(|it| it.number),
        );
        self.lock = Some(found.lock);
        self.first = Some(first);
        self.last = found.last;
        // The first one may have begun and never been there.
        let last = self.last.as_ref();
        self.newest = last.map_or(first.checked_sub(1), |it| Some(it.number));
        // That of which nothing was whole yet.
        self.has_hole = last.is_some();
        self.until = last.map_or(0, Piece::end_ms);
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
        let before_ms = self.open.back().map_or(self.until, Open::last_ms);
        if at_ms < before_ms {
            return Err(Error::Backwards { at_ms, before_ms });
        }
        let pictures = vec![Tag::new(Kind::Picture, at_ms, body)?];
        self.open.push_back(Open {
            number,
            began_ms,
            at_ms,
            pictures,
        });
        self.takes = true;
        self.newest = Some(number);
        self.has_hole = false;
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
    /// - [`Error::Lost`]: a piece could not be written and is a hole now.
    /// - [`Error::NewHeader`]: another broadcast has to begin.
    /// - Any other: it is left out, because its time is before that of the picture before it, or it is too
    ///   long.
    pub fn picture(&mut self, at_ms: u32, body: &[u8]) -> Result<(), Error> {
        if is_known(Kind::Picture, body, &self.picture_header)? {
            return Ok(());
        }
        let Some(piece) = self.open.back_mut().filter(|_| self.takes) else {
            self.lost_pictures += 1;
            // Before the very first piece nothing can be missing.
            self.has_hole = self.newest >= self.first;
            return Ok(());
        };
        let before_ms = piece.last_ms();
        if at_ms < before_ms {
            return Err(Error::Backwards { at_ms, before_ms });
        }
        if at_ms - piece.at_ms >= LONGEST_MS {
            self.lost_pictures += 1;
            return self.cut("no key picture");
        }
        piece.pictures.push(Tag::new(Kind::Picture, at_ms, body)?);
        Ok(())
    }

    /// The newest piece cannot go on, so all that are open are written as they are.
    fn cut(&mut self, why: &str) -> Result<(), Error> {
        warn!("{why} for too long, so the piece {:?} ends", self.newest);
        self.takes = false;
        self.has_hole = true;
        self.write_all()
    }

    /// Some sound, which goes to the piece that its time is in. It may come before the pictures of that time
    /// or after them, up to the length of a piece.
    ///
    /// # Errors
    ///
    /// - [`Error::Lost`]: a piece could not be written and is a hole now.
    /// - [`Error::NewHeader`]: another broadcast has to begin.
    /// - [`Error::TooLong`]: it is left out.
    pub fn sound(&mut self, at_ms: u32, body: &[u8]) -> Result<(), Error> {
        if is_known(Kind::Sound, body, &self.sound_header)? {
            return Ok(());
        }
        let tag = Tag::new(Kind::Sound, at_ms, body)?;
        self.sounded = at_ms;
        if at_ms < self.until {
            self.late_sounds += 1;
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
        result.and(self.cut("no picture"))
    }

    /// Somebody has ended the broadcast. What is there becomes the last piece.
    ///
    /// # Errors
    ///
    /// [`Error::Lost`] when a piece could not be written, the first one when there are two. The broadcast has
    /// ended all the same, when this could begin it at all. After any other error it has not:
    /// [`end_abandoned`] can try it again.
    pub fn end(mut self) -> Result<(), Error> {
        let result = self.write_all();
        if self.lock.is_none() || !form::is_begun(&self.folder)? {
            return result;
        }
        put_end(&self.folder, self.last.as_ref().map(|it| it.number))?;
        result
    }

    /// The number of the first piece of the broadcast, also of one that this only goes on with. Its first
    /// picture has the time 0.
    pub fn first(&self) -> Option<u64> {
        self.first
    }

    /// The number of the next piece for who counts them, when its key picture has the time `at_ms`: one more
    /// than that of the newest, and two more when something is missing since then. That is so after a crash,
    /// after a piece that had to end, when pictures were left out, and when nothing came for 10 s. Nothing for
    /// a new broadcast, whose first number the caller has.
    pub fn next_number(&self, at_ms: u32) -> Option<u64> {
        let pause_ms = |piece: &Open| at_ms.saturating_sub(piece.last_ms());
        let has_paused = self.open.back().map(pause_ms) >= Some(STOPPED_MS);
        let next = |newest| newest + 1 + u64::from(self.has_hole || has_paused);
        self.newest.map(next).or(self.first)
    }

    /// The last piece that was written, also before a crash and when it is taken already. After a crash at the
    /// wrong moment it may be one that nobody has ever seen.
    pub fn last(&self) -> Option<&Piece> {
        self.last.as_ref()
    }

    /// So many pieces were deleted since this was opened, because nobody has taken them.
    pub fn deleted(&self) -> u64 {
        self.deleted
    }

    /// So many pictures were left out because no piece had begun for them: before the first key picture, and
    /// after a piece that had to end.
    pub fn lost_pictures(&self) -> u64 {
        self.lost_pictures
    }

    /// So many pieces of sound came when their piece was written already, and are missing in it.
    pub fn late_sounds(&self) -> u64 {
        self.late_sounds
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

    fn write_all(&mut self) -> Result<(), Error> {
        let mut result = Ok(());
        while let Some(piece) = self.open.pop_front() {
            result = result.and(self.write(piece));
        }
        result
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
        let written = self.show().and_then(|()| {
            let put = piece.put(&self.folder, &file);
            put.map_err(|why| Error::file(&self.folder, why))
        });
        written.map_err(|why| {
            error!("the piece {number} is lost: {why}");
            if let Err(why) = form::delete(&self.folder, number) {
                warn!("what there is of the piece {number} stays: {why}");
            }
            let why = Box::new(why);
            Error::Lost { number, why }
        })?;
        self.last = Some(piece);
        debug!(
            "wrote the piece {number}: {ms} ms, {pictures} pictures, {} bytes",
            file.len()
        );
        Ok(())
    }

    /// Lets others see the broadcast. Somebody may have cleared it away by hand, so this is asked again with
    /// each piece.
    fn show(&mut self) -> Result<(), Error> {
        let (folder, Some(first)) = (&self.folder, self.first) else {
            return Ok(());
        };
        if form::is_begun(folder)? {
            // Without the lock it is that of another writer, who was faster.
            let is_ours = self.lock.is_some();
            let path = folder.clone();
            return is_ours.then_some(()).ok_or(Error::InUse { path });
        }
        let make = || {
            fs::create_dir_all(folder)?;
            form::sync(&self.root)
        };
        make().map_err(|why| Error::file(folder, why))?;
        // First the old one goes, which may be on the same file.
        self.lock = None;
        self.lock = Some(form::lock(folder)?);
        let begun = self.begin(first).put(folder);
        begun.map_err(|why| Error::file(folder, why))?;
        info!("the broadcast {} has begun with {first}", folder.display());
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

/// Ends a broadcast whose writer is gone, without going on with it. So nobody has to know its headers: when the
/// writer has crashed, somebody may have ended the broadcast before there was another one, and when the
/// headers have changed, another broadcast has begun.
///
/// What the writer left half written goes away. When the broadcast has ended already, or nothing lies there,
/// there is nothing to do. [`Reader::broadcasts`](crate::Reader::broadcasts) has the names.
///
/// # Errors
///
/// - [`Error::OtherProgram`]: it is not that of `program`.
/// - [`Error::InUse`]: somebody still writes it.
/// - [`Error::Name`], or when something cannot be read, deleted or written.
pub fn end_abandoned(root: &Path, name: &str, program: &str) -> Result<(), Error> {
    let folder = form::folder(root, name)?;
    let found = Found::of(&folder, program)?;
    let Some(found) = found.filter(|it| it.end.is_none()) else {
        return Ok(());
    };
    found.delete_halves(&folder)?;
    let last = found.last.as_ref().map(|it| it.number);
    put_end(&folder, last)
}

fn put_end(folder: &Path, last: Option<u64>) -> Result<(), Error> {
    let end = End { last }.put(folder);
    end.map_err(|why| Error::file(folder, why))?;
    info!("the broadcast {} has ended with {last:?}", folder.display());
    Ok(())
}

/// A broadcast of this program that lies there already. Nobody else can write it now.
struct Found {
    lock: File,
    begin: Begin,
    end: Option<End>,
    last: Option<Piece>,
}

impl Found {
    fn of(folder: &Path, program: &str) -> Result<Option<Self>, Error> {
        if !form::is_there(folder)? {
            return Ok(None);
        }
        let lock = form::lock(folder)?;
        let Some(begin) = Begin::of(folder)? else {
            return Ok(None);
        };
        if begin.program != program {
            let (path, program) = (folder.into(), begin.program);
            return Err(Error::OtherProgram { path, program });
        }
        Ok(Some(Self {
            lock,
            begin,
            end: End::of(folder)?,
            last: Piece::last(folder)?,
        }))
    }

    /// What a crash has left.
    fn delete_halves(&self, folder: &Path) -> Result<(), Error> {
        let halves = Numbers::of(folder)?.halves;
        halves.iter().try_for_each(|it| form::delete(folder, *it))
    }
}

/// Whether it is the header that is known already, and not a picture or a sound.
fn is_known(kind: Kind, body: &[u8], header: &[u8]) -> Result<bool, Error> {
    match flv::is_header(kind, body) {
        true if body != header => Err(Error::NewHeader),
        is_header => Ok(is_header),
    }
}
