//! The packing against a small packer that uses every step of the codec, and files that are
//! damaged in every place.

use crate::unpack::{bc1, bc3};
use crate::write::{Loop, alike, plain, with_head};
use crate::{Facts, Film, Kind, Order, Part, Picture, Player, movie};
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Only the size of a photo depends on it.
const CANVAS: [u32; 2] = [1920, 1080];

/// Packs as the codec does, and counts which steps it took.
#[derive(Default)]
struct Packer {
    bytes: Vec<u8>,
    steps: (usize, u32),
    /// New, the block before, a near one, a far one.
    words: [u32; 4],
    /// The same for the transparency: whole blocks, a run, one from far, new.
    alphas: [u32; 4],
}

impl Packer {
    fn step(&mut self, step: u32) {
        if self.steps.1.is_multiple_of(16) {
            self.steps = (self.bytes.len(), 0);
            self.bytes.extend([0; 4]);
        }
        let (at, count) = self.steps;
        self.bytes[at + count as usize / 4] |= (step as u8) << (count % 4 * 2);
        self.steps.1 += 1;
    }

    fn back(&mut self, blocks: Option<usize>) {
        let step = match blocks {
            None => 0,
            Some(1) => 1,
            Some(2..=0x101) => 2,
            Some(_) => 3,
        };
        self.step(step);
        self.words[step as usize] += 1;
        match (step, blocks) {
            (2, Some(blocks)) => self.bytes.push((blocks - 2) as u8),
            (3, Some(blocks)) => self.bytes.extend(((blocks - 0x102) as u16).to_le_bytes()),
            _ => {}
        }
    }

    fn length(&mut self, mut length: usize) {
        self.bytes.push(length.min(255) as u8);
        if length >= 255 {
            length -= 255;
            while length >= 0xffff {
                self.bytes.extend([0xff; 2]);
                length -= 0xffff;
            }
            self.bytes.extend((length as u16).to_le_bytes());
        }
    }

    /// Two words at `at`, looked up in blocks of `block` words.
    fn pair(&mut self, words: &[u32], at: usize, block: usize) {
        let find = |at: usize, count: usize| {
            let same = |back: &usize| words[at..at + count] == words[at - back * block..][..count];
            (1..=at / block).take(1000).find(same)
        };
        let both = find(at, 2);
        self.back(both);
        if both.is_some() {
            return;
        }
        for at in [at, at + 1] {
            let one = find(at, 1);
            self.back(one);
            if one.is_none() {
                self.bytes.extend(words[at].to_le_bytes());
            }
        }
    }

    fn bc1(words: &[u32]) -> Packer {
        let mut packer = Packer::default();
        packer.first(&words[..2]);
        for at in (2..words.len()).step_by(2) {
            packer.pair(words, at, 2);
        }
        packer
    }

    fn first(&mut self, words: &[u32]) {
        let bytes = words.iter().flat_map(|word| word.to_le_bytes());
        self.bytes.extend(bytes);
    }

    fn bc3(words: &[u32]) -> Packer {
        let mut packer = Packer::default();
        packer.first(&words[..4]);
        let blocks: Vec<&[u32]> = words.chunks(4).collect();
        let run = |from: usize, count: usize| {
            let same = |at: &usize| blocks[*at][..count] == blocks[at - 1][..count];
            (from..blocks.len()).take_while(same).count()
        };
        let mut at = 1;
        while at < blocks.len() {
            let (whole, half) = (run(at, 4), run(at, 2));
            if whole > 0 {
                packer.step(0);
                packer.alphas[0] += 1;
                packer.length(whole - 1);
                at += whole;
            } else if half > 0 {
                packer.step(1);
                packer.alphas[1] += 1;
                packer.length(half - 1);
                for at in at..at + half {
                    packer.pair(words, at * 4 + 2, 4);
                }
                at += half;
            } else {
                let mut earlier = (0..at - 1).rev().take(1000);
                match earlier.find(|from| blocks[*from][..2] == blocks[at][..2]) {
                    Some(from) => {
                        packer.step(2);
                        packer.alphas[2] += 1;
                        let back = (at - from - 2) as u16;
                        packer.bytes.extend(back.to_le_bytes());
                    }
                    None => {
                        packer.step(3);
                        packer.alphas[3] += 1;
                        packer.first(&blocks[at][..2]);
                    }
                }
                packer.pair(words, at * 4 + 2, 4);
                at += 1;
            }
        }
        packer
    }
}

/// Numbers without an order, always the same ones.
struct Dice(u32);

impl Dice {
    fn next(&mut self, below: usize) -> usize {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (self.0 >> 8) as usize % below
    }
}

/// Blocks in which every way of being like an earlier one comes up.
fn mixed(blocks: usize, block: usize, seed: u32) -> Vec<u32> {
    let mut dice = Dice(seed);
    let mut words: Vec<u32> = Vec::new();
    while words.len() < blocks * block {
        let known = words.len() / block;
        let far = |dice: &mut Dice| known - 1 - dice.next(known);
        let from = match dice.next(5) {
            _ if known < 2 => None,
            0 => Some(known - 1),
            1 => Some(known - 1 - dice.next(known.min(200))),
            2 => Some(far(&mut dice)),
            _ => None,
        };
        for pair in 0..block / 2 {
            let from = from.filter(|_| dice.next(4) > 0);
            for word in 0..2 {
                let old = from.filter(|_| dice.next(5) > 0);
                let old = old.map(|from| words[from * block + pair * 2 + word]);
                words.push(old.unwrap_or(dice.next(1 << 24) as u32));
            }
        }
    }
    words
}

#[test]
fn a_packed_picture_comes_back_as_it_was() {
    let words = mixed(1200, 2, 1);
    let packed = Packer::bc1(&words);
    assert!(
        packed.words.iter().all(|count| *count > 20),
        "{:?}",
        packed.words
    );
    let mut back = vec![0; words.len()];
    assert_eq!(bc1(&packed.bytes, &mut back), Ok(()));
    assert!(back == words);
}

#[test]
fn a_packed_picture_with_transparency_comes_back_as_it_was() {
    let mut words = mixed(1200, 4, 2);
    // Runs whose length needs one byte, two more bytes, and four more.
    for (seed, run) in [(3, 254), (4, 255), (5, 256), (6, 255 + 0xffff), (7, 70_000)] {
        let block = words[words.len() - 4..].to_vec();
        words.extend(block.repeat(run));
        words.extend(mixed(3, 4, seed));
        let half = words[words.len() - 4..][..2].to_vec();
        let mut dice = Dice(seed);
        for _ in 0..run.min(300) {
            let other = [0; 2].map(|_: u32| dice.next(1 << 24) as u32);
            words.extend([&half[..], &other].concat());
        }
        words.extend(mixed(3, 4, seed + 10));
    }
    let packed = Packer::bc3(&words);
    let counts = [packed.words, packed.alphas];
    assert!(
        counts.as_flattened().iter().all(|count| *count > 5),
        "{counts:?}"
    );
    let mut back = vec![0; words.len()];
    assert_eq!(bc3(&packed.bytes, &mut back), Ok(()));
    assert!(back == words);
}

#[test]
fn a_damaged_picture_is_told_and_nothing_else_happens() {
    let mut back = vec![0; 90 * 4];
    let (one, two) = (mixed(180, 2, 1), mixed(90, 4, 2));
    let packed = [Packer::bc1(&one).bytes, Packer::bc3(&two).bytes];
    for (bytes, unpack) in packed.iter().zip([bc1, bc3]) {
        assert!(unpack(bytes, &mut back).is_ok());
        for end in 0..bytes.len() {
            assert!(unpack(&bytes[..end], &mut back).is_err(), "cut at {end}");
        }
        for at in 0..bytes.len() {
            for change in [1, 0x55, 0xff] {
                let mut bytes = bytes.clone();
                bytes[at] ^= change;
                let _ = unpack(&bytes, &mut back);
            }
        }
    }
    // A word that is like one before the first.
    let steps = |steps: u32, more: &[u8]| [&[7; 8], &steps.to_le_bytes()[..], more].concat();
    assert!(bc1(&steps(1, &[]), &mut back[..4]).is_ok());
    assert!(bc1(&steps(2, &[0]), &mut back[..4]).is_err());
    assert!(bc1(&steps(3, &[0, 0]), &mut back[..4]).is_err());
}

#[test]
fn a_run_of_whole_blocks_ends_with_the_picture() {
    let block = [1, 2, 3, 4];
    // As long as what is left, and longer.
    for more in [7, 100] {
        let mut packer = Packer::default();
        packer.first(&block);
        packer.step(0);
        packer.length(more - 1);
        let mut back = vec![0; 8 * 4];
        assert_eq!(bc3(&packer.bytes, &mut back), Ok(()), "{more}");
        assert_eq!(back, block.repeat(8));
    }
}

/// A file that is gone at the end of the test.
struct Temporary(PathBuf);

impl Temporary {
    fn new(name: &str, bytes: &[u8]) -> Temporary {
        let name = format!("film-source-{}-{name}.mov", std::process::id());
        let path = std::env::temp_dir().join(name);
        std::fs::write(&path, bytes).unwrap();
        Temporary(path)
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Five small pictures of 24 x 20 points, stored as 32 x 32, every other one packed.
fn small() -> (Loop, Vec<Vec<u32>>) {
    let words: Vec<_> = (0..5).map(|seed| mixed(64, 2, seed)).collect();
    let pictures = words.iter().enumerate().map(|(i, words)| match i % 2 {
        0 => with_head(Kind::Bc1, false, &Packer::bc1(words).bytes),
        _ => plain(Kind::Bc1, words),
    });
    let film = Loop {
        size: [24, 20],
        rate: 25,
        pictures: pictures.collect(),
    };
    (film, words)
}

#[test]
fn every_picture_of_a_file_is_read_and_then_it_begins_again() {
    let (film, words) = small();
    let file = Temporary::new("small", &film.bytes());
    let mut film = Film::open(&file.0, CANVAS).unwrap();
    let facts = film.facts();
    assert_eq!((facts.size, facts.stored()), ([24, 20], [32, 32]));
    assert_eq!(
        (facts.kind, facts.count, facts.seconds),
        (Kind::Bc1, 5, 0.2)
    );
    let mut picture = Picture::default();
    for number in [0, 1, 2, 3, 4, 5, 8, 0, 5_000_000_001] {
        film.read(number, &mut picture).unwrap();
        assert!(picture.words == words[number as usize % 5], "{number}");
    }
    let numbers = [-1.0, 0.0, 0.039, 0.041, 0.199, 0.201, 40.001].map(|at| facts.number(at));
    assert_eq!(numbers, [0, 0, 0, 1, 4, 5, 1000]);
}

#[test]
fn a_loop_with_transparency_is_read() {
    let words = mixed(16, 4, 3);
    let film = Loop {
        size: [16, 16],
        rate: 25,
        pictures: vec![
            with_head(Kind::Bc3, false, &Packer::bc3(&words).bytes),
            plain(Kind::Bc3, &words),
            // Not packed, and a block is missing.
            plain(Kind::Bc3, &words[4..]),
        ],
    };
    let file = Temporary::new("transparent", &film.bytes());
    let mut film = Film::open(&file.0, CANVAS).unwrap();
    assert_eq!(film.facts().kind, Kind::Bc3);
    let mut picture = Picture::default();
    for number in [0, 1] {
        film.read(number, &mut picture).unwrap();
        assert!(picture.words == words, "{number}");
    }
    let why = film.read(2, &mut picture).unwrap_err();
    assert_eq!(why, "picture 2 is damaged");
}

#[test]
fn a_file_that_is_no_loop_for_here_is_told_with_its_name() {
    let (film, _) = small();
    let why = |name: &str, bytes: &[u8]| {
        let file = Temporary::new(name, bytes);
        let why = Film::open(&file.0, CANVAS).unwrap_err();
        assert!(why.contains(&format!("{name}.mov: ")), "{why}");
        why
    };
    let bytes = film.bytes();
    assert!(why("cut", &bytes[..bytes.len() - 1]).ends_with("was not copied whole"));
    assert!(why("empty", b"").ends_with("was not copied whole"));
    let replaced = |from: &[u8], to: &[u8]| {
        let mut bytes = bytes.clone();
        let at = bytes.windows(from.len()).rposition(|one| one == from);
        bytes[at.unwrap()..][..to.len()].copy_from_slice(to);
        bytes
    };
    let other = why("codec", &replaced(b"DXD3", b"avc1"));
    assert!(
        other.ends_with("no video in the DXV3 codec in it"),
        "{other}"
    );
    let mut wide = film.clone();
    wide.size = [8193, 16];
    assert!(why("wide", &wide.bytes()).ends_with("8193 x 16 points are too many"));
    let widest = Loop {
        size: [8192, 16],
        rate: 25,
        pictures: vec![plain(Kind::Bc1, &alike([8192, 16], 7))],
    };
    let file = Temporary::new("widest", &widest.bytes());
    assert_eq!(
        Film::open(&file.0, CANVAS).unwrap().facts().size,
        [8192, 16]
    );
    let mut foreign = film;
    foreign.pictures[0][..4].copy_from_slice(b"6CGY");
    assert!(why("packing", &foreign.bytes()).ends_with("nobody here knows"));
    let missing = Film::open(&std::env::temp_dir().join("film-source-none.mov"), CANVAS);
    assert!(missing.unwrap_err().contains("film-source-none.mov: "));
}

/// Where the head of the file begins.
fn head_of(bytes: &[u8]) -> usize {
    bytes.windows(4).rposition(|name| name == b"moov").unwrap() - 4
}

/// Another number in a table; the first one behind its name is its version.
fn set(bytes: &mut [u8], table: &[u8; 4], place: usize, value: u32) {
    let at = bytes.windows(4).rposition(|name| name == table).unwrap();
    bytes[at + 4 + place * 4..][..4].copy_from_slice(&value.to_be_bytes());
}

#[test]
fn the_head_is_found_behind_boxes_of_every_kind() {
    let bytes = small().0.bytes();
    let read = |parts: &[&[u8]]| movie::read(&mut Cursor::new(parts.concat()));
    let (start, head) = bytes.split_at(head_of(&bytes));
    let inside = &head[8..];
    let expected = read(&[&bytes]).unwrap();
    assert_eq!(expected.places.len(), 5);
    let long = |length: usize| (length as u64).to_be_bytes();
    let whole: [&[&[u8]]; 4] = [
        // It goes to the end of the file.
        &[start, &[0; 4], b"moov", inside],
        // Its length has 64 bits.
        &[
            start,
            &[0, 0, 0, 1],
            b"moov",
            &long(inside.len() + 16),
            inside,
        ],
        // There is an empty box before it, with a length of either kind.
        &[start, &[0, 0, 0, 8], b"free", head],
        &[start, &[0, 0, 0, 1], b"free", &long(16), head],
    ];
    for parts in whole {
        assert_eq!(read(parts).as_ref(), Ok(&expected));
    }
    // A box is not shorter than its own head.
    let damaged: [&[&[u8]]; 2] = [
        &[start, &[0, 0, 0, 7], b"free", head],
        &[start, &[0, 0, 0, 1], b"free", &long(15), head],
    ];
    for parts in damaged {
        assert!(read(parts).unwrap_err().ends_with("not copied whole"));
    }
}

/// A file with nothing but zeros after its first bytes.
struct Long {
    bytes: Vec<u8>,
    length: u64,
    at: u64,
}

impl Read for Long {
    fn read(&mut self, to: &mut [u8]) -> std::io::Result<usize> {
        let count = (to.len() as u64).min(self.length.saturating_sub(self.at)) as usize;
        to[..count].fill(0);
        let rest = self.bytes.get(self.at as usize..).unwrap_or_default();
        let known = rest.len().min(count);
        to[..known].copy_from_slice(&rest[..known]);
        self.at += count as u64;
        Ok(count)
    }
}

impl Seek for Long {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.at = match to {
            SeekFrom::Start(at) => at,
            SeekFrom::End(more) => self.length.saturating_add_signed(more),
            SeekFrom::Current(more) => self.at.saturating_add_signed(more),
        };
        Ok(self.at)
    }
}

#[test]
fn nothing_larger_than_64_megabytes_is_taken_into_the_memory() {
    const LARGEST: u32 = 64 << 20;
    let bytes = small().0.bytes();
    let read = |bytes: Vec<u8>| {
        let length = 3 * u64::from(LARGEST);
        movie::read(&mut Long {
            bytes,
            length,
            at: 0,
        })
    };
    let picture = |length: u32| {
        let mut bytes = bytes.clone();
        // One picture, whose length is that of all.
        set(&mut bytes, b"stsz", 1, length);
        set(&mut bytes, b"stsz", 2, 1);
        read(bytes)
    };
    assert_eq!(picture(LARGEST).unwrap().places[0].1, LARGEST as usize);
    assert!(picture(LARGEST + 1).is_err());
    let head = |length: u32| {
        let mut bytes = bytes.clone();
        let at = head_of(&bytes);
        bytes[at..at + 4].copy_from_slice(&(length + 8).to_be_bytes());
        read(bytes)
    };
    assert_eq!(head(LARGEST).unwrap().places.len(), 5);
    assert!(head(LARGEST + 1).is_err());
}

/// A damaged number must not take the memory of the whole computer.
#[test]
fn a_damaged_number_of_pictures_takes_no_memory() {
    const MOST: u32 = 1 << 22;
    let count = |count: u32| {
        let mut bytes = small().0.bytes();
        // All of them have a byte.
        set(&mut bytes, b"stsz", 1, 1);
        set(&mut bytes, b"stsz", 2, count);
        // And all of them are in the first chunk.
        set(&mut bytes, b"stsc", 3, count);
        let length = 2 * u64::from(MOST);
        movie::read(&mut Long {
            bytes,
            length,
            at: 0,
        })
    };
    assert_eq!(count(MOST).unwrap().places.len(), MOST as usize);
    assert!(count(MOST + 1).is_err());
}

/// Each of them takes its time, and a head has room for a million.
#[test]
fn only_the_first_tracks_are_tried() {
    let bytes = small().0.bytes();
    let (start, head) = bytes.split_at(head_of(&bytes));
    let track = &head[8..];
    // The same one without its clock.
    let mut broken = track.to_vec();
    let at = broken.windows(4).position(|name| name == b"mdhd").unwrap();
    broken[at] = b'x';
    let read = |count: usize| {
        let inside = [&broken.repeat(count)[..], track].concat();
        let length = (inside.len() as u32 + 8).to_be_bytes();
        let whole = [start, &length, b"moov", &inside].concat();
        movie::read(&mut Cursor::new(whole))
    };
    assert_eq!(read(7).unwrap().places.len(), 5);
    assert!(read(8).is_err());
}

#[test]
fn a_head_that_contradicts_itself_is_told() {
    let read = |change: &dyn Fn(&mut Vec<u8>)| {
        let mut bytes = small().0.bytes();
        change(&mut bytes);
        movie::read(&mut Cursor::new(bytes))
    };
    // Every picture is on for two parts of a second instead of one.
    assert_eq!(
        read(&|bytes| set(bytes, b"stts", 3, 2)).unwrap().seconds,
        0.4
    );
    let size = |size: [u32; 2]| {
        let mut film = small().0;
        film.size = size;
        movie::read(&mut Cursor::new(film.bytes()))
    };
    for (what, damaged) in [
        ("a chunk less", read(&|bytes| set(bytes, b"stco", 1, 2))),
        ("no pictures", read(&|bytes| set(bytes, b"stsz", 2, 0))),
        (
            "no pictures of one length",
            read(&|bytes| {
                set(bytes, b"stsz", 1, 9);
                set(bytes, b"stsz", 2, 0);
            }),
        ),
        ("no time", read(&|bytes| set(bytes, b"stts", 2, 0))),
        ("no clock", read(&|bytes| set(bytes, b"mdhd", 3, 0))),
        ("no width", size([0, 20])),
        ("no height", size([24, 0])),
    ] {
        assert!(damaged.is_err(), "{what}");
    }
}

#[test]
fn a_damaged_head_never_ends_the_program() {
    let bytes = small().0.bytes();
    let end = bytes.len() as u64;
    let head = head_of(&bytes);
    assert!(movie::read(&mut Cursor::new(&bytes)).is_ok());
    for at in (0..28).chain(head..bytes.len()) {
        assert!(
            movie::read(&mut Cursor::new(&bytes[..at])).is_err(),
            "cut at {at}"
        );
        for change in [1, 0x40, 0x80, 0xff] {
            let mut bytes = bytes.clone();
            bytes[at] ^= change;
            if let Ok(movie) = movie::read(&mut Cursor::new(bytes)) {
                let mut places = movie.places.iter();
                assert!(places.all(|(at, length)| at + *length as u64 <= end));
            }
        }
    }
}

/// Lines of black and white: seen from afar they are grey.
fn striped(name: &str, [width, height]: [u32; 2]) -> Temporary {
    let file = format!("film-source-{}-{name}.png", std::process::id());
    let file = Temporary(std::env::temp_dir().join(file));
    let line = |_, y: u32| image::Luma([if y.is_multiple_of(2) { 0 } else { 255 }]);
    let photo = image::GrayImage::from_fn(width, height, line);
    photo.save(&file.0).unwrap();
    file
}

/// Whoever draws waits while a photo goes to the graphics card, and its lines would flicker there.
#[test]
fn a_photo_has_no_more_points_than_the_canvas_needs() {
    let wall = [192, 108];
    for (name, size, canvas, expected) in [
        ("large", [480, 360], wall, [192, 144]),
        // It fills the canvas with its shorter side.
        ("wide", [432, 162], wall, [288, 108]),
        ("tall", [240, 300], wall, [192, 240]),
        ("low", [400, 90], wall, [400, 90]),
        ("fitting", [192, 108], wall, [192, 108]),
        // The same photo for a canvas of another form.
        ("for-a-strip", [480, 360], [258, 36], [258, 194]),
        ("whole", [480, 360], [u32::MAX; 2], [480, 360]),
    ] {
        let file = striped(name, size);
        let mut film = Film::open(&file.0, canvas).unwrap();
        assert_eq!(film.facts().size, expected, "{name}");
        let mut picture = Picture::default();
        film.read(0, &mut picture).unwrap();
        assert_eq!(picture.words.len() as u32, expected[0] * expected[1]);
        let bytes = picture.words[picture.words.len() / 2 + 7].to_le_bytes();
        if expected != size {
            assert!((64..192).contains(&bytes[0]), "{name}: {bytes:?}");
        }
        assert_eq!(bytes[3], 255, "{name}");
    }
}

/// A canvas without points is a window that is not open yet.
#[test]
fn a_photo_has_at_least_one_point_on_each_side() {
    let file = striped("no-canvas", [2, 80]);
    for (canvas, expected) in [([0, 0], [1, 1]), ([0, 10], [1, 10]), ([1, 0], [1, 40])] {
        let mut film = Film::open(&file.0, canvas).unwrap();
        let facts = film.facts();
        assert_eq!(facts.size, expected, "{canvas:?}");
        let mut picture = Picture::default();
        film.read(0, &mut picture).unwrap();
        assert_eq!(picture.words.len() as u32, expected[0] * expected[1]);
        assert_eq!(picture.small(facts, [4, 4]).rgb.len(), 4 * 4 * 3);
    }
}

/// A telephone writes its photos as it was held, and how to turn them beside.
#[test]
fn a_photo_is_turned_as_it_says() {
    use image::ImageEncoder;
    // Eight points wide and high for each, as a JPEG keeps them: red beside blue.
    let photo = image::RgbImage::from_fn(16, 8, |x, _| {
        image::Rgb(if x < 8 { [255, 0, 0] } else { [0, 0, 255] })
    });
    // TIFF, one entry, 0x112: turned to the right by a quarter.
    let exif = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
    let mut bytes = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 100);
    encoder.set_exif_metadata(exif.to_vec()).unwrap();
    encoder
        .write_image(&photo, 16, 8, image::ExtendedColorType::Rgb8)
        .unwrap();
    let path = std::env::temp_dir().join(format!("film-source-{}-held.jpg", std::process::id()));
    std::fs::write(&path, bytes).unwrap();
    let file = Temporary(path);
    let mut film = Film::open(&file.0, CANVAS).unwrap();
    assert_eq!(film.facts().size, [8, 16]);
    let mut picture = Picture::default();
    film.read(0, &mut picture).unwrap();
    let [top, bottom] = [4 * 8 + 4, 12 * 8 + 4].map(|at: usize| picture.words[at].to_le_bytes());
    assert!(top[0] > 200 && top[2] < 50, "{top:?}");
    assert!(bottom[2] > 200 && bottom[0] < 50, "{bottom:?}");
}

/// It can be large, and it is always the same.
#[test]
fn a_photo_that_plays_is_in_the_memory_once() {
    let file = striped("once", [48, 36]);
    let mut player = Player::open(&file.0, CANVAS).unwrap();
    until("it is never ready", || player.is_ready());
    assert!(player.go(0.0));
    for step in 1..100 {
        assert!(!player.go(f64::from(step)));
    }
    assert_eq!((player.missed(), player.trouble()), (0, None));
    assert_eq!(player.round(), 1);
}

#[test]
fn a_player_knows_the_canvas_of_a_photo() {
    let file = striped("played", [480, 360]);
    let mut player = Player::open(&file.0, [96, 54]).unwrap();
    until("it is never ready", || player.is_ready());
    assert_eq!(player.facts().unwrap().size, [96, 72]);
}

#[test]
fn a_photo_is_a_loop_of_one_picture() {
    let points = [[255, 0, 0, 255], [0, 128, 0, 64], [1, 2, 3, 0]];
    let folder = std::env::temp_dir();
    let path = folder.join(format!("film-source-{}-photo.PNG", std::process::id()));
    let photo = image::RgbaImage::from_raw(3, 1, points.concat()).unwrap();
    photo
        .save_with_format(&path, image::ImageFormat::Png)
        .unwrap();
    let file = Temporary(path);
    let mut film = Film::open(&file.0, CANVAS).unwrap();
    let facts = film.facts();
    assert_eq!((facts.size, facts.stored()), ([3, 1], [3, 1]));
    assert_eq!((facts.kind, facts.number(1e9)), (Kind::Plain, 0));
    let mut picture = Picture::default();
    film.read(7, &mut picture).unwrap();
    assert_eq!(picture.words, points.map(u32::from_le_bytes));
    std::fs::write(&file.0, "no photo").unwrap();
    let why = Film::open(&file.0, CANVAS).unwrap_err();
    assert!(why.contains("photo.PNG: "), "{why}");
}

fn until(what: &str, mut reached: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !reached() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// A loop of 100 pictures, ten in a second, each of a colour of its own.
fn hundred() -> Loop {
    let size = [16, 16];
    let picture = |number| plain(Kind::Bc1, &alike(size, number));
    Loop {
        size,
        rate: 10,
        pictures: (0..100).map(picture).collect(),
    }
}

fn number(player: &Player) -> Option<u32> {
    player.picture().map(|picture| picture.words[0] >> 16)
}

#[test]
fn a_loop_plays_by_the_time_and_goes_round() {
    let file = Temporary::new("plays", &hundred().bytes());
    let mut player = Player::open(&file.0, CANVAS).unwrap();
    until("it is never ready", || player.is_ready());
    assert_eq!(player.facts().unwrap().count, 100);
    assert_eq!(number(&player), None, "it has not started");
    assert!(player.go(0.0));
    assert_eq!(number(&player), Some(0));
    assert!(!player.go(0.05), "it is the same picture");
    for step in 1..=230 {
        // Nothing is late when the thread has the time to read.
        until("no picture comes", || {
            player.is_ready() && player.has_next()
        });
        assert!(player.go(f64::from(step) / 10.0 + 0.01));
        assert_eq!(number(&player), Some(step % 100));
    }
    assert_eq!((player.missed(), player.trouble()), (0, None));
}

#[test]
fn a_loop_that_plays_is_read_ahead() {
    let file = Temporary::new("ahead", &hundred().bytes());
    let ready = || {
        let mut player = Player::open(&file.0, CANVAS).unwrap();
        until("it is never ready", || player.is_ready());
        player
    };
    assert_eq!(ready().round(), 2, "one that waits costs little memory");
    let mut player = ready();
    // Also when it goes on: the pictures are not more and more.
    assert!(player.go(0.0));
    player.go(0.01);
    assert_eq!(player.round(), 5);
}

#[test]
fn a_loop_goes_on_after_a_jump() {
    let file = Temporary::new("jump", &hundred().bytes());
    let mut player = Player::open(&file.0, CANVAS).unwrap();
    until("it is never ready", || player.has_next());
    player.go(0.0);
    // Over far more than what is read ahead. Whether it comes in time is up to the disk.
    until("it never comes there", || {
        player.go(5.02);
        number(&player) == Some(50)
    });
    assert!(player.missed() <= 1, "one picture is counted once");
}

/// Plays so far that this picture is on, one after the other as they are drawn.
fn plays_to(player: &mut Player, last: u32) {
    until("it is never ready", || player.is_ready());
    for step in 0..=last {
        until("no picture comes", || {
            player.go(f64::from(step) / 10.0 + 0.01);
            number(player) == Some(step)
        });
    }
}

/// A scene begins again, or a film that was stopped at its end.
#[test]
fn a_loop_begins_again_when_the_time_does() {
    let file = Temporary::new("again", &hundred().bytes());
    let mut player = Player::open(&file.0, CANVAS).unwrap();
    plays_to(&mut player, 60);
    plays_to(&mut player, 12);
    // Also by a little: two pictures back are more than an uneven clock.
    player.go(1.01);
    until("it does not go back", || {
        player.go(1.01);
        number(&player) == Some(10)
    });
    // One picture back is a clock that is not even: nothing is read again for it.
    plays_to(&mut player, 12);
    assert!(!player.go(1.19));
    assert_eq!(number(&player), Some(12));
}

/// The time of a picture is rarely a number that a computer has, and just before the end may already
/// be the beginning.
#[test]
fn a_film_that_stops_has_its_last_picture_on() {
    for rate in [23.976, 24.0, 25.0, 29.97, 30.0, 50.0, 59.94, 60.0] {
        for count in (1..400).chain([107_892, 1 << 22]) {
            let facts = Facts {
                size: [16, 16],
                kind: Kind::Bc1,
                count,
                seconds: count as f64 / rate,
            };
            assert_eq!(facts.number(facts.last()), count as u64 - 1, "{rate}");
            assert!((facts.passed(count as u64 - 1, facts.last()) - 0.5).abs() < 1e-6);
        }
    }
    let file = Temporary::new("stops", &hundred().bytes());
    let mut player = Player::open(&file.0, CANVAS).unwrap();
    plays_to(&mut player, 99);
    let last = player.facts().unwrap().last();
    for seconds in [10.0, 11.0, 1000.0_f64] {
        assert!(!player.go(seconds.min(last)));
        assert_eq!(number(&player), Some(99));
    }
}

/// A disk that was away for a moment: the film goes on where it belongs, not minutes later.
#[test]
fn a_loop_goes_on_as_soon_as_its_file_can_be_read_again() {
    let bytes = hundred().bytes();
    let file = Temporary::new("away", &bytes);
    let mut player = Player::open(&file.0, CANVAS).unwrap();
    plays_to(&mut player, 10);
    std::fs::write(&file.0, &bytes[..10]).unwrap();
    until("the trouble is not told", || {
        player.go(2.01);
        player.trouble().is_some()
    });
    // It is drawn for as long as the disk is away.
    for _ in 0..2000 {
        player.go(2.01);
        std::thread::yield_now();
    }
    std::fs::write(&file.0, &bytes).unwrap();
    until("it does not go on", || {
        player.go(3.01);
        number(&player) == Some(30)
    });
}

#[test]
fn a_damaged_picture_leaves_the_one_before_it() {
    let mut film = hundred();
    film.pictures[1] = with_head(Kind::Bc1, false, &[1, 2, 3]);
    let file = Temporary::new("damaged", &film.bytes());
    let mut player = Player::open(&file.0, CANVAS).unwrap();
    plays_to(&mut player, 0);
    until("the trouble is not told", || {
        player.go(0.15);
        player.trouble().is_some()
    });
    assert!(player.trouble().unwrap().ends_with("picture 1 is damaged"));
    assert_eq!(number(&player), Some(0));
    until("it does not go on", || {
        player.go(0.25);
        number(&player) == Some(2)
    });
}

#[test]
fn a_loop_that_is_not_there_is_told() {
    let mut player = Player::open(
        &std::env::temp_dir().join("film-source-nowhere.mov"),
        CANVAS,
    )
    .unwrap();
    until("the trouble is not told", || {
        assert!(!player.go(1.0));
        player.trouble().is_some()
    });
    assert!(
        player
            .trouble()
            .unwrap()
            .contains("film-source-nowhere.mov")
    );
    assert!(!player.is_ready() && player.facts().is_none());
}

fn part(from: f64, to: impl Into<Option<f64>>) -> Part {
    Part {
        from,
        to: to.into(),
        order: Order::Forward,
    }
}

/// The pictures of a part of the loop of 100, ten in a second, and what is told of it.
fn of_hundred(file: &Temporary, part: Part) -> (Vec<u32>, Facts, Result<(), String>) {
    let mut film = Film::open(&file.0, CANVAS).unwrap();
    let told = film.only(part);
    let facts = film.facts();
    let mut picture = Picture::default();
    let pictures = (0..facts.count as u64).map(|number| {
        film.read(number, &mut picture).unwrap();
        picture.words[0] >> 16
    });
    (pictures.collect(), facts, told)
}

#[test]
fn a_part_of_a_film_is_a_film() {
    let file = Temporary::new("part", &hundred().bytes());
    for (from, to, first, count) in [
        (0.0, None, 0, 100),
        (0.0, Some(10.0), 0, 100),
        (2.0, Some(5.0), 20, 30),
        (9.7, None, 97, 3),
        // What is beyond the film is not there.
        (-3.0, Some(0.4), 0, 4),
        (9.0, Some(1e9), 90, 10),
        (f64::NEG_INFINITY, Some(f64::INFINITY), 0, 100),
        // Of a picture at its edge the larger half is in it or not.
        (2.04, Some(5.06), 20, 31),
        (2.06, Some(5.04), 21, 29),
        // Less than a picture is the one that it is in.
        (2.06, Some(2.09), 20, 1),
        (2.01, Some(2.04), 20, 1),
        (2.08, Some(2.14), 21, 1),
        (9.98, None, 99, 1),
        (-1.0, Some(0.01), 0, 1),
    ] {
        let (pictures, facts, told) = of_hundred(&file, part(from, to));
        let wanted: Vec<u32> = (first..first + count).collect();
        assert_eq!(pictures, wanted, "{from} {to:?}");
        assert_eq!(facts.count, count as usize, "{from} {to:?}");
        // Each picture is on as long as in the whole film.
        assert!((facts.seconds - f64::from(count) / 10.0).abs() < 1e-9);
        assert_eq!(told, Ok(()), "{from} {to:?}");
    }
    let whole = Film::open(&file.0, CANVAS).unwrap().facts();
    assert_eq!(
        of_hundred(&file, Part::default()).1,
        whole,
        "to the last bit"
    );
}

/// A time is rarely a number that a computer has: one that is meant as the start of a picture can
/// be a hair before it or behind it.
#[test]
fn a_part_has_the_pictures_it_is_said_with() {
    for rate in [23.976, 24.0, 25.0, 29.97, 30.0, 50.0, 59.94, 60.0] {
        for count in [2, 100, 107_892] {
            let film = Facts {
                size: [16, 16],
                kind: Kind::Bc1,
                count,
                seconds: count as f64 / rate,
            };
            for first in (0..count - 1).step_by(1 + count / 1000) {
                for hair in [-1e-9, 0.0, 1e-9] {
                    let [from, to] = [first, first + 2].map(|at| at as f64 / rate + hair);
                    let (pictures, told) = part(from, to).pictures(&film);
                    let said = format!("{rate} {count} {first} {hair}");
                    assert_eq!((pictures, told), (first..first + 2, Ok(())), "{said}");
                }
            }
        }
    }
}

#[test]
fn a_part_plays_backwards() {
    let file = Temporary::new("backwards", &hundred().bytes());
    let backwards = |part| Part {
        order: Order::Backward,
        ..part
    };
    let (pictures, facts, told) = of_hundred(&file, backwards(Part::default()));
    assert!(pictures.into_iter().eq((0..100).rev()));
    assert_eq!((facts.count, facts.seconds, told), (100, 10.0, Ok(())));
    let (pictures, ..) = of_hundred(&file, backwards(part(2.0, 5.0)));
    assert!(pictures.into_iter().eq((20..50).rev()));
    // And then it begins again.
    let mut film = Film::open(&file.0, CANVAS).unwrap();
    film.only(backwards(part(2.0, 5.0))).unwrap();
    let mut picture = Picture::default();
    for (number, wanted) in [(29, 20), (30, 49), (31, 48), (3_000_000_029, 20)] {
        film.read(number, &mut picture).unwrap();
        assert_eq!(picture.words[0] >> 16, wanted, "{number}");
    }
}

/// Neither end comes twice, not when it turns and not when it begins again.
#[test]
fn a_part_plays_there_and_back() {
    let file = Temporary::new("there-and-back", &hundred().bytes());
    let there_and_back = |part| Part {
        order: Order::ThereAndBack,
        ..part
    };
    let (pictures, facts, told) = of_hundred(&file, there_and_back(Part::default()));
    assert!(pictures.into_iter().eq((0..100).chain((1..99).rev())));
    assert_eq!((facts.count, told), (198, Ok(())));
    assert!((facts.seconds - 19.8).abs() < 1e-9);
    for (to, wanted) in [
        (2.4, &[20, 21, 22, 23, 22, 21][..]),
        (2.3, &[20, 21, 22, 21]),
        (2.2, &[20, 21]),
        (2.1, &[20]),
    ] {
        let (pictures, facts, _) = of_hundred(&file, there_and_back(part(2.0, to)));
        assert_eq!(pictures, wanted);
        assert!((facts.seconds - wanted.len() as f64 / 10.0).abs() < 1e-9);
    }
}

#[test]
fn where_nothing_of_a_film_is_the_nearest_picture_stands() {
    let file = Temporary::new("nothing", &hundred().bytes());
    for (from, to, nearest, why) in [
        (10.0, None, 99, "from 10 s to the end"),
        (12.0, Some(14.0), 99, "from 12 s to 14 s"),
        (f64::INFINITY, None, 99, "from inf s to the end"),
        (-4.0, Some(-2.0), 0, "from -4 s to -2 s"),
        (-4.0, Some(0.0), 0, "from -4 s to 0 s"),
        (5.0, Some(5.0), 50, "from 5 s to 5 s"),
        (5.0, Some(3.0), 50, "from 5 s to 3 s"),
        (f64::NAN, None, 0, "from NaN s to the end"),
        (5.0, Some(f64::NAN), 50, "from 5 s to NaN s"),
    ] {
        for order in [Order::Forward, Order::Backward, Order::ThereAndBack] {
            let part = Part {
                order,
                ..part(from, to)
            };
            let (pictures, facts, told) = of_hundred(&file, part);
            assert_eq!(pictures, [nearest], "{part:?}");
            assert!((facts.seconds - 0.1).abs() < 1e-9, "{part:?}");
            let wanted = format!("there is no picture in the part {why}: the film has 10 s");
            assert_eq!(told, Err(wanted));
        }
    }
}

/// It has one picture, and it is always on.
#[test]
fn a_part_of_a_photo_is_the_photo() {
    let file = striped("part", [48, 36]);
    let mut film = Film::open(&file.0, CANVAS).unwrap();
    let whole = film.facts();
    for part in [part(3.0, 5.0), part(5.0, 3.0), part(f64::NAN, None)] {
        let part = Part {
            order: Order::ThereAndBack,
            ..part
        };
        assert_eq!((film.only(part), film.facts()), (Ok(()), whole));
    }
}

/// It reads ahead over the seam, from behind and over the turn: nothing is late at any.
#[test]
fn a_part_goes_round_in_every_order() {
    let file = Temporary::new("round", &hundred().bytes());
    for (order, round) in [
        (Order::Forward, &[20, 21, 22, 23, 24, 25, 26][..]),
        (Order::Backward, &[26, 25, 24, 23, 22, 21, 20]),
        (
            Order::ThereAndBack,
            &[20, 21, 22, 23, 24, 25, 26, 25, 24, 23, 22, 21],
        ),
    ] {
        let part = Part {
            order,
            ..part(2.0, 2.7)
        };
        let mut player = Player::open_part(&file.0, CANVAS, part).unwrap();
        until("it is never ready", || player.is_ready());
        assert_eq!(player.facts().unwrap().count, round.len());
        for (step, wanted) in (0..30).zip(round.iter().cycle()) {
            until("no picture comes", || {
                player.is_ready() && (step == 0 || player.has_next())
            });
            assert!(player.go(f64::from(step) / 10.0 + 0.01));
            assert_eq!(number(&player), Some(*wanted), "{order:?} {step}");
        }
        assert_eq!((player.missed(), player.trouble()), (0, None));
    }
}

#[test]
fn a_part_with_nothing_in_it_is_told_by_the_player() {
    let file = Temporary::new("empty-part", &hundred().bytes());
    let mut player = Player::open_part(&file.0, CANVAS, part(12.0, 14.0)).unwrap();
    until("it is never ready", || player.is_ready());
    let why = player.trouble().unwrap().to_string();
    let name = file.0.display();
    assert_eq!(
        why,
        format!("{name}: there is no picture in the part from 12 s to 14 s: the film has 10 s")
    );
    player.go(0.0);
    assert_eq!(number(&player), Some(99));
    assert_eq!(player.trouble(), Some(&why[..]), "it stays");
}

/// The length of a film is such a number as well.
#[test]
fn a_part_from_the_end_of_a_film_has_nothing_in_it() {
    for rate in [23.976, 24.0, 25.0, 29.97, 30.0, 50.0, 59.94, 60.0] {
        for count in 1..2000 {
            let seconds = count as f64 / rate;
            let film = Facts {
                size: [16, 16],
                kind: Kind::Bc1,
                count,
                seconds,
            };
            let (pictures, told) = part(seconds, None).pictures(&film);
            assert_eq!(pictures, count - 1..count, "{rate} {count}");
            assert!(told.is_err(), "{rate} {count}");
        }
    }
}

#[test]
fn a_time_in_the_trouble_of_a_part_can_be_read() {
    let film = Facts {
        size: [16, 16],
        kind: Kind::Bc1,
        count: 250,
        seconds: 250.0 / 29.97,
    };
    let (_, told) = part(1e3 / 30.0, None).pictures(&film);
    let why = "there is no picture in the part from 33.333 s to the end: the film has 8.342 s";
    assert_eq!(told, Err(why.to_string()));
}

/// Somebody has to find it in the file.
#[test]
fn a_damaged_picture_of_a_part_has_its_number_in_the_film() {
    let mut film = hundred();
    film.pictures[23] = with_head(Kind::Bc1, false, &[1, 2, 3]);
    let file = Temporary::new("damaged-part", &film.bytes());
    let mut film = Film::open(&file.0, CANVAS).unwrap();
    film.only(Part {
        order: Order::Backward,
        ..part(2.0, 3.0)
    })
    .unwrap();
    let why = film.read(6, &mut Picture::default()).unwrap_err();
    assert_eq!(why, "picture 23 is damaged");
}
