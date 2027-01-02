//! What lies there, and taking it away.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use broadcast_pieces::{Error, Reader, Setup, Writer};
use tempfile::tempdir;

use crate::made_up;
use crate::{give_all, numbers, only, open, pieces, setup, FIRST, NAME};

/// A broadcast with one piece of this number.
fn write(root: &Path, name: &str, number: u64) {
    let mut writer = Writer::open(&Setup {
        name,
        ..setup(root)
    })
    .unwrap();
    writer.piece(number, 0, 0, &[0x17, 1]).unwrap();
    writer.end().unwrap();
}

/// In the night in which the clock goes back the names run backwards.
#[test]
fn the_broadcasts_are_in_the_order_in_which_they_began() {
    let dir = tempdir().unwrap();
    let reader = Reader::new(dir.path().join("later"));
    assert!(reader.broadcasts().unwrap().is_empty());
    for (name, first) in [("02-10", 9), ("02-50", 7), ("03-00", 11), ("01-00", 11)] {
        write(&dir.path().join("later"), name, first);
    }
    let found = reader.broadcasts().unwrap().into_iter().map(Result::unwrap);
    let found: Vec<_> = found.map(|it| it.name).collect();
    assert_eq!(found, ["02-50", "02-10", "01-00", "03-00"]);
}

#[test]
fn what_cannot_be_read_stands_in_nobodys_way() {
    let dir = tempdir().unwrap();
    for name in ["a", "b", "c"] {
        write(dir.path(), name, FIRST);
    }
    fs::write(dir.path().join("note"), "").unwrap();
    fs::create_dir(dir.path().join("empty")).unwrap();
    // As the crate does it, so that Windows has the same signs between the names.
    let [a, b, d] = ["a", "b", "d"].map(|it| dir.path().join(it).join("broadcast.json"));
    fs::write(&a, "{\"form\":2,\"parts\":[]}").unwrap();
    fs::write(&b, "{\"form\":1}").unwrap();
    fs::create_dir_all(&d).unwrap();
    let reader = Reader::new(dir.path());
    let mut found = reader.broadcasts().unwrap();
    assert_eq!(found.len(), 4);
    assert_eq!(found.pop().unwrap().unwrap().name, "c");
    let mut why: Vec<_> = found
        .into_iter()
        .map(|it| it.unwrap_err().to_string())
        .collect();
    why.sort();
    assert_eq!(why[0], format!("{} has the unknown form 2", a.display()));
    assert!(why[1].starts_with(&format!("{} cannot be read: missing field", b.display())));

    assert!(why[2].starts_with(&d.display().to_string()));
    // The folder itself is none.
    assert!(Reader::new(dir.path().join("note")).broadcasts().is_err());

    // Nor does a writer go on with one of them.
    let other = Setup {
        name: "a",
        ..setup(dir.path())
    };
    assert!(matches!(
        Writer::open(&other),
        Err(Error::Form { form: 2, .. })
    ));
}

#[test]
fn a_piece_that_cannot_be_read_is_an_error_at_its_place() {
    let dir = tempdir().unwrap();
    let mut writer = open(dir.path());
    give_all(&mut writer, &made_up::pieces(0..4));
    writer.end().unwrap();
    let path = |number| {
        dir.path()
            .join(NAME)
            .join(format!("{:010}.json", FIRST + number))
    };
    fs::write(path(1), "{").unwrap();
    fs::copy(path(3), path(2)).unwrap();
    let found = Reader::new(dir.path()).pieces(&only(dir.path())).unwrap();
    let found: Vec<_> = found
        .into_iter()
        .map(|it| it.map(|it| it.number - FIRST))
        .collect();
    assert!(
        matches!(found[..], [Ok(0), Err(_), Err(_), Ok(3)]),
        "{found:?}"
    );
    let why = found[2].as_ref().unwrap_err().to_string();
    let is = format!(
        "the piece {} cannot be taken: {} cannot be read: it is of the piece {}",
        FIRST + 2,
        path(2).display(),
        FIRST + 3
    );
    assert_eq!(why, is);
    // It says which one it is, so that the reader can go on without it.
    let (reader, broadcast) = (Reader::new(dir.path()), only(dir.path()));
    for found in reader.pieces(&broadcast).unwrap() {
        if let Err(Error::Piece { number, .. }) = found {
            reader.done(&broadcast, number).unwrap();
        }
    }
    assert_eq!(numbers(dir.path()), [0, 3]);
    // A trouble of the disk may pass, so the reader has to know that it is one.
    fs::create_dir(path(1)).unwrap();
    let found = reader.pieces(&broadcast).unwrap();
    let number = FIRST + 1;
    assert!(
        matches!(&found[..], [Ok(_), Err(Error::Piece { number: it, why }), Ok(_)]
            if *it == number && matches!(**why, Error::File { .. })),
        "{found:?}"
    );
}

#[test]
fn a_piece_is_taken_in_two_steps() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("root");
    let mut writer = open(&root);
    give_all(&mut writer, &made_up::pieces(0..2));
    writer.end().unwrap();
    let (reader, broadcast) = (Reader::new(&root), only(&root));
    let piece = &pieces(&root)[0];
    let to = dir.path().join("taken");
    reader.link(&broadcast, piece, &to).unwrap();
    assert_eq!(fs::metadata(&to).unwrap().len(), piece.bytes);
    // Somebody crashed here, and after the next start does the same again.
    assert_eq!(numbers(&root), [0, 1]);
    reader.link(&broadcast, piece, &to).unwrap();
    reader.done(&broadcast, piece.number).unwrap();
    assert_eq!(numbers(&root), [1]);
    assert_eq!(fs::read_dir(root.join(NAME)).unwrap().count(), 2 + 4);
    reader.done(&broadcast, piece.number).unwrap();
    assert_eq!(fs::metadata(&to).unwrap().len(), piece.bytes);
    // It lay there for too long, and somebody has it on a list still.
    let gone = reader
        .link(&broadcast, piece, &dir.path().join("again"))
        .unwrap_err();
    assert!(matches!(&gone, Error::File { why, .. } if why.kind() == ErrorKind::NotFound));

    // What has the name already is another one.
    let other = &pieces(&root)[0];
    let why = |to: &Path| match reader.link(&broadcast, other, to) {
        Err(Error::File { path, why }) if path == to => why.kind(),
        other => panic!("{other:?}"),
    };
    assert_eq!(why(&to), ErrorKind::AlreadyExists);
    assert_eq!(why(&dir.path().join("no/folder")), ErrorKind::NotFound);
}

#[test]
fn a_file_that_is_not_the_one_that_was_written_is_not_taken() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("root");
    let mut writer = open(&root);
    give_all(&mut writer, &made_up::pieces(0..1));
    writer.end().unwrap();
    let (reader, broadcast) = (Reader::new(&root), only(&root));
    let piece = &pieces(&root)[0];
    let (path, to) = (
        root.join(NAME).join("0899456288.flv"),
        dir.path().join("taken"),
    );
    let right = fs::read(&path).unwrap();
    let mut changed = right.clone();
    changed[5000] ^= 1;
    for wrong in [&changed[..], &right[1..], &[]] {
        fs::write(&path, wrong).unwrap();
        let why = reader.link(&broadcast, piece, &to).unwrap_err();
        assert!(matches!(why, Error::Spoiled { .. }), "{why}");
        assert!(!to.exists());
    }
    fs::write(&path, &right).unwrap();
    reader.link(&broadcast, piece, &to).unwrap();
}

#[test]
fn the_folder_goes_when_nothing_lies_in_it() {
    let dir = tempdir().unwrap();
    let mut writer = open(dir.path());
    give_all(&mut writer, &made_up::pieces(0..1));
    writer.end().unwrap();
    let (reader, broadcast) = (Reader::new(dir.path()), only(dir.path()));
    let folder = dir.path().join(NAME);
    let why = reader.remove(&broadcast).unwrap_err();
    assert_eq!(
        why.to_string(),
        format!("there are still pieces in {}", folder.display())
    );
    assert_eq!(numbers(dir.path()), [0]);
    assert!(only(dir.path()).end.is_some());
    reader.done(&broadcast, FIRST).unwrap();
    fs::write(folder.join(format!("{:010}.flv", FIRST + 1)), "half").unwrap();
    reader.remove(&broadcast).unwrap();
    assert!(!folder.exists());
    reader.remove(&broadcast).unwrap();
    assert!(reader.pieces(&broadcast).unwrap().is_empty());
}
