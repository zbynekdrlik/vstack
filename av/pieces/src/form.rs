//! The names of the files, and what is in the small ones.

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::{Duration, SystemTime};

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
/// What is known of the last piece. It stays when all pieces are taken, so that after a crash no number is
/// given twice: a reader would think that it has the second one already.
const LAST: &str = "last.json";
/// Whoever writes the broadcast has a lock on this.
const LOCK: &str = "lock";
/// What is added to a name until the file is whole.
const PART: &str = ".part";
/// The ending of a piece, and of what is known of it.
const PIECE: &str = ".flv";
const KNOWN: &str = ".json";
const HALF: &str = ".json.part";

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
    /// The last piece, when there was one. After a crash at the wrong moment it may be one that nobody has
    /// ever seen, so there is no use in waiting for it: what lies there is all that there is.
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

    /// The last one that was written in this folder, also when it is not there any more.
    pub(crate) fn last(folder: &Path) -> Result<Option<Self>, Error> {
        read(&folder.join(LAST))
    }

    /// Writes the piece. Only the last step makes it one.
    pub(crate) fn put(&self, folder: &Path, file: &[u8]) -> io::Result<()> {
        write(&folder.join(name(self.number, PIECE)), file)?;
        put(folder, LAST, self)?;
        put(folder, &name(self.number, KNOWN), self)
    }

    /// The time of its end in the broadcast.
    pub(crate) fn end_ms(&self) -> u32 {
        self.at_ms.saturating_add(self.ms)
    }

    pub(crate) fn path(&self, folder: &Path) -> PathBuf {
        folder.join(name(self.number, PIECE))
    }

    /// Whether this is the file that was written.
    pub(crate) fn check(&self, path: &Path) -> Result<(), Error> {
        let file = patiently(|| fs::read(path)).map_err(|why| Error::file(path, why))?;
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
            }
        }
        numbers.halves.retain(|it| !numbers.pieces.contains(it));
        Ok(numbers)
    }
}

/// Deletes a piece or what there is of it, first what makes it one.
pub(crate) fn delete(folder: &Path, number: u64) -> Result<(), Error> {
    remove_all(folder, number, TRIES)
}

/// The same without waiting when somebody else has a hand on it.
pub(crate) fn delete_at_once(folder: &Path, number: u64) -> Result<(), Error> {
    remove_all(folder, number, 1)
}

fn remove_all(folder: &Path, number: u64, tries: u32) -> Result<(), Error> {
    for ending in [KNOWN, HALF, PIECE] {
        remove(&folder.join(name(number, ending)), tries)?;
    }
    Ok(())
}

/// Takes the lock of a broadcast, which lasts as long as what it gives and ends with the process in any case.
pub(crate) fn lock(folder: &Path) -> Result<File, Error> {
    let mut open = OpenOptions::new();
    let open = open.write(true).create(true).truncate(false);
    let path = folder.join(LOCK);
    let file = patiently(|| open.open(&path)).map_err(|why| Error::file(folder, why))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(Error::InUse {
            path: folder.into(),
        }),
        Err(TryLockError::Error(why)) => Err(Error::file(folder, why)),
    }
}

/// Deletes the folder of a broadcast in which no piece lies any more, and that nobody writes.
pub(crate) fn delete_folder(folder: &Path) -> Result<(), Error> {
    if !is_there(folder)? {
        return Ok(());
    }
    let lock = lock(folder)?;
    let numbers = Numbers::of(folder)?;
    if !numbers.pieces.is_empty() {
        return Err(Error::NotEmpty {
            path: folder.into(),
        });
    }
    for number in numbers.halves {
        delete(folder, number)?;
    }
    // Without its end the broadcast would look as if it went on, so that goes after the beginning.
    for name in [BEGIN, END, LAST] {
        remove(&folder.join(name), TRIES)?;
        remove(&folder.join(format!("{name}{PART}")), TRIES)?;
    }
    // On Windows an open file keeps its folder.
    drop(lock);
    remove(&folder.join(LOCK), TRIES)?;
    gone(patiently(|| fs::remove_dir(folder))).map_err(|why| Error::file(folder, why))
}

/// Whether others can see the broadcast.
pub(crate) fn is_begun(folder: &Path) -> Result<bool, Error> {
    is_there(&folder.join(BEGIN))
}

/// When it cannot be told, that is not the same as if it were not there.
pub(crate) fn is_there(path: &Path) -> Result<bool, Error> {
    patiently(|| path.try_exists()).map_err(|why| Error::file(path, why))
}

/// While somebody deletes a file, Windows denies everybody else the access to it, and says only then that it is
/// not there. So there it is tried so often, each time a millisecond later. Everywhere else a denial lasts.
const TRIES: u32 = if cfg!(windows) { 200 } else { 1 };

pub(crate) fn patiently<T>(access: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    tried(TRIES, access)
}

fn tried<T>(times: u32, mut access: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for _ in 1..times {
        match access() {
            Err(why) if why.kind() == ErrorKind::PermissionDenied => {}
            result => return result,
        }
        sleep(Duration::from_millis(1));
    }
    access()
}

/// When a piece was written, or what there is of it.
pub(crate) fn written(folder: &Path, number: u64) -> Option<SystemTime> {
    let mut endings = [KNOWN, HALF, PIECE].into_iter();
    endings.find_map(|it| changed(&folder.join(name(number, it))))
}

fn changed(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok()?.modified().ok()
}

/// The folder of a broadcast. Its name must not lead anywhere else, and Windows has to be able to hold it.
pub(crate) fn folder(root: &Path, name: &str) -> Result<PathBuf, Error> {
    let is_right = |it: char| it.is_alphanumeric() || "-_. ".contains(it);
    let ends = [name.chars().next(), name.chars().last()];
    if !name.chars().all(is_right) || ends.iter().any(|it| it.is_none_or(|it| ". ".contains(it))) {
        return Err(Error::Name { name: name.into() });
    }
    Ok(root.join(name))
}

/// The names in a folder, none when it is not there. Names that are no text are nothing of ours.
pub(crate) fn names(folder: &Path) -> Result<Vec<String>, Error> {
    let read = || -> io::Result<Vec<String>> {
        let names = fs::read_dir(folder)?.map(|it| Ok(it?.file_name().into_string().ok()));
        names.filter_map(io::Result::transpose).collect()
    };
    match patiently(read) {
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
    let text = match patiently(|| fs::read(path)) {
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
    let name = folder.join(name);
    patiently(|| fs::rename(&part, &name))?;
    sync(folder)
}

fn write(path: &Path, what: &[u8]) -> io::Result<()> {
    let mut file = File::create(path)?;
    file.write_all(what)?;
    file.sync_all()
}

fn remove(path: &Path, tries: u32) -> Result<(), Error> {
    gone(tried(tries, || fs::remove_file(path))).map_err(|why| Error::file(path, why))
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

    #[test]
    fn a_denied_access_is_tried_again_for_a_moment() {
        let after = |times, last: ErrorKind| {
            let mut tries = 0;
            let result = tried(5, || {
                tries += 1;
                let is_denied = tries <= times;
                let why = if is_denied {
                    ErrorKind::PermissionDenied
                } else {
                    last
                };
                Err::<(), _>(why.into())
            });
            (result.unwrap_err().kind(), tries)
        };
        assert_eq!(after(3, ErrorKind::NotFound), (ErrorKind::NotFound, 4));
        // Nothing else gets better by waiting, and a denial may last.
        assert_eq!(
            after(0, ErrorKind::StorageFull),
            (ErrorKind::StorageFull, 1)
        );
        let denied = ErrorKind::PermissionDenied;
        assert_eq!(after(9, denied), (denied, 5));
    }

    #[test]
    fn what_has_another_name_is_not_ours() {
        let dir = tempfile::tempdir().unwrap();
        let ours = ["0000000004.flv", "0000000005.json.part", "0000000006.json"];
        for name in ours {
            fs::write(dir.path().join(name), "").unwrap();
        }
        let right = Numbers {
            pieces: [6].into(),
            halves: [4, 5].into(),
        };
        assert_eq!(Numbers::of(dir.path()).unwrap(), right);
        for name in ["2.flv", "0000000003.txt", "0000000003", "x.flv", "lock"] {
            fs::write(dir.path().join(name), "").unwrap();
        }
        assert_eq!(Numbers::of(dir.path()).unwrap(), right);
    }

    /// Whether it does more only a loss of the power would show.
    #[test]
    fn it_asks_for_the_folder_itself() {
        let dir = tempfile::tempdir().unwrap();
        sync(dir.path()).unwrap();
        let gone = sync(&dir.path().join("gone"));
        assert_eq!(gone.is_err(), cfg!(unix));
    }
}
