//! What nobody has taken, because who reads is not there for long.

use std::num::NonZeroU64;
use std::path::Path;
use std::time::{Duration, SystemTime};

use crate::form::{self, End, Numbers};
use crate::reader::Reader;
use crate::Error;

/// How long the word stays that a broadcast has ended, when nobody takes it away. A reader that comes after a
/// few days would think otherwise that it goes on.
const WEEK: Duration = Duration::from_secs(7 * 24 * 3600);

/// Deletes the pieces that lie there for longer than `keep`, the oldest first, and the broadcasts that have
/// ended long ago and have none any more. Says how many pieces went, if any, and what stood in the way.
pub(crate) fn delete(
    root: &Path,
    keep: Duration,
    now: SystemTime,
) -> (Option<NonZeroU64>, Result<(), Error>) {
    let (mut gone, mut result) = (0, Ok(()));
    let mut note = |done: Result<(), Error>| {
        let is_done = done.is_ok();
        if result.is_ok() {
            result = done;
        }
        is_done
    };
    // A clock that went back makes something look as if it were still to come. That is not old.
    let is_old = |written: Option<SystemTime>, keep| {
        written.is_some_and(|it| now.duration_since(it).is_ok_and(|age| age > keep))
    };
    let found = match Reader::new(root).broadcasts() {
        Ok(found) => found,
        Err(why) => return (None, Err(why)),
    };
    // What cannot be read belongs to somebody else.
    for broadcast in found.into_iter().flatten() {
        let folder = root.join(&broadcast.name);
        let numbers = match Numbers::of(&folder) {
            Ok(numbers) => numbers,
            Err(why) => {
                note(Err(why));
                continue;
            }
        };
        let all = numbers.pieces.union(&numbers.halves);
        for &number in all.filter(|it| is_old(form::written(&folder, **it), keep)) {
            // The next time comes with the next piece, so there is no need to wait for anybody.
            if note(form::delete_at_once(&folder, number)) && numbers.pieces.contains(&number) {
                gone += 1;
            }
        }
        let is_over = is_old(End::written(&folder), WEEK);
        if is_over && Numbers::of(&folder).is_ok_and(|left| left.pieces.is_empty()) {
            note(form::delete_folder(&folder));
        }
    }
    (NonZeroU64::new(gone), result)
}

/// What stood in the way at the last try, so that it is said once and not with every piece.
#[derive(Default)]
pub(crate) struct Trouble(Option<String>);

impl Trouble {
    /// What there is to say now.
    pub(crate) fn news(&mut self, result: Result<(), Error>) -> Option<&str> {
        let trouble = result.err().map(|why| why.to_string());
        let is_new = trouble != self.0;
        self.0 = trouble;
        self.0.as_deref().filter(|_| is_new)
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};

    use tempfile::tempdir;

    use super::*;
    use crate::{Setup, Writer, KEEP};

    const AGE: Duration = Duration::from_secs(100);

    /// A broadcast with so many pieces. None of its writer's own is old.
    fn write(root: &Path, name: &str, first: u64, pieces: u64) -> Writer {
        let mut writer = Writer::open(&Setup {
            root,
            name,
            program: "streamer",
            version: "1",
            picture_header: &[],
            sound_header: &[],
            keep: KEEP,
        })
        .unwrap();
        for number in 0..=pieces {
            let at_ms = number as u32 * 2000;
            writer.piece(first + number, 0, at_ms, &[0x17, 1]).unwrap();
            writer.sound(at_ms, &[]).unwrap();
        }
        writer
    }

    /// All files there were written so long before `now`.
    fn age(folder: &Path, now: SystemTime, age: Duration) {
        for entry in fs::read_dir(folder).unwrap() {
            let file = File::options()
                .write(true)
                .open(entry.unwrap().path())
                .unwrap();
            file.set_modified(now - age).unwrap();
        }
    }

    fn names(folder: &Path) -> Vec<String> {
        let mut names = form::names(folder).unwrap();
        names.sort();
        names
    }

    #[test]
    fn what_lies_there_for_too_long_goes() {
        let dir = tempdir().unwrap();
        let (root, now) = (dir.path(), SystemTime::now());
        let on = write(root, "on", 1, 2);
        age(&root.join("on"), now, AGE);
        let delete = |now| {
            let (gone, result) = delete(root, AGE, now);
            result.unwrap();
            gone.map_or(0, NonZeroU64::get)
        };
        // Exactly as long as it may.
        assert_eq!(delete(now), 0);
        // One is taken just now, and one is only half there.
        fs::write(root.join("on/0000000002.json"), "{}").unwrap();
        fs::write(root.join("on/0000000009.flv"), "half").unwrap();
        fs::write(root.join("on/0000000008.flv"), "half").unwrap();
        let half = File::options()
            .write(true)
            .open(root.join("on/0000000008.flv"))
            .unwrap();
        half.set_modified(now - AGE).unwrap();
        let later = now + Duration::from_secs(1);
        assert_eq!(delete(later), 1);
        let left = [
            "0000000002.flv",
            "0000000002.json",
            "0000000009.flv",
            "broadcast.json",
            "last.json",
            "lock",
        ];
        assert_eq!(names(&root.join("on")), left);
        // It goes on, so its folder stays.
        assert_eq!(delete(later + 2 * AGE), 1);
        assert_eq!(
            names(&root.join("on")),
            ["broadcast.json", "last.json", "lock"]
        );
        drop(on);
    }

    #[test]
    fn a_broadcast_goes_a_week_after_its_end() {
        let dir = tempdir().unwrap();
        let (root, now) = (dir.path(), SystemTime::now());
        assert_eq!(WEEK.as_secs(), 604_800);
        write(root, "ended", 1, 1).end().unwrap();
        age(&root.join("ended"), now, AGE);
        fs::create_dir(root.join("other")).unwrap();
        fs::write(root.join("other/broadcast.json"), "{\"form\":2}").unwrap();
        fs::write(root.join("other/0000000001.json"), "{}").unwrap();
        age(&root.join("other"), now, AGE);
        let delete = |now| {
            let (gone, result) = delete(root, AGE, now);
            result.unwrap();
            gone.map_or(0, NonZeroU64::get)
        };
        let gone = delete(now);
        assert_eq!(
            (gone, names(root)),
            (0, vec!["ended".into(), "other".into()])
        );
        // One of its pieces is younger than its end.
        let young = File::options()
            .write(true)
            .open(root.join("ended/0000000002.json"))
            .unwrap();
        young.set_modified(now + WEEK).unwrap();
        assert_eq!(delete(now + WEEK), 1);
        assert_eq!(names(root), ["ended", "other"]);
        // A clock that went back does not make it old.
        assert_eq!(delete(now - 10 * AGE), 0);
        young.set_modified(now - AGE).unwrap();
        let end = now - AGE + WEEK;
        assert_eq!(delete(end), 1);
        assert_eq!(names(root), ["ended", "other"]);
        assert_eq!(delete(end + Duration::from_secs(1)), 0);
        // What a newer writer has made is left to those who know it.
        assert_eq!(names(root), ["other"]);
        assert_eq!(names(&root.join("other")).len(), 2);
    }

    #[test]
    fn what_cannot_be_deleted_does_not_stop_the_others() {
        let dir = tempdir().unwrap();
        let (root, now) = (dir.path(), SystemTime::now());
        write(root, "a", 1, 0).end().unwrap();
        write(root, "b", 2, 0).end().unwrap();
        fs::remove_file(root.join("a/0000000001.flv")).unwrap();
        fs::create_dir(root.join("a/0000000001.flv")).unwrap();
        let (gone, result) = delete(root, AGE, now + 2 * WEEK);
        assert!(result.unwrap_err().to_string().contains("0000000001.flv"));
        assert_eq!(gone, NonZeroU64::new(1));
        assert_eq!(names(root), ["a"]);
    }

    #[test]
    fn a_trouble_is_said_once() {
        let mut trouble = Trouble::default();
        let why = |number| Err(Error::NoKeyPicture { number });
        assert_eq!(trouble.news(Ok(())), None);
        let is = "the piece 7 does not begin with a key picture";
        assert_eq!(trouble.news(why(7)), Some(is));
        assert_eq!(trouble.news(why(7)), None);
        assert!(trouble.news(why(8)).is_some());
        assert_eq!(trouble.news(Ok(())), None);
        assert_eq!(trouble.news(why(7)), Some(is));
    }

    #[test]
    fn a_writer_clears_up_when_it_opens_and_with_each_piece() {
        let dir = tempdir().unwrap();
        let (root, now) = (dir.path(), SystemTime::now());
        write(root, "before", 1, 2).end().unwrap();
        age(&root.join("before"), now, 2 * WEEK);
        let mut writer = write(root, "on", 11, 1);
        assert_eq!((writer.deleted(), names(root)), (3, vec!["on".into()]));
        age(&root.join("on"), now, 2 * KEEP);
        writer.piece(13, 0, 4000, &[0x17, 1]).unwrap();
        writer.sound(4000, &[]).unwrap();
        let last = writer.last().map(|it| it.number);
        assert_eq!((writer.deleted(), last), (4, Some(12)));
        let left = [
            "0000000012.flv",
            "0000000012.json",
            "broadcast.json",
            "last.json",
            "lock",
        ];
        assert_eq!(names(&root.join("on")), left);
    }
}
