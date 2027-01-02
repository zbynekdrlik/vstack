//! A writer that is gone in the middle, and the next one.

use std::env;
use std::fs;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use broadcast_pieces::{end_abandoned, End, Error, Reader, Setup, Writer};
use tempfile::tempdir;

use crate::made_up;
use crate::{give_all, last, numbers, only, open, pieces, setup, FIRST, NAME};

#[test]
fn the_next_writer_goes_on() {
    let dir = tempdir().unwrap();
    let mut writer = open(dir.path());
    give_all(&mut writer, &made_up::pieces(0..3));
    drop(writer);
    assert_eq!(numbers(dir.path()), [0, 1]);
    let folder = dir.path().join(NAME);
    // Both of the steps before it would have been a piece.
    for (number, ending) in [(2, "flv"), (3, "flv"), (3, "json.part")] {
        let name = format!("{:010}.{ending}", FIRST + number);
        fs::write(folder.join(name), "half").unwrap();
    }
    fs::write(folder.join("2.flv"), "of somebody else").unwrap();
    assert_eq!(numbers(dir.path()), [0, 1]);

    // It may be a newer one.
    let newer = Setup {
        version: "1.3.1",
        ..setup(dir.path())
    };
    let mut writer = Writer::open(&newer).unwrap();
    assert_eq!(
        (writer.first(), last(&writer)),
        (Some(FIRST), Some(FIRST + 1))
    );
    let left: Vec<_> = fs::read_dir(&folder)
        .unwrap()
        .map(|it| it.unwrap().file_name())
        .collect();
    assert_eq!(left.len(), 2 * 2 + 1 + 3, "{left:?}");
    assert_eq!(writer.next_number(4000), Some(FIRST + 3));
    // Both of its times are known, so that the next one can be counted from them.
    assert_eq!(writer.last(), Some(&pieces(dir.path())[1]));
    let why = writer.piece(FIRST + 1, 0, 4000, &[0x17, 1]).unwrap_err();
    assert!(matches!(why, Error::Number { .. }), "{why}");
    let why = writer.piece(FIRST + 2, 0, 3999, &[0x17, 1]).unwrap_err();
    assert!(
        matches!(
            why,
            Error::Backwards {
                before_ms: 4000,
                ..
            }
        ),
        "{why}"
    );

    // It comes into the middle of a piece, which is a hole then.
    let all = made_up::pieces(4..7);
    give_all(&mut writer, all.iter().skip_while(|tag| tag.at_ms() < 9000));
    writer.end().unwrap();
    assert_eq!(numbers(dir.path()), [0, 1, 5, 6]);
    let broadcast = only(dir.path());
    assert_eq!((broadcast.first, &broadcast.version[..]), (FIRST, "1.3.0"));
    assert_eq!(
        broadcast.end,
        Some(End {
            last: Some(FIRST + 6)
        })
    );
}

/// A reader that has a piece with this number takes no other one.
#[test]
fn no_number_is_given_twice_when_all_pieces_were_taken() {
    let dir = tempdir().unwrap();
    let mut writer = open(dir.path());
    give_all(&mut writer, &made_up::pieces(0..3));
    drop(writer);
    let take_all = || {
        let (reader, broadcast) = (Reader::new(dir.path()), only(dir.path()));
        for piece in reader.pieces(&broadcast).unwrap() {
            reader.done(&broadcast, piece.unwrap().number).unwrap();
        }
    };
    take_all();
    let mut writer = open(dir.path());
    assert_eq!(
        (writer.first(), last(&writer)),
        (Some(FIRST), Some(FIRST + 1))
    );
    let why = writer.piece(FIRST + 1, 0, 2000, &[0x17, 1]).unwrap_err();
    assert!(matches!(why, Error::Number { .. }), "{why}");
    give_all(&mut writer, &made_up::pieces(3..5));
    drop(writer);
    take_all();
    // And it can end right away.
    let writer = open(dir.path());
    assert_eq!(last(&writer), Some(FIRST + 3));
    writer.end().unwrap();
    let broadcast = only(dir.path());
    assert_eq!(
        broadcast.end,
        Some(End {
            last: Some(FIRST + 3)
        })
    );
    assert_eq!(fs::read_dir(dir.path().join(NAME)).unwrap().count(), 4);
    Reader::new(dir.path()).remove(&broadcast).unwrap();
    assert!(!dir.path().join(NAME).exists());
}

/// Nobody has seen a piece, so it may also begin again.
#[test]
fn a_writer_may_be_gone_before_its_first_piece_is_there() {
    let dir = tempdir().unwrap();
    let mut writer = open(dir.path());
    writer.piece(FIRST, 0, 0, &[0x17, 1]).unwrap();
    drop(writer);
    let mut writer = open(dir.path());
    assert_eq!((writer.first(), writer.last()), (Some(FIRST), None));
    writer.picture(0, &[0x27, 1]).unwrap();
    assert_eq!(writer.next_number(0), Some(FIRST));
    let why = writer.piece(FIRST - 1, 0, 0, &[0x17, 1]).unwrap_err();
    assert!(matches!(why, Error::Number { .. }), "{why}");
    give_all(&mut writer, &made_up::pieces(0..1));
    writer.end().unwrap();
    assert_eq!(
        (only(dir.path()).first, numbers(dir.path())),
        (FIRST, vec![0])
    );
}

#[test]
fn what_cannot_go_on_says_so() {
    let dir = tempdir().unwrap();
    let mut writer = open(dir.path());
    give_all(&mut writer, &made_up::pieces(0..2));
    drop(writer);
    let refused = |setup| Writer::open(&setup).err().unwrap().to_string();
    let right = setup(dir.path());
    let folder = dir.path().join(NAME);
    let is = |what: &str| format!("the broadcast {} {what}", folder.display());
    let other = Setup {
        program: "restreamer",
        ..right
    };
    assert_eq!(refused(other), is("is one of streamer"));
    let other = Setup {
        sound_header: &[0xaf, 0, 0x12, 0x10],
        ..right
    };
    assert_eq!(refused(other), is("has other headers"));
    let other = Setup {
        picture_header: &[0x17, 0],
        ..right
    };
    assert_eq!(refused(other), is("has other headers"));
    let known = fs::read(folder.join("last.json")).unwrap();
    fs::write(folder.join("last.json"), "{").unwrap();
    assert!(refused(right).contains("last.json cannot be read"));
    fs::write(folder.join("last.json"), known).unwrap();
    open(dir.path()).end().unwrap();
    assert_eq!(refused(right), is("has ended"));
    // What is left when somebody was taking the folder away is no place for a new one.
    fs::remove_file(folder.join("broadcast.json")).unwrap();
    assert_eq!(refused(right), is("has ended"));
}

/// The next program does not know the headers, and there will be no other piece to get them with.
#[test]
fn a_broadcast_whose_writer_is_gone_can_be_ended() {
    let dir = tempdir().unwrap();
    let folder = dir.path().join(NAME);
    let end = |program| end_abandoned(dir.path(), NAME, program);
    // Nothing is there, and nothing has to come.
    end("streamer").unwrap();
    assert!(!folder.exists());

    let mut writer = open(dir.path());
    give_all(&mut writer, &made_up::pieces(0..3));
    let why = end("streamer").unwrap_err();
    assert!(matches!(why, Error::InUse { .. }), "{why}");
    drop(writer);
    let half = folder.join(format!("{:010}.flv", FIRST + 2));
    fs::write(&half, "half").unwrap();
    let why = end("restreamer").unwrap_err();
    assert!(matches!(why, Error::OtherProgram { .. }), "{why}");
    assert_eq!(only(dir.path()).end, None);
    assert!(half.exists());

    end("streamer").unwrap();
    let last = Some(FIRST + 1);
    assert_eq!(only(dir.path()).end, Some(End { last }));
    assert_eq!(numbers(dir.path()), [0, 1]);
    assert!(!half.exists());
    // Who asks again changes nothing, also not the time from which the end is kept.
    let known = fs::read(folder.join("last.json")).unwrap();
    fs::write(
        folder.join("last.json"),
        String::from_utf8(known).unwrap().replace("89", "90"),
    )
    .unwrap();
    end("streamer").unwrap();
    assert_eq!(only(dir.path()).end, Some(End { last }));
    let why = end_abandoned(dir.path(), "../a", "streamer").unwrap_err();
    assert!(matches!(why, Error::Name { .. }), "{why}");
}

/// Kills it in any case, also when the test fails.
struct Killed(Child);

impl Drop for Killed {
    fn drop(&mut self) {
        self.0.kill().unwrap();
        self.0.wait().unwrap();
    }
}

const ROOT: &str = "PIECES_ARE_WRITTEN_TO";

/// What the other process does: as many pieces as it can, until it is killed.
fn write_on(root: &Path) {
    let end = Instant::now() + Duration::from_secs(60);
    let mut writer = open(root);
    let number = writer.next_number(0).map_or(0, |it| it - FIRST);
    let mut body = vec![0x17; 300_000];
    body[1] = 1;
    for number in number.. {
        assert!(Instant::now() < end, "nobody has killed it");
        let at_ms = number as u32 * 2000;
        writer.piece(FIRST + number, 0, at_ms, &body).unwrap();
        writer.sound(at_ms, &[0xaf, 1]).unwrap();
    }
}

/// Whatever lies there is whole. The process is this same test.
#[test]
fn a_writer_that_is_killed_leaves_no_half_piece() {
    if let Some(root) = env::var_os(ROOT) {
        return write_on(Path::new(&root));
    }
    let dir = tempdir().unwrap();
    let (root, store) = (dir.path().join("root"), dir.path().join("store"));
    fs::create_dir(&store).unwrap();
    let reader = Reader::new(&root);
    let name = "crash::a_writer_that_is_killed_leaves_no_half_piece";
    let mut taken = Vec::new();
    for round in 0..25 {
        let mut other = Command::new(env::current_exe().unwrap());
        other
            .args(["--exact", name])
            .env(ROOT, &root)
            .stdout(Stdio::null());
        let mut other = Killed(other.spawn().unwrap());
        // First until it writes, and then up to another moment in every round.
        let end = Instant::now() + Duration::from_secs(30);
        let lies_there = || {
            let found = reader.broadcasts().unwrap();
            found
                .into_iter()
                .flatten()
                .flat_map(|it| reader.pieces(&it).unwrap())
                .count()
        };
        while lies_there() < 2 {
            assert!(Instant::now() < end, "it writes nothing");
            sleep(Duration::from_millis(1));
        }
        sleep(Duration::from_micros(700 * round));
        assert_eq!(other.0.try_wait().unwrap(), None, "it has ended by itself");
        drop(other);

        let broadcast = only(&root);
        assert_eq!((broadcast.first, broadcast.end), (FIRST, None));
        for piece in reader.pieces(&broadcast).unwrap() {
            let piece = piece.unwrap();
            reader
                .link(&broadcast, &piece, &store.join(piece.number.to_string()))
                .unwrap();
            reader.done(&broadcast, piece.number).unwrap();
            taken.push(piece.number);
        }
    }
    assert!(taken.len() >= 50);
    assert!(taken.windows(2).all(|it| it[0] < it[1]), "{taken:?}");
}
