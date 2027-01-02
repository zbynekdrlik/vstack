//! What lies there, and taking it away.

use std::fs;
use std::path::{self, Path, PathBuf};

use crate::form::{self, Begin, End, Numbers, Piece};
use crate::Error;

/// A broadcast that lies there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Broadcast {
    /// That of its folder.
    pub name: String,
    /// Who makes it.
    pub program: String,
    pub version: String,
    /// The number of its first piece.
    pub first: u64,
    /// How long a whole piece is meant to be.
    pub piece_ms: u32,
    /// Somebody has ended it. Without this it is meant to go on, however long nothing comes.
    pub end: Option<End>,
    folder: PathBuf,
}

/// Takes the pieces away. It remembers nothing, so it may be made anew at any time.
///
/// Whoever reads looks again and again, a few times in a second: [`broadcasts`](Self::broadcasts), then the
/// [`pieces`](Self::pieces) of the one that is to be sent. For each of them
///
/// 1. [`link`](Self::link) puts it into the store of the reader,
/// 2. the reader writes down that it has the piece of this broadcast with this number, so that it knows it
///    also after a loss of the power,
/// 3. [`done`](Self::done) takes it away here.
///
/// After a crash between two of these steps the piece still lies here, and the reader sees in its own
/// records whether it has it already.
///
/// **A broadcast is over when it has an [`end`](Broadcast::end) and no piece of it lies here any more**, asked
/// in this order, as above. Then [`remove`](Self::remove) takes its folder away. When nobody does, a later
/// writer does it a week after the end.
pub struct Reader {
    root: PathBuf,
}

impl Reader {
    /// `root` is the folder with the broadcasts. It may come later.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The broadcasts that lie there, in the order in which they began, which that of their names may not
    /// be. One that cannot be read is an error among them, before the others, which can be used all the
    /// same. That it is of an unknown form ([`Error::Form`]) means that its writer is newer than this.
    ///
    /// # Errors
    ///
    /// When the folder with the broadcasts cannot be read.
    pub fn broadcasts(&self) -> Result<Vec<Result<Broadcast, Error>>, Error> {
        let names = form::names(&self.root)?;
        let found = names
            .into_iter()
            .filter_map(|name| self.broadcast(name).transpose());
        let mut found: Vec<_> = found.collect();
        found.sort_by(|one, other| {
            let key = |it: &Result<Broadcast, Error>| match it {
                Ok(it) => Some((it.first, it.name.clone())),
                Err(_) => None,
            };
            key(one).cmp(&key(other))
        });
        Ok(found)
    }

    /// Nothing when it is no folder of a broadcast.
    fn broadcast(&self, name: String) -> Result<Option<Broadcast>, Error> {
        let folder = self.root.join(&name);
        if !folder.is_dir() {
            return Ok(None);
        }
        let Some(begin) = Begin::of(&folder)? else {
            return Ok(None);
        };
        Ok(Some(Broadcast {
            name,
            program: begin.program,
            version: begin.version,
            first: begin.first,
            piece_ms: begin.piece_ms,
            end: End::of(&folder)?,
            folder,
        }))
    }

    /// The pieces that lie there, by their number. They appear in this order, so a number that is missing
    /// before one that is there will not come any more.
    ///
    /// One of which nothing can be read is an [`Error::Piece`] at its place. When `why` in it is
    /// [`Error::Unreadable`] it will not get better: the reader takes it for a hole, and [`done`](Self::done)
    /// with its number clears it away. Otherwise the disk has a trouble, which may be over at the next look.
    /// When it is not after some seconds, the piece is a hole as well.
    ///
    /// # Errors
    ///
    /// When the folder of the broadcast cannot be read.
    pub fn pieces(&self, broadcast: &Broadcast) -> Result<Vec<Result<Piece, Error>>, Error> {
        let folder = &broadcast.folder;
        // What comes while the names are read may be among them without the one before it. So nothing counts
        // that was not there already.
        let Some(newest) = Numbers::of(folder)?.pieces.pop_last() else {
            return Ok(Vec::new());
        };
        let numbers = Numbers::of(folder)?.pieces;
        let found = numbers.range(..=newest).filter_map(|&number| {
            let found = Piece::of(folder, number).map_err(Box::new);
            let found = found.map_err(|why| Error::Piece { number, why });
            // One that is gone again was there for too long.
            found.transpose()
        });
        Ok(found.collect())
    }

    /// Checks that the file of the piece is the one that was written and gives it a second name, `to`. Both
    /// have to be on the same file system, so nothing is copied. When `to` is there already and is this
    /// piece, from a time when somebody crashed after this, it is right as well.
    ///
    /// # Errors
    ///
    /// [`Error::Spoiled`] when it is not the file that was written. [`Error::File`] when it cannot be read,
    /// also when it is gone because nobody came for it in time, or when it cannot be linked, also because
    /// something else has the name `to`.
    pub fn link(&self, broadcast: &Broadcast, piece: &Piece, to: &Path) -> Result<(), Error> {
        let from = piece.path(&broadcast.folder);
        piece.check(&from)?;
        let link = || {
            if let Err(why) = form::patiently(|| fs::hard_link(&from, to)) {
                // Somebody may have crashed right after this.
                piece.check(to).map_err(|_| why)?;
            }
            // The other name goes next, so this one has to be on the disk.
            path::absolute(to)?.parent().map_or(Ok(()), form::sync)
        };
        link().map_err(|why| Error::file(to, why))
    }

    /// The reader has the piece with this number, or cannot take it, so it goes here. It is no mistake to say
    /// so twice.
    ///
    /// # Errors
    ///
    /// When the files cannot be deleted.
    pub fn done(&self, broadcast: &Broadcast, number: u64) -> Result<(), Error> {
        form::delete(&broadcast.folder, number)
    }

    /// Takes the folder of a broadcast away. That is right when it has ended, or when the same program has
    /// begun another one without ending it.
    ///
    /// # Errors
    ///
    /// [`Error::NotEmpty`] as long as a piece lies in it, and [`Error::InUse`] as long as somebody writes it,
    /// also in the moment in which they end it. It can be tried again then.
    pub fn remove(&self, broadcast: &Broadcast) -> Result<(), Error> {
        form::delete_folder(&broadcast.folder)
    }
}
