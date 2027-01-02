//! The names of the files, and what is in the small ones.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::Error;

/// How long a piece is meant to be.
pub const PIECE_MS: u32 = 2000;

/// What this crate writes and can read.
const FORM: u32 = 1;

const BEGIN: &str = "broadcast.json";
const END: &str = "end.json";
/// What is added to a name until the file is whole.
const PART: &str = ".part";
/// The ending of a piece, and of what is known of it.
const PIECE: &str = ".flv";
const KNOWN: &str = ".json";
const HALF: &str = ".json.part";
/// The ending of the mark that says which piece was the last. There is nothing in it. It stays when all
/// pieces are taken, so that after a crash no number is given twice: a reader would think that it has the
/// second one already.
const LAST: &str = ".last";

#[derive(Deserialize)]
struct Form {
    form: u32,
}

/// What is known of a broadcast from its first piece on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Begin {
    form: u32,
    pub(crate) piece_ms: u32,
    pub(crate) first: u64,
    pub(crate) program: String,
    pub(crate) version: String,
    /// The sha256 of what every piece begins with.
    pub(crate) headers: String,
}

impl Begin {
    pub(crate) fn new(first: u64, program: &str, version: &str, head: &[u8]) -> Self {
        Self {
            form: FORM,
            piece_ms: PIECE_MS,
            first,
            program: program.into(),
            version: version.into(),
            headers: sha256(head),
        }
    }

    /// Nothing when there is no broadcast in the folder.
    pub(crate) fn of(folder: &Path) -> Result<Option<Self>, Error> {
        let path = folder.join(BEGIN);
        // Another form may have other fields, so this comes first.
        match read(&path)? {
            Some(Form { form: FORM }) => read(&path),
            Some(Form { form }) => Err(Error::Form { path, form }),
            None => Ok(None),
        }
    }

    pub(crate) fn put(&self, folder: &Path) -> io::Result<()> {
        put(folder, BEGIN, self)
    }
}

/// Somebody has ended the broadcast.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct End {
    /// The last piece, when there was one.
    pub last: Option<u64>,
}

impl End {
    pub(crate) fn of(folder: &Path) -> Result<Option<Self>, Error> {
        read(&folder.join(END))
    }

    pub(crate) fn put(self, folder: &Path) -> io::Result<()> {
        put(folder, END, &self)
    }

    /// When the broadcast was ended.
    pub(crate) fn written(folder: &Path) -> Option<SystemTime> {
        changed(&folder.join(END))
    }
}

/// What is known of a piece.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Piece {
    /// It grows by one from piece to piece. One that is missing is a hole.
    pub number: u64,
    /// The time of its first picture on the clock of the wall, in ms since 1970.
    pub began_ms: i64,
    /// The time of its first picture in the broadcast, which is that of its first tag.
    pub at_ms: u32,
    /// How long it is, up to the end of its last picture.
    pub ms: u32,
    pub pictures: u32,
    /// The length of the file.
    pub bytes: u64,
    /// Of the file, as 64 digits.
    pub sha256: String,
}

impl Piece {
    pub(crate) fn new(
        number: u64,
        began_ms: i64,
        at_ms: u32,
        ms: u32,
        pictures: u32,
        file: &[u8],
    ) -> Self {
        Self {
            number,
            began_ms,
            at_ms,
            ms,
            pictures,
            bytes: file.len() as u64,
            sha256: sha256(file),
        }
    }

    /// Nothing when it is not there any more.
    pub(crate) fn of(folder: &Path, number: u64) -> Result<Option<Self>, Error> {
        let path = folder.join(name(number, KNOWN));
        match read::<Self>(&path)? {
            Some(other) if other.number != number => Err(Error::Unreadable {
                why: format!("it is of the piece {}", other.number),
                path,
            }),
            found => Ok(found),
        }
    }

    /// Writes the piece, and that it is the last one in place of `before`. Only the last step makes it a
    /// piece.
    pub(crate) fn put(&self, folder: &Path, file: &[u8], before: Option<u64>) -> io::Result<()> {
        write(&folder.join(name(self.number, PIECE)), file)?;
        let mark = folder.join(name(self.number, LAST));
        let moved = before.map(|it| fs::rename(folder.join(name(it, LAST)), &mark));
        if !matches!(moved, Some(Ok(()))) {
            File::create(mark)?;
        }
        put(folder, &name(self.number, KNOWN), self)
    }

    pub(crate) fn path(&self, folder: &Path) -> PathBuf {
        folder.join(name(self.number, PIECE))
    }

    /// Whether this is the file that was written.
    pub(crate) fn check(&self, path: &Path) -> Result<(), Error> {
        let file = fs::read(path).map_err(|why| Error::file(path, why))?;
        if file.len() as u64 == self.bytes && sha256(&file) == self.sha256 {
            return Ok(());
        }
        Err(Error::Spoiled { path: path.into() })
    }
}

/// The numbers that lie in a folder.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Numbers {
    pub(crate) pieces: BTreeSet<u64>,
    /// Of these there is only something that never became a piece, or is just about to.
    pub(crate) halves: BTreeSet<u64>,
    /// The marks of the last piece. More than one only when something went wrong.
    marks: BTreeSet<u64>,
}

impl Numbers {
    /// None when there is no folder.
    pub(crate) fn of(folder: &Path) -> Result<Self, Error> {
        let mut numbers = Self::default();
        for name in names(folder)? {
            let digits = name.split('.').next().unwrap_or_default();
            let Ok(number) = digits.parse() else { continue };
            if name == self::name(number, KNOWN) {
                numbers.pieces.insert(number);
            } else if [PIECE, HALF]
                .iter()
                .any(|it| name == self::name(number, it))
            {
                numbers.halves.insert(number);
            } else if name == self::name(number, LAST) {
                numbers.marks.insert(number);
            }
        }
        numbers.halves.retain(|it| !numbers.pieces.contains(it));
        Ok(numbers)
    }

    /// The last piece that there ever was.
    pub(crate) fn last(&self) -> Option<u64> {
        self.marks.union(&self.pieces).max().copied()
    }
}

/// Deletes a piece or what there is of it, first what makes it one.
pub(crate) fn delete(folder: &Path, number: u64) -> Result<(), Error> {
    for ending in [KNOWN, HALF, PIECE] {
        remove(&folder.join(name(number, ending)))?;
    }
    Ok(())
}

/// Deletes the folder of a broadcast in which no piece lies any more.
pub(crate) fn delete_folder(folder: &Path) -> Result<(), Error> {
    let numbers = Numbers::of(folder)?;
    if !numbers.pieces.is_empty() {
        return Err(Error::NotEmpty {
            path: folder.into(),
        });
    }
    for &number in &numbers.halves {
        delete(folder, number)?;
    }
    // Without its end the broadcast would look as if it went on, so that goes after the beginning.
    for name in [BEGIN, END] {
        remove(&folder.join(name))?;
        remove(&folder.join(format!("{name}{PART}")))?;
    }
    for number in numbers.marks {
        remove(&folder.join(name(number, LAST)))?;
    }
    gone(fs::remove_dir(folder)).map_err(|why| Error::file(folder, why))
}

/// When a piece was written, or what there is of it.
pub(crate) fn written(folder: &Path, number: u64) -> Option<SystemTime> {
    let mut endings = [KNOWN, HALF, PIECE].into_iter();
    endings.find_map(|it| changed(&folder.join(name(number, it))))
}

fn changed(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok()?.modified().ok()
}

/// The folder of a broadcast, whose name must not lead anywhere else.
pub(crate) fn folder(root: &Path, name: &str) -> Result<PathBuf, Error> {
    let mut parts = Path::new(name).components();
    match (parts.next(), parts.next()) {
        (Some(Component::Normal(only)), None) if only == name => Ok(root.join(name)),
        _ => Err(Error::Name { name: name.into() }),
    }
}

/// The names in a folder, none when it is not there. Names that are no text are nothing of ours.
pub(crate) fn names(folder: &Path) -> Result<Vec<String>, Error> {
    let read = || -> io::Result<Vec<String>> {
        let names = fs::read_dir(folder)?.map(|it| Ok(it?.file_name().into_string().ok()));
        names.filter_map(io::Result::transpose).collect()
    };
    match read() {
        Err(gone) if gone.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        names => names.map_err(|why| Error::file(folder, why)),
    }
}

/// What the names of a folder stand for is on the disk, too. Only Windows cannot be asked for it.
pub(crate) fn sync(folder: &Path) -> io::Result<()> {
    if cfg!(unix) {
        File::open(folder)?.sync_all()?;
    }
    Ok(())
}

fn name(number: u64, ending: &str) -> String {
    format!("{number:010}{ending}")
}

fn read<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, Error> {
    let text = match fs::read(path) {
        Err(gone) if gone.kind() == ErrorKind::NotFound => return Ok(None),
        text => text.map_err(|why| Error::file(path, why))?,
    };
    serde_json::from_slice(&text)
        .map(Some)
        .map_err(|why| Error::Unreadable {
            path: path.into(),
            why: why.to_string(),
        })
}

/// The file is there only when it is whole, also after the power was lost.
fn put(folder: &Path, name: &str, what: &impl Serialize) -> io::Result<()> {
    let part = folder.join(format!("{name}{PART}"));
    write(&part, &serde_json::to_vec(what)?)?;
    fs::rename(part, folder.join(name))?;
    sync(folder)
}

fn write(path: &Path, what: &[u8]) -> io::Result<()> {
    let mut file = File::create(path)?;
    file.write_all(what)?;
    file.sync_all()
}

fn remove(path: &Path) -> Result<(), Error> {
    gone(fs::remove_file(path)).map_err(|why| Error::file(path, why))
}

/// Whoever wanted something away has it also when somebody else was faster.
fn gone(removed: io::Result<()>) -> io::Result<()> {
    match removed {
        Err(gone) if gone.kind() == ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

fn sha256(what: &[u8]) -> String {
    let digits = Sha256::digest(what);
    digits.iter().map(|it| format!("{it:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether it does more only a loss of the power would show.
    #[test]
    fn it_asks_for_the_folder_itself() {
        let dir = tempfile::tempdir().unwrap();
        sync(dir.path()).unwrap();
        let gone = sync(&dir.path().join("gone"));
        assert_eq!(gone.is_err(), cfg!(unix));
    }
}
