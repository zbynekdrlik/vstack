//! The pieces as who writes them and who takes them see them.

mod crash;
mod made_up;
mod reading;
mod together;
mod writing;

use std::fs;
use std::path::Path;

use broadcast_pieces::{Broadcast, Error, Piece, Reader, Setup, Writer, KEEP};
use made_up::{Tag, PICTURE_HEADER, SOUND_HEADER};

pub const NAME: &str = "2027-01-03_08-55-12";
/// The number of the first piece of every broadcast here, and its time on the clock of the wall.
pub const FIRST: u64 = 899_456_288;
pub const BEGAN_MS: i64 = 1_798_912_576_000;

pub fn setup(root: &Path) -> Setup<'_> {
    Setup {
        root,
        name: NAME,
        program: "streamer",
        version: "1.3.0",
        picture_header: PICTURE_HEADER,
        sound_header: SOUND_HEADER,
        keep: KEEP,
    }
}

pub fn open(root: &Path) -> Writer {
    Writer::open(&setup(root)).unwrap()
}

pub fn give(writer: &mut Writer, tag: &Tag) -> Result<(), Error> {
    match tag {
        Tag::Piece(number, at_ms, body) => {
            let began_ms = BEGAN_MS + i64::from(*at_ms);
            writer.piece(FIRST + number, began_ms, *at_ms, body)
        }
        Tag::Picture(at_ms, body) => writer.picture(*at_ms, body),
        Tag::Sound(at_ms, body) => writer.sound(*at_ms, body),
    }
}

pub fn give_all<'a>(writer: &mut Writer, tags: impl IntoIterator<Item = &'a Tag>) {
    for tag in tags {
        give(writer, tag).unwrap();
    }
}

/// The number of the last piece that was written.
pub fn last(writer: &Writer) -> Option<u64> {
    writer.last().map(|it| it.number)
}

/// The only broadcast that lies there.
pub fn only(root: &Path) -> Broadcast {
    let mut found = Reader::new(root).broadcasts().unwrap();
    assert_eq!(found.len(), 1);
    found.remove(0).unwrap()
}

pub fn pieces(root: &Path) -> Vec<Piece> {
    let found = Reader::new(root).pieces(&only(root)).unwrap();
    found.into_iter().map(Result::unwrap).collect()
}

/// The numbers of the pieces that lie there, counted from 0.
pub fn numbers(root: &Path) -> Vec<u64> {
    let found = pieces(root).into_iter();
    found.map(|it| it.number - FIRST).collect()
}

/// The file of a piece, as a reader gets it.
pub fn file(root: &Path, piece: &Piece) -> Vec<u8> {
    let store = tempfile::tempdir_in(root.parent().unwrap()).unwrap();
    let to = store.path().join("taken");
    Reader::new(root).link(&only(root), piece, &to).unwrap();
    fs::read(to).unwrap()
}

/// The tags in the file of a piece, whether each is sound and its time, without those of the headers.
pub fn tags(mut file: &[u8]) -> Vec<(bool, u32)> {
    let mut tags = Vec::new();
    file = &file[13..];
    while !file.is_empty() {
        let length = usize::from(file[1]) << 16 | usize::from(file[2]) << 8 | usize::from(file[3]);
        let at_ms = u32::from_be_bytes([file[7], file[4], file[5], file[6]]);
        tags.push((file[0] == 8, at_ms));
        file = &file[length + 15..];
    }
    tags.split_off(2)
}
