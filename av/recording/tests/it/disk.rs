//! The thread of the disk under a film.

use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind};
use std::path::Path;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use recording_file::{Begun, Busy, Error, Film, Folder, Later, Target, Writing};
use tempfile::tempdir;

use crate::streams::{aac, look, probe, time, times, Aac, H264, RATE};

const LIMIT: Duration = Duration::from_secs(20);

/// A disk that stands still for as long as a test holds its gate, and that is broken when the gate
/// says so.
struct Standing {
    on: Begun,
    gate: Arc<Mutex<bool>>,
}

impl Standing {
    fn pass(&self) -> io::Result<()> {
        match *self.gate.lock().unwrap() {
            true => Err(io::Error::new(
                ErrorKind::NotConnected,
                "the disk is broken",
            )),
            false => Ok(()),
        }
    }
}

impl Target for Standing {
    fn put(&self, bytes: &[u8], at: u64) -> io::Result<()> {
        self.pass()?;
        self.on.put(bytes, at)
    }

    fn make_sure(&self) -> io::Result<()> {
        self.pass()?;
        self.on.make_sure()
    }
}

/// A film with AAC on a disk that has a gate.
fn film(path: &Path, gate: &Arc<Mutex<bool>>, busy: &Arc<Busy>) -> (Film, Writing) {
    let on = Box::new(File::create(path).unwrap());
    let gate = Arc::clone(gate);
    let target = Box::new(Standing { on, gate });
    let (later, writing) = Later::new(target, Arc::clone(busy)).unwrap();
    let film = Film::begin(later, &H264.head(Aac::sound()), H264.unit(0).0);
    (film.unwrap(), writing)
}

/// Puts in a second of pictures and sound.
fn second(film: &mut Film, second: usize) -> Result<(), Error> {
    for n in second * RATE..(second + 1) * RATE {
        let (data, is_key) = H264.unit(n);
        film.picture(time(n), is_key, data)?;
        film.sound(time(n), aac().packets[n % 100].clone())?;
    }
    Ok(())
}

#[test]
fn a_folder_a_disk_and_a_film_make_a_file() {
    let dir = tempdir().unwrap();
    let folder = Folder::new(dir.path());
    let (file, name) = folder.begin(0, " cam2.mkv").unwrap();
    let (later, writing) = Later::new(file, Arc::default()).unwrap();
    let mut film = Film::begin(later, &H264.head(Aac::sound()), H264.unit(0).0).unwrap();
    second(&mut film, 0).unwrap();
    film.end().unwrap();
    writing.end().unwrap();
    let is = probe(&dir.path().join(name));
    assert_eq!(times(&is, 0).len(), RATE);
    assert_eq!(times(&is, 1).len(), RATE);
}

/// What a power failure would leave: all but the last second of a file that nobody ended, also of a
/// picture that stands and takes next to nothing.
#[test]
fn a_file_that_is_still_written_plays() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("film.mkv");
    let (mut film, writing) = film(&path, &Arc::default(), &Arc::default());
    for n in 0..5 * RATE {
        let (data, is_key) = H264.unit(n);
        let data = if is_key { data } else { &data[..20] };
        film.picture(time(n), is_key, data).unwrap();
    }
    let until = Instant::now() + LIMIT;
    loop {
        let has_begun = path.metadata().unwrap().len() > 1000;
        let there = if has_begun {
            times(&look(&path).0, 0).len()
        } else {
            0
        };
        if there >= 4 * RATE {
            break;
        }
        assert!(Instant::now() < until, "only {there} pictures are there");
        thread::sleep(Duration::from_millis(50));
    }
    film.end().unwrap();
    writing.end().unwrap();
}

#[test]
fn a_disk_that_stands_for_seconds_stops_nobody() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("film.mkv");
    let (gate, busy) = (Arc::default(), Arc::default());
    let stands = Mutex::lock(&gate).unwrap();
    let (mut film, writing) = film(&path, &gate, &busy);
    let (done, is_done) = channel();
    let thread = thread::spawn(move || {
        // Three seconds of a camera, which has 100 Mb/s.
        let mut data = vec![0xaa; 100_000_000 / 8 / RATE];
        data[..5].copy_from_slice(&[0, 0, 0, 1, 0x41]);
        for n in 0..3 * RATE {
            film.picture(time(n), n % RATE == 0, &data).unwrap();
        }
        done.send(()).unwrap();
        film.end().unwrap();
    });
    let waited = is_done.recv_timeout(LIMIT);
    let until = Instant::now() + LIMIT;
    while !busy.is_for(Duration::from_millis(1)) {
        assert!(Instant::now() < until, "it does not tell that it stands");
        thread::sleep(Duration::from_millis(1));
    }
    drop(stands);
    waited.expect("it waits for the disk");
    thread.join().unwrap();
    writing.end().unwrap();
    assert!(!busy.is_for(Duration::ZERO));
    let (is, _) = look(&path);
    assert_eq!(times(&is, 0).len(), 3 * RATE);
}

/// Puts in pictures until the film, which has so many seconds, says why it does not go on. It says so
/// for each one after that, too.
fn failure(mut film: Film, seconds: usize) -> io::Error {
    let until = Instant::now() + LIMIT;
    for n in seconds.. {
        match second(&mut film, n) {
            Ok(()) => assert!(Instant::now() < until, "it is never told"),
            Err(Error::Disk(why)) => {
                for n in (n + 1) * RATE..(n + 2) * RATE {
                    let again = film.picture(time(n), false, H264.unit(1).0);
                    assert_eq!(again.unwrap_err().to_string(), format!("the disk: {why}"));
                }
                return why;
            }
            Err(other) => panic!("{other}"),
        }
    }
    unreachable!()
}

#[test]
fn a_full_disk_is_told_as_such() {
    // Every write to it says that the disk is full.
    let full = OpenOptions::new().write(true).open("/dev/full").unwrap();
    let (later, writing) = Later::new(Box::new(full), Arc::default()).unwrap();
    let film = Film::begin(later, &H264.head(Aac::sound()), H264.unit(0).0);
    let why = failure(film.unwrap(), 0);
    assert_eq!(why.kind(), ErrorKind::StorageFull);
    assert!(why.to_string().contains("No space left"), "{why}");
    assert_eq!(writing.end().unwrap_err().kind(), ErrorKind::StorageFull);
}

#[test]
fn a_disk_that_breaks_leaves_what_it_has() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("film.mkv");
    let gate = Arc::default();
    let (mut film, writing) = film(&path, &gate, &Arc::default());
    for n in 0..5 {
        second(&mut film, n).unwrap();
    }
    let until = Instant::now() + LIMIT;
    while path.metadata().unwrap().len() < 10_000 {
        assert!(Instant::now() < until, "nothing is written");
        thread::sleep(Duration::from_millis(10));
    }
    *Mutex::lock(&gate).unwrap() = true;
    let why = failure(film, 5);
    assert_eq!(why.kind(), ErrorKind::NotConnected);
    assert_eq!(why.to_string(), "the disk is broken");
    assert_eq!(writing.end().unwrap_err().kind(), ErrorKind::NotConnected);
    assert!(!times(&look(&path).0, 0).is_empty());
}
