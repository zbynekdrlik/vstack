//! Which tags come into which piece, and when it is there.

use std::fs;

use broadcast_pieces::{End, Error, Piece, Reader, Setup, Writer, KEEP, PIECE_MS};
use tempfile::tempdir;

use crate::made_up::{self, Tag};
use crate::{
    file, give, give_all, last, numbers, only, open, pieces, setup, tags, BEGAN_MS, FIRST, NAME,
};

/// What restreamer's `FlvChunkSink` (its dev a85dbe0) made of the same tags on 2.1.2027: the length and the
/// sha256 of each of its chunks. A small program there gave it both headers and `made_up::pieces` with a chunk
/// duration of 0, so that it cut at every key picture, as `piece` says it here. Between the second and the
/// third there are more than four hours, so the times need their fourth byte.
const GOLDEN: [(u64, u64, &str); 4] = [
    (
        0,
        9272,
        "3aaa3764f70bd632c0a0c0f63c00de2c2b777e2ccf34a4bf74851eebfc4f301c",
    ),
    (
        1,
        82888,
        "669fb307def5282f39967348393e65f6cf0320bb0235a77c862633d1ee26a2a5",
    ),
    (
        8400,
        9272,
        "e387a59ea291d0dd1376f56b7df64fd48ab8462063b236358b59257a6b217900",
    ),
    (
        8401,
        12888,
        "7653c6a88ec5ccb1972f7973414845c89e70044a3488e8eb98cb552d67425ba6",
    ),
];

#[test]
fn a_piece_has_the_bytes_of_a_chunk_of_restreamer() {
    let dir = tempdir().unwrap();
    let mut writer = open(dir.path());
    assert_eq!((writer.first(), last(&writer)), (None, None));
    assert_eq!(writer.next_number(2033), None);
    give_all(
        &mut writer,
        &made_up::pieces(GOLDEN.map(|(number, ..)| number)),
    );
    assert_eq!(writer.first(), Some(FIRST));
    writer.end().unwrap();

    let broadcast = only(dir.path());
    assert_eq!((&broadcast.name[..], broadcast.first), (NAME, FIRST));
    assert_eq!(
        (&broadcast.program[..], &broadcast.version[..]),
        ("streamer", "1.3.0")
    );
    assert_eq!(broadcast.piece_ms, 2000);
    assert_eq!(
        broadcast.end,
        Some(End {
            last: Some(FIRST + 8401)
        })
    );
    let is = GOLDEN.map(|(number, bytes, sha256)| Piece {
        number: FIRST + number,
        began_ms: BEGAN_MS + number as i64 * 2000,
        at_ms: number as u32 * 2000,
        ms: 2000,
        pictures: 60,
        bytes,
        sha256: sha256.into(),
    });
    assert_eq!(pieces(dir.path()), is);
}

/// The names and the words that other programs rely on.
#[test]
fn it_lies_there_as_agreed() {
    let dir = tempdir().unwrap();
    let mut writer = open(dir.path());
    give_all(&mut writer, &made_up::pieces([0]));
    writer.end().unwrap();
    let folder = dir.path().join(NAME);
    let mut names = Vec::from_iter(
        fs::read_dir(&folder)
            .unwrap()
            .map(|it| it.unwrap().file_name()),
    );
    names.sort();
    assert_eq!(
        names,
        [
            "0899456288.flv",
            "0899456288.json",
            "broadcast.json",
            "end.json",
            "last.json",
            "lock",
        ]
    );
    let text = |name: &str| fs::read_to_string(folder.join(name)).unwrap();
    assert_eq!(
        text("0899456288.json"),
        "{\"number\":899456288,\"beganMs\":1798912576000,\"atMs\":0,\"ms\":2000,\"pictures\":60,\
         \"bytes\":9272,\
         \"sha256\":\"3aaa3764f70bd632c0a0c0f63c00de2c2b777e2ccf34a4bf74851eebfc4f301c\"}"
    );
    assert_eq!(text("last.json"), text("0899456288.json"));
    assert_eq!(text("end.json"), "{\"last\":899456288}");
    let begin = text("broadcast.json");
    let (begin, headers) = begin.split_once("\"headers\":").unwrap();
    assert_eq!(
        begin,
        "{\"form\":1,\"pieceMs\":2000,\"first\":899456288,\"program\":\"streamer\",\"version\":\"1.3.0\","
    );
    assert_eq!(headers.len(), 64 + 3);
}

/// Late against the picture came back four times at restreamer, because what had come until then was taken
/// for what belongs to it.
#[test]
fn sound_that_comes_early_or_late_lies_in_its_piece() {
    let dir = tempdir().unwrap();
    let in_time = dir.path().join("in time");
    let all = made_up::pieces(0..5);
    let mut writer = open(&in_time);
    give_all(&mut writer, &all);
    writer.end().unwrap();
    for late in [-1900, -500, 500, 1900] {
        let root = dir.path().join(late.to_string());
        let mut come = all.clone();
        come.sort_by_key(|tag| i64::from(tag.at_ms()) + if tag.is_sound() { late } else { 0 });
        assert_ne!(come, all);
        let mut writer = open(&root);
        give_all(&mut writer, &come);
        assert_eq!(writer.late_sounds(), 0);
        writer.end().unwrap();
        assert_eq!(pieces(&root), pieces(&in_time), "{late}");
    }
}

#[test]
fn sound_that_changes_places_lies_in_the_order_of_its_times() {
    let dir = tempdir().unwrap();
    let (right, other) = (dir.path().join("right"), dir.path().join("other"));
    let mut all = made_up::pieces([0]);
    let mut writer = open(&right);
    give_all(&mut writer, &all);
    writer.end().unwrap();
    let sounds: Vec<_> = (0..all.len()).filter(|at| all[*at].is_sound()).collect();
    all.swap(sounds[10], sounds[11]);
    let mut writer = open(&other);
    give_all(&mut writer, &all);
    writer.end().unwrap();
    assert_eq!(pieces(&other), pieces(&right));
}

#[test]
fn a_piece_is_there_as_soon_as_its_sound_is() {
    let dir = tempdir().unwrap();
    let mut writer = open(dir.path());
    let picture = [0x27, 1];
    writer.piece(FIRST, 0, 0, &[0x17, 1]).unwrap();
    writer.picture(1967, &picture).unwrap();
    // The next one has begun, but sound of this one may still come.
    writer.piece(FIRST + 1, 0, 2000, &[0x17, 1]).unwrap();
    writer.sound(1999, &[0xaf, 1]).unwrap();
    assert_eq!(last(&writer), None);
    assert!(numbers(dir.path()).is_empty());
    writer.sound(2000, &[0xaf, 1]).unwrap();
    assert_eq!(last(&writer), Some(FIRST));
    assert_eq!(numbers(dir.path()), [0]);
    // The sound is ahead, so nothing is missing when the next one begins.
    writer.sound(4000, &[0xaf, 1]).unwrap();
    writer.piece(FIRST + 2, 0, 4000, &[0x17, 1]).unwrap();
    assert_eq!(last(&writer), Some(FIRST + 1));
    let all = pieces(dir.path());
    assert_eq!(
        tags(&file(dir.path(), &all[0])),
        [(false, 0), (false, 1967), (true, 1999)]
    );
    assert_eq!(
        tags(&file(dir.path(), &all[1])),
        [(false, 2000), (true, 2000)]
    );
}

#[test]
fn without_sound_a_piece_waits_for_the_one_after_the_next() {
    let dir = tempdir().unwrap();
    let mut writer = open(dir.path());
    let mut all = made_up::pieces(0..4);
    all.retain(|tag| !tag.is_sound());
    for tag in &all {
        give(&mut writer, tag).unwrap();
        let written = match tag.at_ms() {
            0..4000 => None,
            4000..6000 => Some(FIRST),
            _ => Some(FIRST + 1),
        };
        assert_eq!(last(&writer), written, "{}", tag.at_ms());
    }
    // More than a piece late, so its own has gone.
    writer.sound(3999, &[0xaf, 1]).unwrap();
    assert_eq!(writer.late_sounds(), 1);
    writer.sound(4000, &[0xaf, 1]).unwrap();
    assert_eq!(writer.late_sounds(), 1);
    writer.end().unwrap();
    let all = pieces(dir.path());
    assert_eq!(
        all.iter()
            .map(|it| (it.ms, it.pictures))
            .collect::<Vec<_>>(),
        [(2000, 60); 4]
    );
    let sounds = |piece| {
        tags(&file(dir.path(), piece))
            .into_iter()
            .filter(|it| it.0)
            .collect()
    };
    let sounds: Vec<Vec<_>> = all.iter().map(sounds).collect();
    assert_eq!(sounds, [vec![], vec![], vec![(true, 4000)], vec![]]);
}

/// Of a hole nobody knows anything, so the sound of that time would be alone.
#[test]
fn a_hole_is_one_in_the_picture_and_in_the_sound() {
    let dir = tempdir().unwrap();
    let mut writer = open(dir.path());
    let mut all = made_up::pieces(0..5);
    all.retain(|tag| tag.is_sound() || !(2000..6000).contains(&tag.at_ms()));
    give_all(&mut writer, &all);
    writer.end().unwrap();
    assert_eq!(numbers(dir.path()), [0, 3, 4]);
    for piece in pieces(dir.path()) {
        assert_eq!((piece.ms, piece.pictures), (2000, 60));
        let (from, to) = (piece.at_ms, piece.at_ms + piece.ms);
        let times = tags(&file(dir.path(), &piece));
        assert!(times.iter().all(|it| (from..to).contains(&it.1)));
        assert_eq!(
            times.iter().filter(|it| it.0).count(),
            if piece.at_ms == 0 {
                94
            } else {
                93 + usize::from(piece.at_ms == 8000)
            }
        );
    }
}

#[test]
fn the_last_piece_is_as_long_as_its_pictures() {
    // How many pictures it has, and where the last of them ends.
    for (pictures, ms) in [(60, 2000), (31, 1033), (2, 66), (1, 33)] {
        let dir = tempdir().unwrap();
        let mut writer = open(dir.path());
        let end = |tag: &Tag| tag.at_ms() < 2000 + (pictures * 1000 + 15) / 30;
        let all = made_up::pieces(0..2);
        give_all(
            &mut writer,
            all.iter().filter(|tag| tag.is_sound() || end(tag)),
        );
        writer.end().unwrap();
        let last = &pieces(dir.path())[1];
        assert_eq!((last.pictures, last.ms), (pictures, ms));
        let times = tags(&file(dir.path(), last));
        let sound = times.iter().filter(|it| it.0).map(|it| it.1).max();
        let gap = last.at_ms + ms - sound.unwrap_or(last.at_ms);
        assert!((1..=33).contains(&gap), "{pictures}: {gap}");
    }
}

/// Pictures that the encoder left out make no piece longer, and one that is meant to be long stays so.
#[test]
fn how_long_a_piece_is_when_nothing_follows_it() {
    for (times, ms) in [
        (&[0, 500, 1000, 1500][..], 2000),
        (&[0, 1000, 1900], 2000),
        (&[0, 1000, 2000], 3000),
        (&[0, 1000, 2000, 3000], 4000),
        // 60 in a second, of which the last ends at 2000.
        (
            &Vec::from_iter((0..120).map(|slot| (slot * 1000 + 30) / 60)),
            2000,
        ),
        // A picture alone in the first piece: nobody knows.
        (&[0], 0),
    ] {
        let dir = tempdir().unwrap();
        let mut writer = open(dir.path());
        writer.piece(FIRST, 0, 0, &[0x17, 1]).unwrap();
        for at_ms in &times[1..] {
            writer.picture(*at_ms, &[0x27, 1]).unwrap();
        }
        writer.end().unwrap();
        assert_eq!(pieces(dir.path())[0].ms, ms, "{times:?}");
    }
}

/// A picture that is alone is as long as those before it, but not longer than a piece.
#[test]
fn a_picture_alone_does_not_make_a_long_piece() {
    let dir = tempdir().unwrap();
    let mut writer = open(dir.path());
    writer.piece(FIRST, 0, 0, &[0x17, 1]).unwrap();
    writer.piece(FIRST + 1, 0, 5000, &[0x17, 1]).unwrap();
    writer.end().unwrap();
    let ms: Vec<_> = pieces(dir.path()).iter().map(|it| it.ms).collect();
    assert_eq!(ms, [5000, PIECE_MS]);
}

#[test]
fn when_the_pictures_stop_the_piece_does_not_wait() {
    let dir = tempdir().unwrap();
    let mut writer = open(dir.path());
    let all = made_up::pieces(0..9);
    let last_ms = 3967;
    for tag in &all {
        if tag.is_sound() || tag.at_ms() <= last_ms {
            give(&mut writer, tag).unwrap();
        }
        let is_over = tag.is_sound() && tag.at_ms() >= last_ms + 10_000;
        assert!(!is_over || last(&writer) == Some(FIRST + 1));
        assert!(is_over || tag.at_ms() >= last_ms + 10_000 || last(&writer) != Some(FIRST + 1));
    }
    // It goes on in the middle of a piece, and nobody could show that without the key picture before.
    writer.picture(18_500, &[0x27, 1]).unwrap();
    assert_eq!(writer.lost_pictures(), 1);
    // Sound that is half a second ahead of the picture with which it goes on.
    let mut again = made_up::pieces(10..11);
    again.sort_by_key(|tag| tag.at_ms() - if tag.is_sound() { 500 } else { 0 });
    give_all(&mut writer, &again);
    writer.end().unwrap();
    assert_eq!(numbers(dir.path()), [0, 1, 10]);
    let found = pieces(dir.path());
    assert_eq!(
        found
            .iter()
            .map(|it| (it.ms, it.pictures))
            .collect::<Vec<_>>(),
        [(2000, 60); 3]
    );
    let (whole, root) = (made_up::pieces([10]), dir.path());
    assert_eq!(tags(&file(root, &found[2])).len(), whole.len());
}

#[test]
fn the_pictures_have_stopped_after_ten_seconds() {
    let dir = tempdir().unwrap();
    let mut writer = open(dir.path());
    writer.piece(FIRST, 0, 0, &[0x17, 1]).unwrap();
    writer.picture(33, &[0x27, 1]).unwrap();
    writer.sound(10_032, &[0xaf, 1]).unwrap();
    assert_eq!(last(&writer), None);
    writer.sound(10_033, &[0xaf, 1]).unwrap();
    assert_eq!(last(&writer), Some(FIRST));
    // No picture was left out, and there is a hole all the same.
    assert_eq!(writer.lost_pictures(), 0);
    assert_eq!(writer.next_number(66), Some(FIRST + 2));
    // The two pictures end at 66, and the times of a broadcast only go on.
    let key = [0x17, 1];
    let why = writer.piece(FIRST + 1, 0, 65, &key).unwrap_err();
    assert!(
        matches!(
            why,
            Error::Backwards {
                at_ms: 65,
                before_ms: 66
            }
        ),
        "{why}"
    );
    writer.piece(FIRST + 1, 0, 66, &key).unwrap();
}

/// Without sound nothing says that the pictures have stopped, until the next one comes.
#[test]
fn who_counts_leaves_a_number_out_when_nothing_came_for_long() {
    let dir = tempdir().unwrap();
    let mut writer = open(dir.path());
    writer.piece(FIRST, 0, 0, &[0x17, 1]).unwrap();
    writer.picture(500, &[0x27, 1]).unwrap();
    assert_eq!(writer.next_number(0), Some(FIRST + 1));
    assert_eq!(writer.next_number(10_499), Some(FIRST + 1));
    assert_eq!(writer.next_number(10_500), Some(FIRST + 2));
    let number = writer.next_number(12_600).unwrap();
    writer.piece(number, 0, 12_600, &[0x17, 1]).unwrap();
    writer.end().unwrap();
    let found = pieces(dir.path());
    let found: Vec<_> = found.iter().map(|it| (it.number - FIRST, it.ms)).collect();
    // The first one is not as long as the pause, and the last picture is as long as those before it.
    assert_eq!(found, [(0, 1000), (2, 500)]);
}

/// An encoder that makes no key pictures any more must not fill the memory.
#[test]
fn without_a_key_picture_a_piece_ends_after_thirty_seconds() {
    let dir = tempdir().unwrap();
    let mut writer = open(dir.path());
    let picture = [0x27, 1];
    writer.piece(FIRST, 0, 1000, &[0x17, 1]).unwrap();
    writer.picture(30_999, &picture).unwrap();
    assert_eq!((last(&writer), writer.lost_pictures()), (None, 0));
    assert_eq!(writer.next_number(31_033), Some(FIRST + 1));
    writer.picture(31_000, &picture).unwrap();
    assert_eq!(writer.next_number(2033), Some(FIRST + 2));
    assert_eq!((last(&writer), writer.lost_pictures()), (Some(FIRST), 1));
    writer.picture(31_033, &picture).unwrap();
    assert_eq!(writer.lost_pictures(), 2);
    writer.piece(FIRST + 31, 0, 62_000, &[0x17, 1]).unwrap();
    assert_eq!(writer.next_number(64_000), Some(FIRST + 32));
    writer.picture(62_033, &picture).unwrap();
    assert_eq!(writer.lost_pictures(), 2);
    writer.end().unwrap();
    let found: Vec<_> = pieces(dir.path())
        .iter()
        .map(|it| (it.number - FIRST, it.pictures))
        .collect();
    assert_eq!(found, [(0, 2), (31, 2)]);
}

/// Some encoders say it again before every key picture. A reader that puts the pieces together knows only
/// the first ones.
#[test]
fn a_header_is_no_picture_and_no_sound() {
    let dir = tempdir().unwrap();
    let mut writer = open(dir.path());
    let why = writer.piece(FIRST, 0, 0, made_up::PICTURE_HEADER);
    assert!(matches!(why, Err(Error::NoKeyPicture { .. })), "{why:?}");
    writer.picture(0, made_up::PICTURE_HEADER).unwrap();
    writer.piece(FIRST, 0, 0, &[0x17, 1]).unwrap();
    writer.picture(0, made_up::PICTURE_HEADER).unwrap();
    writer.sound(0, made_up::SOUND_HEADER).unwrap();
    for other in [&[0x17, 0][..], &[0x1c, 0, 1], &[0x90, 1]] {
        let why = writer.picture(0, other);
        assert!(matches!(why, Err(Error::NewHeader)), "{other:?}: {why:?}");
    }
    for other in [&[0xaf, 0][..], &[0x90, 1]] {
        let why = writer.sound(0, other);
        assert!(matches!(why, Err(Error::NewHeader)), "{other:?}: {why:?}");
    }
    // In these it is something else, or another codec that has no such byte.
    for picture in [&[0x27, 1][..], &[0x22, 0], &[0xa1, 0], &[0x27]] {
        writer.picture(33, picture).unwrap();
    }
    for sound in [&[0xaf, 1][..], &[0x2f, 0], &[0x91, 0], &[0xaf], &[]] {
        writer.sound(33, sound).unwrap();
    }
    assert_eq!(writer.lost_pictures(), 0);
    writer.end().unwrap();
    let found = tags(&file(dir.path(), &pieces(dir.path())[0]));
    let sounds = found.iter().filter(|it| it.0).count();
    assert_eq!((sounds, found.len()), (5, 1 + 4 + 5));
}

/// What could not be shown or would be in the wrong place does not get into a piece.
#[test]
fn what_cannot_be_a_piece_is_refused() {
    let dir = tempdir().unwrap();
    let mut writer = open(dir.path());
    let key = [0x17, 1];
    // The newer form of FLV, for other codecs, says it in the same bits.
    let (end, hidden) = (&[0x17, 2][..], &[0x94, 1][..]);
    for body in [
        &[][..],
        &[0x17],
        &[0x27, 1],
        &[0xa1, 1],
        &[0x37, 1],
        end,
        hidden,
    ] {
        let why = writer.piece(FIRST, 0, 0, body).unwrap_err();
        assert!(
            matches!(why, Error::NoKeyPicture { number: FIRST }),
            "{why}"
        );
    }
    writer.picture(10, &[0x27, 1]).unwrap();
    assert_eq!((writer.first(), writer.next_number(2033)), (None, None));
    writer.piece(FIRST, 0, 0, &[0x91, 1]).unwrap();
    writer.picture(33, &[0x27, 1]).unwrap();
    writer.picture(33, &[0x27, 1]).unwrap();
    let why = writer.picture(32, &[0x27, 1]).unwrap_err();
    assert_eq!(
        why.to_string(),
        "a picture of 32 ms comes after one of 33 ms"
    );
    let why = writer.piece(FIRST, 0, 2000, &key).unwrap_err();
    assert_eq!(why.to_string(), "the piece 899456288 comes after 899456288");
    // They belong to the piece that has not begun.
    assert_eq!(writer.next_number(2033), Some(FIRST + 1));
    writer.picture(2033, &[0x27, 1]).unwrap();
    assert_eq!(writer.next_number(2033), Some(FIRST + 2));
    assert!(matches!(
        writer.piece(FIRST + 1, 0, 32, &key),
        Err(Error::Backwards { .. })
    ));
    writer.piece(FIRST + 1, 0, 2000, &key).unwrap();
    let long = vec![0x27; 1 << 24];
    assert!(matches!(
        writer.picture(2033, &long),
        Err(Error::TooLong { at_ms: 2033 })
    ));
    assert!(matches!(
        writer.sound(2033, &long),
        Err(Error::TooLong { at_ms: 2033 })
    ));
    writer.picture(2033, &long[1..]).unwrap();
    writer.end().unwrap();
    let pictures: Vec<_> = pieces(dir.path()).iter().map(|it| it.pictures).collect();
    assert_eq!(pictures, [3, 2]);
    assert_eq!(
        tags(&file(dir.path(), &pieces(dir.path())[1])),
        [(false, 2000), (false, 2033)]
    );
}

#[test]
fn a_piece_that_cannot_be_written_is_a_hole() {
    let dir = tempdir().unwrap();
    // Something lies in the way of the second one.
    let way = dir.path().join(NAME).join(format!("{:010}.flv", FIRST + 1));
    fs::create_dir_all(&way).unwrap();
    let mut writer = open(dir.path());
    let mut lost = Vec::new();
    for tag in made_up::pieces(0..4) {
        if let Err(why) = give(&mut writer, &tag) {
            lost.push((tag.at_ms(), why.to_string()));
        }
    }
    writer.end().unwrap();
    assert_eq!(lost.len(), 1);
    // With the first sound that is of the piece after it.
    assert!(lost[0].0 >= 4000 && lost[0].0 < 4022, "{lost:?}");
    assert!(
        lost[0].1.starts_with("the piece 899456289 is lost: "),
        "{lost:?}"
    );
    assert_eq!(numbers(dir.path()), [0, 2, 3]);
    assert_eq!(
        only(dir.path()).end,
        Some(End {
            last: Some(FIRST + 3)
        })
    );
}

#[test]
fn an_end_says_what_it_could_not_write() {
    let dir = tempdir().unwrap();
    let way = dir
        .path()
        .join(NAME)
        .join(format!("{:010}.json.part", FIRST + 1));
    fs::create_dir_all(&way).unwrap();
    let mut writer = open(dir.path());
    give_all(&mut writer, &made_up::pieces(0..2));
    assert!(matches!(writer.end(), Err(Error::Lost { number, .. }) if number == FIRST + 1));
    assert_eq!(numbers(dir.path()), [0]);
    assert_eq!(only(dir.path()).end, Some(End { last: Some(FIRST) }));
}

/// The disk may be full just when somebody begins.
#[test]
fn a_broadcast_that_cannot_be_begun_is_tried_again() {
    let dir = tempdir().unwrap();
    let way = dir.path().join(NAME).join("broadcast.json.part");
    fs::create_dir_all(&way).unwrap();
    let mut writer = open(dir.path());
    let all = made_up::pieces(0..3);
    let (first, others) = all.split_at(all.iter().position(|tag| tag.at_ms() >= 3000).unwrap());
    let lost: Vec<_> = first
        .iter()
        .filter_map(|tag| give(&mut writer, tag).err())
        .collect();
    assert!(
        matches!(lost[..], [Error::Lost { number: FIRST, .. }]),
        "{lost:?}"
    );
    assert!(Reader::new(dir.path()).broadcasts().unwrap().is_empty());
    fs::remove_dir(&way).unwrap();
    give_all(&mut writer, others);
    writer.end().unwrap();
    assert_eq!(numbers(dir.path()), [1, 2]);
    // The times are counted from that one.
    assert_eq!(only(dir.path()).first, FIRST);
    assert_eq!(pieces(dir.path())[0].at_ms, 2000);
}

#[test]
fn a_broadcast_without_a_picture_leaves_nothing() {
    let dir = tempdir().unwrap();
    let mut writer = open(dir.path());
    writer.sound(0, &[0xaf, 1]).unwrap();
    writer.picture(0, &[0x27, 1]).unwrap();
    writer.end().unwrap();
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn a_broadcast_can_be_seen_from_its_first_picture_on() {
    let dir = tempdir().unwrap();
    let mut writer = open(dir.path());
    writer.piece(FIRST, 0, 0, &[0x17, 1]).unwrap();
    let broadcast = only(dir.path());
    assert_eq!((broadcast.first, broadcast.end), (FIRST, None));
    assert!(numbers(dir.path()).is_empty());
}

#[test]
fn a_name_leads_nowhere_else() {
    let dir = tempdir().unwrap();
    let windows = ["a:b", "a\\b", "a?", "a\n", "a.", "a ", " a", ".a"];
    for name in ["", ".", "..", "a/b", "/a", "a/", "../a"]
        .into_iter()
        .chain(windows)
    {
        let setup = Setup {
            name,
            ..setup(dir.path())
        };
        let why = Writer::open(&setup).err().unwrap();
        assert!(matches!(why, Error::Name { .. }), "{name}: {why}");
    }
    let name = "Nedeľa 3.1_08-55";
    Writer::open(&Setup {
        name,
        ..setup(dir.path())
    })
    .unwrap();
    assert_eq!(KEEP.as_secs(), 1800);
}
