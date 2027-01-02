//! A loop that is open: its pictures, each read and unpacked when it is asked for.

use crate::movie::{self, Movie};
use crate::unpack::{bc1, bc3};
use image::{DynamicImage, ImageDecoder, metadata::Orientation};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::Path;

/// What stands before the packed words of a picture.
const HEAD: usize = 12;
/// A graphics card of today has no larger texture.
const WIDEST: u32 = 8192;

/// How the graphics card reads the blocks of 4 x 4 points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Two words a block.
    Bc1,
    /// Four words a block, two of them for the transparency.
    Bc3,
    /// No blocks: a word is a point, with 8 bits for red, green, blue and the transparency.
    Plain,
}

impl Kind {
    fn of(head: &[u8]) -> Option<Kind> {
        match head.get(..4)? {
            b"1TXD" => Some(Kind::Bc1),
            b"5TXD" => Some(Kind::Bc3),
            _ => None,
        }
    }

    /// Points on a side of a block.
    pub fn side(self) -> u32 {
        match self {
            Kind::Bc1 | Kind::Bc3 => 4,
            Kind::Plain => 1,
        }
    }

    /// Words of 32 bits in a block.
    pub fn words(self) -> usize {
        match self {
            Kind::Plain => 1,
            Kind::Bc1 => 2,
            Kind::Bc3 => 4,
        }
    }
}

/// What one has to know of a loop to show it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Facts {
    /// Width and height of the picture.
    pub size: [u32; 2],
    pub kind: Kind,
    /// How many pictures come until it begins again; at least one.
    pub count: usize,
    /// How long it takes until it begins again.
    pub seconds: f64,
}

impl Facts {
    /// Width and height as they are stored: in blocks, a whole number of sixteen points. What is
    /// beyond the picture is not to be shown.
    pub fn stored(&self) -> [u32; 2] {
        match self.kind {
            Kind::Plain => self.size,
            Kind::Bc1 | Kind::Bc3 => self.size.map(|size| size.next_multiple_of(16)),
        }
    }

    /// The picture that is on so long after the start; they go on counting when it begins again.
    pub fn number(&self, seconds: f64) -> u64 {
        self.along(seconds) as u64
    }

    /// A time at which the last picture is on. A film that stops at its end instead of beginning
    /// again is never given a later one.
    pub fn last(&self) -> f64 {
        (self.count as f64 - 0.5) * self.seconds / self.count as f64
    }

    /// How much of the time of a picture has passed, from 0 to 1.
    pub(crate) fn passed(&self, number: u64, seconds: f64) -> f64 {
        (self.along(seconds) - number as f64).clamp(0.0, 1.0)
    }

    fn along(&self, seconds: f64) -> f64 {
        seconds.max(0.0) * self.count as f64 / self.seconds
    }
}

/// A part of a film, and the way in which it plays. Without anything said it is all of the film.
///
/// It always has a picture: the one in its middle when it is shorter than a half of one, and the
/// nearest one when nothing of the film lies in it, because it is before the film or behind it, ends
/// before it begins, or has no numbers.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Part {
    /// Where it begins, in seconds from the start of the film. A picture of which the larger half
    /// lies in the part belongs to it.
    pub from: f64,
    /// Where it ends, from the start of the film as well. Without it that is the end of the film.
    pub to: Option<f64>,
    pub order: Order,
}

/// The order in which the pictures of a part come.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Order {
    /// As in the film.
    #[default]
    Forward,
    /// The last one first.
    Backward,
    /// Forward and then back. Neither end comes twice: four pictures are 0 1 2 3 2 1, and then it
    /// begins again. So at [`Facts::last`] it is one picture before its start.
    ThereAndBack,
}

impl Order {
    /// How many pictures come until so many begin again.
    fn count(self, pictures: usize) -> usize {
        match self {
            Order::ThereAndBack if pictures > 1 => 2 * pictures - 2,
            _ => pictures,
        }
    }

    /// Which of so many pictures comes at a place of the round.
    fn at(self, place: usize, pictures: usize) -> usize {
        match self {
            Order::Forward => place,
            Order::Backward => pictures - 1 - place,
            Order::ThereAndBack => place.min(self.count(pictures) - place),
        }
    }
}

impl Part {
    /// Which pictures of a film lie in it; at least one. When there is none it is the nearest, and
    /// this is told.
    pub(crate) fn pictures(&self, film: &Facts) -> (Range<usize>, Result<(), String>) {
        let all = film.count as f64;
        let end = self.to.unwrap_or(f64::INFINITY);
        // Also when one of them is no number.
        let has_some = self.from < end && self.from < film.seconds && end > 0.0;
        let [from, to] = [self.from, end].map(|at| at * all / film.seconds);
        let [first, behind] = [from, to].map(|at| (at.round() as usize).min(film.count));
        if has_some && first < behind {
            return (first..behind, Ok(()));
        }
        // So short a part is the picture in which its middle lies.
        let at = if has_some {
            (from.max(0.0) + to.min(all)) / 2.0
        } else {
            from
        };
        let nearest = (at as usize).min(film.count - 1);
        let told = if has_some {
            Ok(())
        } else {
            let short = |seconds: f64| (seconds * 1e3).round() / 1e3;
            let end = self.to.map(|to| format!("{} s", short(to)));
            Err(format!(
                "there is no picture in the part from {} s to {}: the film has {} s",
                short(self.from),
                end.as_deref().unwrap_or("the end"),
                short(film.seconds),
            ))
        };
        (nearest..nearest + 1, told)
    }
}

/// The blocks of one picture, line by line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Picture {
    pub words: Vec<u32>,
}

/// An open file.
#[derive(Debug)]
pub enum Film {
    Loop(Loop),
    /// A photo: a loop of one picture that never ends.
    Photo(Facts, Vec<u32>),
}

impl Film {
    /// Opens a film or a photo for a canvas of so many points, width and height. A photo that has
    /// more than it needs to fill the canvas is made smaller: the drawing waits while a picture
    /// goes to the graphics card, and fine lines would flicker. Who shows only a part of it, larger,
    /// says a larger canvas. A film always comes as it is.
    ///
    /// Neither may have more than 8192 points on a side.
    pub fn open(path: &Path, canvas: [u32; 2]) -> Result<Film, String> {
        let film = if is_photo(path) {
            photo(path, canvas)
        } else {
            Loop::open(path).map(Film::Loop)
        };
        film.map_err(|e| format!("{}: {e}", path.display()))
    }

    /// From now on it is only this part of the film, with the facts and the numbers of the part.
    /// When nothing of the film lies in it, it is the nearest picture, and this is told. A photo is
    /// one picture that is always on, so each part of it is the photo.
    pub(crate) fn only(&mut self, part: Part) -> Result<(), String> {
        let Film::Loop(one) = self else {
            return Ok(());
        };
        let (pictures, told) = part.pictures(&one.facts);
        let count = part.order.count(pictures.len());
        // A picture is on for as long as before.
        one.facts.seconds *= count as f64 / one.facts.count as f64;
        one.facts.count = count;
        one.pictures = pictures;
        one.order = part.order;
        told
    }

    pub fn facts(&self) -> Facts {
        match self {
            Film::Loop(one) => one.facts,
            Film::Photo(facts, _) => *facts,
        }
    }

    /// Reads a picture into the place of an older one. After the last one it begins again.
    pub fn read(&mut self, number: u64, picture: &mut Picture) -> Result<(), String> {
        match self {
            Film::Loop(one) => one.read(number, picture),
            Film::Photo(_, words) => {
                picture.words.clone_from(words);
                Ok(())
            }
        }
    }
}

/// Whether the name says that a file is a photo.
pub fn is_photo(path: &Path) -> bool {
    let end = path.extension().unwrap_or_default().to_ascii_lowercase();
    ["jpg", "jpeg", "png"].iter().any(|photo| end == *photo)
}

/// The size in which a photo still fills the canvas with all its points.
fn enough([width, height]: [u32; 2], canvas: [u32; 2]) -> [u32; 2] {
    let of = |points: u32, canvas: u32| f64::from(canvas) / f64::from(points);
    let scale = of(width, canvas[0]).max(of(height, canvas[1])).min(1.0);
    [width, height].map(|points| ((f64::from(points) * scale).round() as u32).max(1))
}

fn photo(path: &Path, canvas: [u32; 2]) -> Result<Film, String> {
    let mut reader = image::ImageReader::open(path).map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(WIDEST);
    limits.max_image_height = Some(WIDEST);
    reader.limits(limits.clone());
    let reader = reader.with_guessed_format().map_err(|e| e.to_string())?;
    let told = |e: image::ImageError| e.to_string();
    let mut decoder = reader.into_decoder().map_err(told)?;
    // A telephone writes beside the photo how it was held.
    let held = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    limits.reserve(decoder.total_bytes()).map_err(told)?;
    let mut photo = DynamicImage::from_decoder(decoder).map_err(told)?;
    photo.apply_orientation(held);
    let mut photo = photo.into_rgba8();
    let size = [photo.width(), photo.height()];
    let [width, height] = enough(size, canvas);
    if [width, height] != size {
        photo = image::imageops::thumbnail(&photo, width, height);
    }
    let facts = Facts {
        size: [photo.width(), photo.height()],
        kind: Kind::Plain,
        count: 1,
        seconds: f64::INFINITY,
    };
    let words = photo.as_raw().as_chunks().0.iter();
    let words = words.map(|point| u32::from_le_bytes(*point)).collect();
    Ok(Film::Photo(facts, words))
}

/// A file with pictures in the codec DXV3.
#[derive(Debug)]
pub struct Loop {
    file: File,
    /// Those of all pictures of the file.
    places: Vec<(u64, usize)>,
    /// The ones that it has, and how they come.
    pictures: Range<usize>,
    order: Order,
    /// Of a round of these pictures.
    facts: Facts,
    packed: Vec<u8>,
}

impl Loop {
    fn open(path: &Path) -> Result<Loop, String> {
        let mut file = File::open(path).map_err(|e| e.to_string())?;
        let Movie {
            size,
            seconds,
            places,
        } = movie::read(&mut file)?;
        if size.iter().any(|size| *size > WIDEST) {
            let [width, height] = size;
            return Err(format!("{width} x {height} points are too many"));
        }
        let facts = Facts {
            size,
            kind: Kind::Bc1,
            count: places.len(),
            seconds,
        };
        let mut film = Loop {
            file,
            pictures: 0..places.len(),
            order: Order::Forward,
            places,
            facts,
            packed: Vec::new(),
        };
        film.load(0)?;
        film.facts.kind =
            Kind::of(&film.packed).ok_or("its pictures are packed in a way nobody here knows")?;
        Ok(film)
    }

    fn read(&mut self, number: u64, picture: &mut Picture) -> Result<(), String> {
        let place = (number % self.facts.count as u64) as usize;
        let number = self.pictures.start + self.order.at(place, self.pictures.len());
        self.load(number)?;
        let broken = || format!("picture {number} is damaged");
        let kind = Kind::of(&self.packed).filter(|kind| *kind == self.facts.kind);
        let kind = kind.ok_or_else(broken)?;
        let [width, height] = self.facts.stored().map(|size| size as usize / 4);
        picture.words.resize(width * height * kind.words(), 0);
        let head = &self.packed[..HEAD.min(self.packed.len())];
        let packed = &self.packed[head.len()..];
        // One that would not get shorter is stored as it is.
        if head.get(6).is_some_and(|plain| *plain != 0) {
            let words = packed.as_chunks().0;
            if words.len() < picture.words.len() {
                return Err(broken());
            }
            for (word, bytes) in picture.words.iter_mut().zip(words) {
                *word = u32::from_le_bytes(*bytes);
            }
            return Ok(());
        }
        let unpacked = match kind {
            Kind::Bc1 => bc1(packed, &mut picture.words),
            _ => bc3(packed, &mut picture.words),
        };
        unpacked.map_err(|_| broken())
    }

    fn load(&mut self, number: usize) -> Result<(), String> {
        let (at, length) = self.places[number];
        self.packed.resize(length, 0);
        let read = self.file.seek(SeekFrom::Start(at));
        let read = read.and_then(|_| self.file.read_exact(&mut self.packed));
        read.map_err(|e| e.to_string())
    }
}
