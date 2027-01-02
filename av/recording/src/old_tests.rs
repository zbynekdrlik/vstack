use std::cell::{Cell, RefCell};
use std::fs::{File, Permissions};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::process::Command;

use jiff::tz::TimeZone;
use signal_hook::low_level::raise;
use tempfile::tempdir;

use super::*;

const GB: u64 = 1_000_000_000;

/// As vswitcher has them: the program with its lists, and the cameras, which go first.
fn strih() -> Kinds {
    Box::new(|ending| match ending {
        ".mkv" => Some(Kind {
            rank: 1,
            beside: &[" cuts.json", " cuts.xml"],
        }),
        " cam3.mkv" | " cam5.mkv" | " cam12.mkv" => Some(Kind::default()),
        _ => None,
    })
}

/// As streamer has them: its own, and those that OBS wrote into the same folder.
fn streams() -> Kinds {
    Box::new(|ending| matches!(ending, ".mkv" | ".mp4").then(Kind::default))
}

fn plan(files: &[Found], now: &ZonedDateTime) -> Vec<Old> {
    super::plan(files, &strih(), now)
}

fn at(time: &str) -> ZonedDateTime {
    format!("{time}+01:00[Europe/Bratislava]").parse().unwrap()
}

/// A file by its name, which took so many minutes and has so many MB.
fn found(name: &str, minutes: i64, mb: u64) -> Found {
    let bratislava = TimeZone::get("Europe/Bratislava").unwrap();
    found_in(&bratislava, name, minutes, mb)
}

fn found_in(zone: &TimeZone, name: &str, minutes: i64, mb: u64) -> Found {
    let start = DateTime::strptime(NAMED, &name[..19]).unwrap();
    let start = start.to_zoned_datetime(zone.clone()).unwrap().timestamp();
    Found {
        name: name.into(),
        inode: 0,
        bytes: mb * 1_000_000,
        written: start
            .saturating_add(SignedDuration::from_mins(minutes))
            .unwrap(),
        names: 1,
    }
}

fn names(old: &[Old]) -> Vec<&str> {
    old.iter().map(|it| it.file.name.as_str()).collect()
}

/// A folder of vswitcher, in no order, as a folder gives it.
fn service() -> Vec<Found> {
    vec![
        found("2026-12-24 13-48-10.mkv", 217, 8_160),
        found("2026-12-24 08-54-38.mkv", 250, 9_370),
        found("2026-12-17 19-00-02.mkv", 96, 14_490),
        found("2026-12-20 10-00-00.mkv", 118, 17_770),
        found("2026-12-20 10-00-00 cam5.mkv", 118, 17_770),
        found("2026-12-23 22-59-17.mkv", 16, 610),
        found("2026-12-27 10-00-00.mkv", 159, 26_600),
        found("2026-12-27 10-00-00 cam5.mkv", 159, 26_790),
        found("2026-12-27 11-58-54 cam3.mkv", 41, 6_850),
    ]
}

#[test]
fn the_oldest_day_goes_first_and_of_a_day_the_cameras() {
    let mut files = service();
    for list in [
        "2026-12-20 10-00-00 cuts.json",
        "2026-12-20 10-00-00 cuts.xml",
    ] {
        files.push(found(list, 118, 1));
    }
    let old = plan(&files, &at("2026-12-28T20:10:00"));
    let is = [
        "2026-12-17 19-00-02.mkv",
        "2026-12-20 10-00-00 cam5.mkv",
        "2026-12-20 10-00-00.mkv",
        "2026-12-23 22-59-17.mkv",
        "2026-12-24 08-54-38.mkv",
        "2026-12-24 13-48-10.mkv",
        "2026-12-27 10-00-00 cam5.mkv",
        "2026-12-27 11-58-54 cam3.mkv",
        "2026-12-27 10-00-00.mkv",
    ];
    assert_eq!(names(&old), is);
    let beside: Vec<_> = old.iter().map(|it| it.beside.len()).collect();
    assert_eq!(
        beside,
        [0, 0, 2, 0, 0, 0, 0, 0, 0],
        "they go with the program"
    );
    assert_eq!(old[2].beside[0].name, "2026-12-20 10-00-00 cuts.json");
    assert_eq!(old[1].file.bytes, 17_770_000_000);
}

/// After it a file may go, also while the next one of the same day is written.
#[test]
fn what_was_written_within_the_last_hour_stays() {
    let files = [
        found("2026-12-31 08-00-00.mkv", 420, 70_000),
        found("2026-12-31 15-00-00.mkv", 120, 20_000),
    ];
    let count = |now| plan(&files, &at(now)).len();
    assert_eq!(count("2026-12-31T15:59:59"), 0);
    assert_eq!(count("2026-12-31T16:00:00"), 1);
    assert_eq!(count("2026-12-31T17:59:59"), 1);
    assert_eq!(count("2026-12-31T18:00:00"), 2);
}

#[test]
fn only_what_is_surely_an_old_recording_goes() {
    let now = at("2026-12-28T20:10:00");
    let mut files = vec![found("2026-12-17 19-00-02.mkv", 96, 14_490)];
    let old = "2026-12-01 10-00-00";
    for name in [
        " shorts.mkv",
        " cam5 rez.mkv",
        " cam.mkv",
        " cam123.mkv",
        " camera.mkv",
        "cam5.mkv",
        ".mp4",
        ".mkv.part",
        " cuts.json",
    ] {
        files.push(found(&format!("{old}{name}"), 10, 100));
    }
    for name in [
        "2026-13-01 10-00-00.mkv",
        // Forms that `jiff` reads, too, and that no recording has.
        "2026-12- 1 10-00-00.mkv",
        "2026-12-01\t10-00-00.mkv",
        "2026-12-01\n10-00-00.mkv",
        "+026-12-01 10-00-00.mkv",
        " 026-12-01 10-00-00.mkv",
        "2026-12-01 10-00-60.mkv",
        "svadba.mkv",
        "ľúbostné piesne 2026.mkv",
    ] {
        files.push(Found {
            name: name.into(),
            ..found("2026-12-01 10-00-00.mkv", 10, 100)
        });
    }
    // The end is before the beginning, too long after it or still to come, or there is a second name.
    files.push(found("2026-12-02 10-00-00.mkv", -1, 100));
    files.push(found("2026-12-02 11-00-00.mkv", 24 * 60 + 1, 100));
    files.push(Found {
        names: 2,
        ..found("2026-12-02 12-00-00.mkv", 10, 100)
    });
    assert_eq!(names(&plan(&files, &now)), ["2026-12-17 19-00-02.mkv"]);
    files.push(found("2026-12-02 13-00-00 cam12.mkv", 24 * 60, 100));
    assert_eq!(plan(&files, &now).len(), 2);
    // A clock that is years behind makes everything look as if it were still to come.
    assert_eq!(plan(&files, &at("2020-01-01T00:00:00")), []);
}

/// streamer records into a folder with much else in it, where OBS did so before.
#[test]
fn recordings_of_one_rank_go_by_their_time() {
    let mut files = vec![
        found("2026-12-24 17-00-00.mkv", 90, 8_000),
        found("2026-12-24 08-55-00.mp4", 90, 8_000),
        found("2026-12-20 10-00-00.mkv", 90, 8_000),
    ];
    for other in [" cam5.mkv", " cuts.json", ".mov", ".mp4.part", "0.mkv", ""] {
        files.push(found(&format!("2026-12-01 10-00-00{other}"), 90, 8_000));
    }
    let old = super::plan(&files, &streams(), &at("2026-12-28T20:10:00"));
    let is = [
        "2026-12-20 10-00-00.mkv",
        "2026-12-24 08-55-00.mp4",
        "2026-12-24 17-00-00.mkv",
    ];
    assert_eq!(names(&old), is);
    assert!(old.iter().all(|it| it.beside.is_empty()));
}

/// A disk that is full of recordings.
struct Rack {
    files: RefCell<Vec<Found>>,
    left: Cell<u64>,
    /// Whether a deleted file gives its room.
    gives: Cell<bool>,
    /// Somebody has it open.
    open: &'static str,
    /// It cannot be deleted.
    stuck: &'static str,
    /// Somebody else has deleted it since it was found.
    lost: &'static str,
    /// So many bytes more come after so many looks at what is free.
    late: Cell<(u32, u64)>,
    /// Nothing is deleted as long as a test holds it.
    gate: Arc<Mutex<()>>,
    /// Nobody can read what is there.
    is_broken: Cell<bool>,
}

impl Rack {
    fn new(files: Vec<Found>, left: u64) -> Self {
        Self {
            files: RefCell::new(files),
            left: Cell::new(left),
            gives: Cell::new(true),
            open: "",
            stuck: "",
            lost: "",
            late: Cell::new((0, 0)),
            gate: Arc::default(),
            is_broken: Cell::new(false),
        }
    }

    fn has(&self, name: &str) -> bool {
        self.files.borrow().iter().any(|it| it.name == name)
    }
}

impl Shelf for Rack {
    fn left(&self) -> io::Result<u64> {
        let (looks, bytes) = self.late.get();
        match looks {
            0 => self.left.set(self.left.get() + self.late.take().1),
            _ => self.late.set((looks - 1, bytes)),
        }
        Ok(self.left.get())
    }

    fn files(&self) -> io::Result<Vec<Found>> {
        match self.is_broken.get() {
            true => Err(io::Error::other("it is broken")),
            false => Ok(self.files.borrow().clone()),
        }
    }

    fn delete(&self, Found { name, .. }: &Found) -> io::Result<bool> {
        drop(held(&self.gate));
        if name == self.lost {
            return Err(ErrorKind::NotFound.into());
        }
        if name == self.stuck {
            return Err(io::Error::other("it is stuck"));
        }
        if name == self.open {
            return Ok(false);
        }
        let mut files = self.files.borrow_mut();
        let at = files.iter().position(|it| it.name == *name).unwrap();
        let bytes = files.remove(at).bytes;
        if self.gives.get() {
            self.left.set(self.left.get() + bytes);
        }
        Ok(true)
    }
}

/// A file of 10 GB for every day of a week, and three of 14 GB after them.
fn week() -> Vec<Found> {
    let mut files: Vec<_> = (1..=7)
        .map(|day| found(&format!("2026-12-0{day} 10-00-00.mkv"), 30, 10_000))
        .collect();
    for start in ["20 10", "24 17", "27 10"] {
        files.push(found(&format!("2026-12-{start}-00-00.mkv"), 90, 14_000));
    }
    files
}

fn work(shelf: Rack) -> Work<Rack> {
    Work::new(shelf, 60 * GB, strih(), Duration::ZERO)
}

fn shared() -> Shared {
    Shared::new(Word::new(Told::default(), Duration::ZERO))
}

fn look(work: &mut Work<Rack>, now: &ZonedDateTime) -> Told {
    work.look(&shared(), now).unwrap()
}

fn told(left: u64, may_go: u64, stays: bool) -> Told {
    Told {
        left: left * GB,
        may_go: may_go * GB,
        stays,
    }
}

#[test]
fn no_more_goes_than_is_needed() {
    let now = at("2026-12-28T20:10:00");
    let mut work = work(Rack::new(week(), 60 * GB));
    let count = |work: &Work<Rack>| work.shelf.files.borrow().len();
    assert_eq!(look(&mut work, &now), told(60, 112, false));
    assert_eq!(count(&work), 10);
    work.shelf.left.set(60 * GB - 1);
    assert_eq!(look(&mut work, &now).may_go, 102 * GB);
    assert_eq!(count(&work), 9);
    assert!(!work.shelf.has("2026-12-01 10-00-00.mkv"));
    work.shelf.left.set(35 * GB);
    assert_eq!(look(&mut work, &now), told(65, 72, false));
    // Down to the newest, when there is no other way.
    work.shelf.left.set(10 * GB);
    assert_eq!(look(&mut work, &now), told(68, 14, false));
    assert!(work.shelf.has("2026-12-27 10-00-00.mkv"));
    // That nothing is left is no trouble with deleting.
    work.shelf.left.set(0);
    assert_eq!(look(&mut work, &now), told(14, 0, false));
    assert_eq!(count(&work), 0);
}

#[test]
fn when_nothing_gets_free_nothing_more_is_deleted() {
    let now = at("2026-12-28T20:10:00");
    let mut work = work(Rack::new(week(), 30 * GB));
    work.shelf.gives.set(false);
    assert_eq!(look(&mut work, &now), told(30, 0, true));
    let count = |work: &Work<Rack>| work.shelf.files.borrow().len();
    assert_eq!(count(&work), 9, "one is gone and no other");
    // The recordings take more meanwhile.
    work.shelf.left.set(20 * GB);
    assert_eq!(look(&mut work, &now), told(20, 0, true));
    work.shelf.left.set(25 * GB - 1);
    assert!(look(&mut work, &now).stays);
    assert_eq!(count(&work), 9);
    // Half of it is there, and it goes on.
    work.shelf.gives.set(true);
    work.shelf.left.set(25 * GB);
    assert_eq!(look(&mut work, &now), told(65, 62, false));
    assert_eq!(count(&work), 5);
}

#[test]
fn there_is_no_trouble_when_others_made_room() {
    let now = at("2026-12-28T20:10:00");
    let mut work = work(Rack::new(week(), 59 * GB));
    work.shelf.gives.set(false);
    assert_eq!(look(&mut work, &now), told(59, 0, true));
    // What was deleted would have given more. Nobody knows whether another one would give anything.
    work.shelf.left.set(60 * GB);
    assert_eq!(look(&mut work, &now), told(60, 0, false));
}

#[test]
fn a_disk_may_take_a_moment_to_give_the_room() {
    let now = at("2026-12-28T20:10:00");
    // No more files than it takes: a fault here waits for the room of each.
    let mut files = week();
    files.truncate(2);
    let rack = Rack::new(files, 55 * GB);
    rack.gives.set(false);
    // The first look is before it is deleted.
    rack.late.set((3, 10 * GB));
    let mut work = Work::new(rack, 60 * GB, strih(), Duration::from_secs(20));
    assert_eq!(look(&mut work, &now), told(65, 10, false));
    assert_eq!(work.shelf.files.borrow().len(), 1);
}

/// Of one small file nobody can tell whether it gave its room, but of many.
#[test]
fn many_small_files_have_to_give_their_room_too() {
    let now = at("2026-12-28T20:10:00");
    let small = |minute| found(&format!("2026-12-01 10-{minute}-00.mkv"), 1, 250);
    let mut files = week();
    files.extend((10..30).map(small));
    let mut work = work(Rack::new(files, 30 * GB));
    // They come before the file of 10 GB of that day.
    work.shelf
        .files
        .borrow_mut()
        .retain(|it| it.name != "2026-12-01 10-00-00.mkv");
    work.shelf.gives.set(false);
    assert!(look(&mut work, &now).stays);
    assert_eq!(work.shelf.files.borrow().len(), 9 + 20 - 4);
}

#[test]
fn a_file_that_somebody_uses_stays_and_the_next_one_goes() {
    let now = at("2026-12-28T20:10:00");
    let (first, second) = ("2026-12-01 10-00-00.mkv", "2026-12-02 10-00-00.mkv");
    let mut used = work(Rack {
        open: first,
        ..Rack::new(week(), 55 * GB)
    });
    assert_eq!(look(&mut used, &now), told(65, 92, false));
    assert!(used.shelf.has(first) && !used.shelf.has(second));
    used.shelf.left.set(0);
    assert_eq!(look(&mut used, &now), told(64, 28, false));
    used.shelf.left.set(0);
    assert_eq!(look(&mut used, &now), told(28, 0, false));
    // Now it is the only one that could go.
    used.shelf.left.set(0);
    assert_eq!(look(&mut used, &now), told(0, 0, false));

    let stuck = |left: u64| {
        let mut work = work(Rack {
            stuck: first,
            ..Rack::new(week(), left * GB)
        });
        look(&mut work, &now)
    };
    assert_eq!(stuck(55), told(65, 92, false), "the others are enough");
    assert_eq!(stuck(50), told(60, 92, false), "and here just so");
    let mut only = Rack {
        stuck: first,
        ..Rack::new(week(), 0)
    };
    only.files
        .get_mut()
        .retain(|it| it.name.as_str() < "2026-12-03" || it.name.as_str() > "2026-12-24");
    assert_eq!(look(&mut work(only), &now), told(38, 0, true));
}

#[test]
fn a_look_that_fails_says_nothing() {
    let dir = tempdir().unwrap();
    let away = Folder::new(dir.path().join("disk"));
    let mut work = Work::new(away, 60 * GB, strih(), Duration::ZERO);
    assert_eq!(work.look(&shared(), &ZonedDateTime::now()), None);
    assert_eq!(Told::default().room(7), 7);
}

#[test]
fn after_a_look_that_fails_the_last_word_holds_and_no_longer_than_before() {
    let now = at("2026-12-28T20:10:00");
    let mut work = work(Rack::new(week(), 60 * GB));
    let shared = shared();
    work.tell(&shared, &now);
    let says = || {
        let word = held(&shared.word);
        (word.told, word.until)
    };
    let before = says();
    assert_eq!(before.0, told(60, 112, false));
    assert!(held(&shared.word).holds());
    work.shelf.is_broken.set(true);
    work.tell(&shared, &now);
    assert_eq!(says(), before);
    work.shelf.is_broken.set(false);
    work.tell(&shared, &now);
    assert!(says().1 > before.1);
}

/// The folder cannot be read for good, or the disk hangs.
#[test]
fn nobody_counts_for_ever_on_what_may_go() {
    let says = |holds| {
        let word = Word::new(told(60, 155, false), holds);
        let cleaner = Cleaner {
            shared: Arc::new(Shared::new(word)),
            _ends: channel().0,
        };
        cleaner.told()
    };
    assert_eq!(says(HOLDS), told(60, 155, false));
    let nothing = Told {
        stays: true,
        ..Told::default()
    };
    assert_eq!(says(Duration::ZERO), nothing);
}

/// The lists beside a recording are written anew all the time, each under another name first.
#[test]
fn a_file_that_is_gone_already_is_passed_over() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("2026-12-20 10-00-00 cuts.new"), "").unwrap();
    let entry = fs::read_dir(dir.path()).unwrap().next().unwrap().unwrap();
    assert!(Found::of(&entry).unwrap().is_some());
    // Without the right to look into the folder nobody can say what is there.
    let may = |mode| fs::set_permissions(dir.path(), Permissions::from_mode(mode)).unwrap();
    may(0o600);
    let (one, all) = (Found::of(&entry), Folder::new(dir.path()).files());
    may(0o700);
    for why in [one.unwrap_err(), all.unwrap_err()] {
        assert_eq!(why.kind(), ErrorKind::PermissionDenied);
    }
    fs::remove_file(entry.path()).unwrap();
    assert!(Found::of(&entry).unwrap().is_none());
}

/// In a home folder anything may lie beside the recordings, also what does not let itself be asked.
#[test]
fn nothing_is_asked_of_what_has_another_name() {
    let dir = tempdir().unwrap();
    for name in ["disk", "2026-12-20 svadba.mkv"] {
        fs::write(dir.path().join(name), "").unwrap();
    }
    let may = |mode| fs::set_permissions(dir.path(), Permissions::from_mode(mode)).unwrap();
    may(0o600);
    let files = Folder::new(dir.path()).files();
    may(0o700);
    assert_eq!(files.unwrap(), []);
}

/// The recorder reads the two a moment after each other.
#[test]
fn a_file_that_goes_does_not_count_twice() {
    let told = told(50, 100, false);
    assert_eq!(told.room(50 * GB), 150 * GB);
    // It is gone, and nobody said so yet.
    assert_eq!(told.room(77 * GB), 150 * GB);
    assert_eq!(told.room(49 * GB), 149 * GB, "the recordings go on");
}

/// The only file that is found in a folder.
fn only(folder: &Folder) -> Found {
    let files = folder.files().unwrap();
    let [file] = &files[..] else {
        panic!("{files:?}");
    };
    file.clone()
}

#[test]
fn a_file_that_is_open_somewhere_cannot_be_deleted() {
    let dir = tempdir().unwrap();
    let folder = Folder::new(dir.path());
    let path = dir.path().join("2026-12-01 10-00-00.mkv");
    fs::write(&path, "12345").unwrap();
    fs::create_dir(dir.path().join("2026-12-01 10-00-00")).unwrap();
    let file = only(&folder);
    assert_eq!(
        (file.name.as_str(), file.bytes, file.names),
        ("2026-12-01 10-00-00.mkv", 5, 1)
    );
    let age = Timestamp::now().duration_since(file.written);
    assert!(age.abs() < SignedDuration::from_mins(1), "{age}");

    for open in [
        File::open(&path),
        OpenOptions::new().write(true).open(&path),
    ] {
        assert!(!folder.delete(&file).unwrap());
        assert!(path.exists());
        drop(open.unwrap());
    }
    assert!(folder.delete(&file).unwrap());
    assert!(!path.exists());
    assert!(Shelf::left(&folder).unwrap() > 1);
    // Of what is no file it cannot be known.
    assert!(is_alone(&File::open("/dev/null").unwrap()).is_err());
    let gone = folder.delete(&file).unwrap_err();
    assert_eq!(gone.kind(), io::ErrorKind::NotFound);
}

/// Another `Cleaner`, or a server that lends the folder to other computers.
#[test]
fn a_file_that_somebody_else_has_a_lease_on_is_in_use() {
    let dir = tempdir().unwrap();
    let folder = Folder::new(dir.path());
    let path = dir.path().join("2026-12-01 10-00-00.mkv");
    fs::write(&path, "12345").unwrap();
    let file = only(&folder);
    take_the_signal().unwrap();
    let other = File::open(&path).unwrap();
    assert!(is_alone(&other).unwrap());
    assert!(!folder.delete(&file).unwrap());
    drop(other);
    assert!(folder.delete(&file).unwrap());
}

/// Minutes may pass between the look at the folder and the moment when it is a file's turn.
#[test]
fn a_file_that_has_changed_since_it_was_found_stays() {
    let dir = tempdir().unwrap();
    let folder = Folder::new(dir.path());
    let path = dir.path().join("2026-12-01 10-00-00.mkv");
    let other = dir.path().join("another");
    let changes: [&dyn Fn(); 6] = [
        &|| fs::write(&path, "1234567").unwrap(),
        // As long as before, only newer.
        &|| {
            let file = OpenOptions::new().write(true).open(&path).unwrap();
            file.set_modified(std::time::SystemTime::now()).unwrap();
        },
        &|| fs::hard_link(&path, &other).unwrap(),
        // Another one with the same length and time.
        &|| {
            let written = fs::metadata(&path).unwrap().modified().unwrap();
            fs::write(&other, "12345").unwrap();
            File::open(&other).unwrap().set_modified(written).unwrap();
            fs::rename(&other, &path).unwrap();
        },
        &|| {
            fs::rename(&path, &other).unwrap();
            symlink(&other, &path).unwrap();
        },
        &|| {
            fs::remove_file(&path).unwrap();
            let made = Command::new("mkfifo").arg(&path).status().unwrap();
            assert!(made.success());
        },
    ];
    for (n, change) in changes.iter().enumerate() {
        fs::write(&path, "12345").unwrap();
        let hour = std::time::SystemTime::now() - Duration::from_secs(3600);
        File::open(&path).unwrap().set_modified(hour).unwrap();
        let file = only(&folder);
        change();
        let is_gone = folder.delete(&file).unwrap_or(false);
        assert!(!is_gone, "change {n}");
        fs::symlink_metadata(&path).unwrap();
        fs::remove_file(&path).unwrap();
        fs::remove_file(&other).ok();
    }
}

#[test]
fn it_works_on_a_thread_of_its_own_until_it_is_dropped() {
    // The names have the time of the computer that runs this.
    let mut files = week();
    for file in &mut files {
        let took = file.written.duration_since(found(&file.name, 0, 0).written);
        let zone = TimeZone::system();
        *file = found_in(&zone, &file.name, took.as_mins(), file.bytes / 1_000_000);
    }
    let rack = Rack::new(files, 50 * GB);
    let gate = Arc::clone(&rack.gate);
    let holds = held(&gate);
    let cleaner = Cleaner::start_on(rack, 60 * GB, strih()).unwrap();
    assert_eq!(cleaner.told(), told(50, 112, false), "from the beginning");
    // This comes when somebody opens a file that is just being deleted, and it would end the whole process.
    raise(SIGIO).unwrap();
    drop(holds);
    let end = Instant::now() + Duration::from_secs(20);
    while cleaner.told() != told(60, 102, false) {
        assert!(Instant::now() < end, "it deletes nothing");
        thread::sleep(Duration::from_millis(5));
    }
    let [Deleted { name, bytes, at_ns }] = &cleaner.deleted()[..] else {
        panic!("{:?}", cleaner.deleted());
    };
    assert_eq!((&name[..], *bytes), ("2026-12-01 10-00-00.mkv", 10 * GB));
    let age = Timestamp::now().as_nanosecond() - i128::from(*at_ns);
    assert!((0..60 * i128::from(GB)).contains(&age), "{age}");
    let shared = Arc::downgrade(&cleaner.shared);
    drop(cleaner);
    while shared.strong_count() > 0 {
        assert!(Instant::now() < end, "the thread goes on");
        thread::sleep(Duration::from_millis(5));
    }
}

/// Its thread may be in the middle of a look at that moment.
#[test]
fn after_it_is_dropped_nothing_else_goes() {
    let rack = Rack::new(week(), 0);
    let gate = Arc::clone(&rack.gate);
    let holds = held(&gate);
    let cleaner = Cleaner::start_on(rack, u64::MAX, strih()).unwrap();
    let shared = Arc::clone(&cleaner.shared);
    // Long enough for the thread to stand at the first file.
    thread::sleep(Duration::from_millis(200));
    drop(cleaner);
    drop(holds);
    let end = Instant::now() + Duration::from_secs(20);
    while Arc::strong_count(&shared) > 1 {
        assert!(Instant::now() < end, "the thread goes on");
        thread::sleep(Duration::from_millis(5));
    }
    assert!(held(&shared.deleted).len() <= 1);
}

#[test]
fn what_others_made_room_for_stays() {
    let now = at("2026-12-28T20:10:00");
    let first = "2026-12-01 10-00-00.mkv";
    let count = |work: &Work<Rack>| work.shelf.files.borrow().len();
    for (open, lost) in [(first, ""), ("", first)] {
        let rack = Rack {
            open,
            lost,
            ..Rack::new(week(), 55 * GB)
        };
        // After the first look and before the one that follows the file that stays.
        rack.late.set((1, 10 * GB));
        let mut work = work(rack);
        assert_eq!(look(&mut work, &now), told(65, 102, false));
        assert_eq!(count(&work), 10);
    }
}

#[test]
fn a_file_that_somebody_else_deleted_is_no_trouble() {
    let now = at("2026-12-28T20:10:00");
    let lost = "2026-12-01 10-00-00.mkv";
    let mut files = week();
    files.truncate(1);
    let mut work = work(Rack {
        lost,
        ..Rack::new(files, 0)
    });
    assert_eq!(look(&mut work, &now), told(0, 0, false));
    assert_eq!(work.trouble.0, "");
}

/// Somebody names as a companion what is a recording itself.
#[test]
fn a_recording_does_not_go_as_a_companion() {
    let kinds: Kinds = Box::new(|ending| match ending {
        ".mp4" => Some(Kind {
            rank: 0,
            beside: &[".mkv", ".json"],
        }),
        ".mkv" => Some(Kind::default()),
        _ => None,
    });
    let files = [".json", ".mkv", ".mp4"]
        .map(|ending| found(&format!("2026-12-20 10-00-00{ending}"), 30, 100));
    let old = super::plan(&files, &kinds, &at("2026-12-28T20:10:00"));
    let beside: Vec<_> = old.iter().map(|it| it.beside.clone()).collect();
    assert_eq!(beside, [vec![], vec![files[0].clone()]]);
}

#[test]
fn it_tells_what_it_has_deleted() {
    let now = at("2026-12-28T20:10:00");
    let mut work = work(Rack {
        open: "2026-12-02 10-00-00.mkv",
        ..Rack::new(week(), 45 * GB)
    });
    let shared = shared();
    work.look(&shared, &now).unwrap();
    let deleted = held(&shared.deleted);
    // A look may take minutes: it is not when that began.
    let since = Timestamp::now().as_nanosecond() as i64 - deleted[0].at_ns;
    assert!((0..60_000_000_000).contains(&since), "{since}");
    let gone: Vec<_> = deleted.iter().map(|it| (&it.name[..], it.bytes)).collect();
    let is = ["2026-12-01 10-00-00.mkv", "2026-12-03 10-00-00.mkv"];
    assert_eq!(gone, is.map(|name| (name, 10 * GB)));
}

#[test]
fn what_lies_beside_a_recording_goes_with_it() {
    let now = at("2026-12-28T20:10:00");
    let mut files = week();
    for name in [
        "2026-12-01 10-00-00 cuts.xml",
        "2026-12-02 10-00-00 cuts.xml",
    ] {
        files.push(found(name, 30, 0));
    }
    let mut work = work(Rack::new(files, 55 * GB));
    look(&mut work, &now);
    assert!(!work.shelf.has("2026-12-01 10-00-00 cuts.xml"));
    assert!(work.shelf.has("2026-12-02 10-00-00 cuts.xml"));
}

/// The way an application takes, on a real disk, which is never as empty as this asks for.
#[test]
fn a_real_folder_loses_the_recordings_and_nothing_else() {
    let dir = tempdir().unwrap();
    let start = ZonedDateTime::now().saturating_sub(SignedDuration::from_hours(3));
    let time = start.strftime(NAMED).to_string();
    for (ending, hours) in [(".mkv", 1), (".mp4", 2), (" cut.mkv", 2), (".new.mkv", 2)] {
        let file = File::create(dir.path().join(format!("{time}{ending}"))).unwrap();
        let written = start.saturating_add(SignedDuration::from_hours(hours));
        file.set_modified(written.timestamp().try_into().unwrap())
            .unwrap();
    }
    let in_hand = File::open(dir.path().join(format!("{time}.mp4"))).unwrap();
    let cleaner = Cleaner::start(Folder::new(dir.path()), u64::MAX, streams()).unwrap();
    let left = || {
        let files = fs::read_dir(dir.path()).unwrap();
        let mut names: Vec<_> = files
            .map(|it| it.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    let end = Instant::now() + Duration::from_secs(20);
    while cleaner.deleted().is_empty() {
        assert!(Instant::now() < end, "it deletes nothing");
        thread::sleep(Duration::from_millis(5));
    }
    let stay = [" cut.mkv", ".mp4", ".new.mkv"].map(|it| format!("{time}{it}"));
    assert_eq!(left(), stay);
    drop(in_hand);
}

#[test]
fn the_same_trouble_is_said_once() {
    let mut said = Said::default();
    let new = ["", "away", "away", "full", "away", "", ""].map(|it| said.is_new(it));
    assert_eq!(new, [false, true, false, true, true, true, false]);
}
