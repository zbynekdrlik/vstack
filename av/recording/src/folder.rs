//! The folder of the recordings: names that nobody has yet, and the room.

use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp, ZonedDateTime};
use rustix::fs::statvfs;

use crate::Begun;

/// How the names begin: the time at which the file was begun, by the clock on the wall. In the form
/// of `strftime`.
pub const NAMED: &str = "%Y-%m-%d %H-%M-%S";
/// How many names are tried, each a second later than the one before.
const NAMES: i64 = 60;

/// After it was full for a recording, there has to be so much more before one begins.
pub const MORE: u64 = 1_000_000_000;

/// The bytes that are left on the disk, and whether that is enough for a recording.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Room {
    /// The folder is not there.
    #[default]
    Away,
    Full(u64),
    Free(u64),
}

impl Room {
    /// What it is now, with so many bytes left, for a recording that leaves `kept` of them free. One
    /// that was full needs [`MORE`] than that, or a recording would begin and end again and again.
    pub fn then(self, left: u64, kept: u64) -> Self {
        let least = match self {
            Self::Full(_) => kept + MORE,
            _ => kept,
        };
        if left < least {
            Self::Full(left)
        } else {
            Self::Free(left)
        }
    }

    pub fn left(self) -> u64 {
        match self {
            Self::Away => 0,
            Self::Full(left) | Self::Free(left) => left,
        }
    }
}

/// Where the files go. It is never made: the disk may be away.
#[derive(Clone, Debug)]
pub struct Folder(PathBuf);

impl Folder {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self(path.into())
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// The bytes that are left on its disk.
    pub fn left(&self) -> io::Result<u64> {
        let disk = statvfs(&self.0)?;
        Ok(disk.f_bavail * disk.f_frsize)
    }

    /// Begins a file and tells its name: the local time of `start_ns`, in ns since 1970, and then
    /// `ending`, such as `.mkv` or ` cam2.mkv`. When the name is taken, it gets the one of the next
    /// second. A file that is there is never touched.
    pub fn begin(&self, start_ns: i64, ending: &str) -> io::Result<(Begun, String)> {
        let start = Timestamp::from_nanosecond(start_ns.into()).map_err(io::Error::other)?;
        self.begin_at(&start.to_zoned_datetime(TimeZone::system()), ending)
    }

    fn begin_at(&self, start: &ZonedDateTime, ending: &str) -> io::Result<(Begun, String)> {
        for later in 0..NAMES {
            let at = start.saturating_add(SignedDuration::from_secs(later));
            let name = format!("{}{ending}", at.strftime(NAMED));
            let mut options = OpenOptions::new();
            let options = options.write(true).create_new(true);
            let file = match options.open(self.0.join(&name)) {
                Ok(file) => file,
                Err(taken) if taken.kind() == ErrorKind::AlreadyExists => continue,
                Err(why) => return Err(why),
            };
            // The name is in the folder also after a power failure.
            File::open(&self.0)?.sync_all()?;
            return Ok((Box::new(file), name));
        }
        let taken = "all names of the next minute are taken";
        Err(io::Error::new(ErrorKind::AlreadyExists, taken))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::tempdir;

    use super::*;

    fn at(time: &str) -> ZonedDateTime {
        time.parse().unwrap()
    }

    #[test]
    fn a_name_that_is_taken_becomes_the_one_of_the_next_second() {
        let dir = tempdir().unwrap();
        let folder = Folder::new(dir.path());
        let start = at("2026-12-20T09:59:59+01:00[Europe/Bratislava]");
        let begin = |ending: &str| {
            let (file, name) = folder.begin_at(&start, ending).unwrap();
            file.put(name.as_bytes(), 0).unwrap();
            name
        };
        assert_eq!(begin(".mkv"), "2026-12-20 09-59-59.mkv");
        assert_eq!(begin(".mkv"), "2026-12-20 10-00-00.mkv");
        assert_eq!(begin(" cam2.mkv"), "2026-12-20 09-59-59 cam2.mkv");
        for name in ["2026-12-20 09-59-59.mkv", "2026-12-20 10-00-00.mkv"] {
            let content = fs::read_to_string(dir.path().join(name)).unwrap();
            assert_eq!(content, name, "nothing was written over");
        }
    }

    #[test]
    fn the_name_is_in_the_time_of_this_computer() {
        let dir = tempdir().unwrap();
        let start: Timestamp = "2026-12-20T09:00:00.4Z".parse().unwrap();
        let start_ns = start.as_nanosecond() as i64;
        let (_, name) = Folder::new(dir.path()).begin(start_ns, ".mkv").unwrap();
        let here = start.to_zoned_datetime(TimeZone::system());
        assert_eq!(name, format!("{}.mkv", here.strftime(NAMED)));
    }

    #[test]
    fn it_does_not_look_for_a_name_for_ever() {
        let dir = tempdir().unwrap();
        let folder = Folder::new(dir.path());
        let start = at("2026-12-20T10:00:00+01:00[Europe/Bratislava]");
        for _ in 0..NAMES {
            folder.begin_at(&start, ".mkv").unwrap();
        }
        let why = folder.begin_at(&start, ".mkv").err().unwrap();
        assert_eq!(why.kind(), ErrorKind::AlreadyExists);
    }

    #[test]
    fn a_folder_that_is_not_there_is_not_made() {
        let dir = tempdir().unwrap();
        let away = Folder::new(dir.path().join("disk"));
        assert_eq!(away.path(), dir.path().join("disk"));
        let why = away.begin(0, ".mkv").err().unwrap();
        assert_eq!(why.kind(), ErrorKind::NotFound, "the disk may be away");
        assert_eq!(away.left().unwrap_err().kind(), ErrorKind::NotFound);
        assert!(!away.path().exists());
    }

    #[test]
    fn it_tells_the_bytes_that_are_left() {
        let dir = tempdir().unwrap();
        let mut df = std::process::Command::new("df");
        let df = df.args(["--output=avail", "-B1"]).arg(dir.path());
        let said = String::from_utf8(df.output().unwrap().stdout).unwrap();
        let expected: u64 = said.lines().last().unwrap().trim().parse().unwrap();
        let left = Folder::new(dir.path()).left().unwrap();
        // Others write to the disk, too.
        let off = left.abs_diff(expected);
        assert!(off <= expected / 10, "{left}, and df says {expected}");
    }

    #[test]
    fn a_full_disk_needs_more_room_to_begin_again() {
        const KEPT: u64 = 7_000_000_000;
        let mut room = Room::Away;
        assert_eq!(room.left(), 0);
        for (left, is_full) in [
            (KEPT, false),
            (KEPT - 1, true),
            (KEPT, true),
            (KEPT + 999_999_999, true),
            (KEPT + 1_000_000_000, false),
            (KEPT, false),
        ] {
            room = room.then(left, KEPT);
            assert_eq!(room.left(), left);
            assert_eq!(room == Room::Full(left), is_full, "{room:?}");
            assert_eq!(room == Room::Free(left), !is_full, "{room:?}");
        }
    }
}
