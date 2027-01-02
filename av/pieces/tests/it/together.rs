//! Two at once in the same folder.

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use broadcast_pieces::{Error, Reader, Setup, Writer, KEEP};
use tempfile::tempdir;

use crate::{give_all, last, made_up, numbers, only, open, setup, FIRST, NAME};

#[test]
fn there_is_one_writer_at_a_time() {
    let dir = tempdir().unwrap();
    // Nothing is there yet, so this one cannot know of the other.
    let mut early = open(dir.path());
    let mut writer = open(dir.path());
    give_all(&mut writer, &made_up::pieces(0..3));
    let why = Writer::open(&setup(dir.path())).err().unwrap();
    let is = format!("{} is in use", dir.path().join(NAME).display());
    assert_eq!(why.to_string(), is);

    early.piece(FIRST + 7, 0, 14_000, &[0x17, 1]).unwrap();
    let why = early.end().unwrap_err();
    assert_eq!(
        why.to_string(),
        format!("the piece {} is lost: {is}", FIRST + 7)
    );
    assert_eq!(numbers(dir.path()), [0, 1]);
    assert_eq!(only(dir.path()).end, None);

    // The first one does not notice any of it.
    give_all(&mut writer, &made_up::pieces(3..4));
    writer.end().unwrap();
    assert_eq!(numbers(dir.path()), [0, 1, 2, 3]);
}

#[test]
fn a_broadcast_that_somebody_writes_is_not_taken_away() {
    let dir = tempdir().unwrap();
    let mut writer = open(dir.path());
    writer.piece(FIRST, 0, 0, &[0x17, 1]).unwrap();
    let (reader, broadcast) = (Reader::new(dir.path()), only(dir.path()));
    let why = reader.remove(&broadcast).unwrap_err();
    assert!(matches!(why, Error::InUse { .. }), "{why}");
    writer.end().unwrap();
    assert_eq!(numbers(dir.path()), [0]);
}

/// Somebody who clears up by hand asks no lock.
#[test]
fn a_broadcast_that_was_cleared_away_is_there_again_with_the_next_piece() {
    let dir = tempdir().unwrap();
    let folder = dir.path().join(NAME);
    let mut writer = open(dir.path());
    give_all(&mut writer, &made_up::pieces(0..2));
    fs::remove_file(folder.join("broadcast.json")).unwrap();
    give_all(&mut writer, &made_up::pieces(2..4));
    assert_eq!(
        (only(dir.path()).first, numbers(dir.path())),
        (FIRST, vec![0, 1, 2])
    );
    // On Windows the lock keeps the folder.
    if cfg!(unix) {
        fs::remove_dir_all(&folder).unwrap();
        give_all(&mut writer, &made_up::pieces(4..6));
        assert_eq!(numbers(dir.path()), [3, 4]);
    }
    fs::remove_file(folder.join("broadcast.json")).unwrap();
    writer.end().unwrap();
    assert!(folder.join("broadcast.json").is_file());
}

const PIECES: u64 = 50;

/// Takes what there is until the broadcast has ended and is gone. Gives the numbers of what it could take.
fn take_all(root: &Path, store: &Path) -> Vec<u64> {
    let (reader, end) = (Reader::new(root), Instant::now() + Duration::from_secs(60));
    let mut taken = Vec::new();
    loop {
        assert!(Instant::now() < end, "it does not end");
        let mut found = reader.broadcasts().unwrap();
        let Some(broadcast) = found.pop().map(Result::unwrap) else {
            continue;
        };
        for piece in reader.pieces(&broadcast).unwrap() {
            let piece = piece.unwrap();
            let to = store.join(piece.number.to_string());
            match reader.link(&broadcast, &piece, &to) {
                Ok(()) => taken.push(piece.number),
                // Its writer did not want to wait any longer.
                Err(Error::File { why, .. }) if why.kind() == ErrorKind::NotFound => {}
                Err(why) => panic!("{why}"),
            }
            reader.done(&broadcast, piece.number).unwrap();
        }
        // Nobody should ask for it before the end, but it must do no harm.
        match reader.remove(&broadcast) {
            Ok(()) => return taken,
            Err(Error::InUse { .. } | Error::NotEmpty { .. }) => {}
            other => panic!("{other:?}"),
        }
    }
}

/// The pieces that are taken while others are written, and deleted after `keep`.
fn while_it_writes(keep: Duration) -> (Vec<u64>, u64) {
    let dir = tempdir().unwrap();
    let (root, store) = (&dir.path().join("root"), &dir.path().join("store"));
    fs::create_dir(store).unwrap();
    let all = made_up::pieces(0..PIECES);
    thread::scope(|scope| {
        let reader = scope.spawn(|| take_all(root, store));
        let setup = Setup {
            keep,
            ..setup(root)
        };
        let mut writer = Writer::open(&setup).unwrap();
        give_all(&mut writer, &all);
        let (deleted, before) = (writer.deleted(), last(&writer));
        assert_eq!(before, Some(FIRST + PIECES - 2));
        writer.end().unwrap();
        (reader.join().unwrap(), deleted)
    })
}

#[test]
fn a_reader_takes_each_piece_once_while_others_are_written() {
    let (taken, deleted) = while_it_writes(KEEP);
    assert_eq!(taken, Vec::from_iter(FIRST..FIRST + PIECES));
    assert_eq!(deleted, 0);
}

/// Each piece is either taken whole or deleted, and the writer counts those.
#[test]
fn a_piece_may_be_deleted_just_when_it_is_taken() {
    let (taken, deleted) = while_it_writes(Duration::ZERO);
    let once: BTreeSet<_> = taken.iter().collect();
    assert_eq!(once.len(), taken.len());
    // The last one may go when it ends, which nobody can ask any more.
    assert!(
        taken.len() as u64 + deleted >= PIECES - 1,
        "{} and {deleted}",
        taken.len()
    );
}
