//! A broadcast made up of bytes that mean nothing: 30 pictures a second, a key picture every two seconds
//! and sound of 1024 samples. restreamer's own code was given the same one, see `golden`.

/// What a decoder has to know first, as bodies of tags.
pub const PICTURE_HEADER: &[u8] = &[0x17, 0, 0, 0, 0, 1, 0x64, 0, 0x33, 0xff, 0xe1];
pub const SOUND_HEADER: &[u8] = &[0xaf, 0, 0x11, 0x90];

/// Pictures in two seconds.
pub const PICTURES: u64 = 60;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tag {
    /// A key picture, with which the piece of this number begins, counted from 0.
    Piece(u64, u32, Vec<u8>),
    Picture(u32, Vec<u8>),
    Sound(u32, Vec<u8>),
}

impl Tag {
    pub fn at_ms(&self) -> u32 {
        match self {
            Self::Piece(_, at_ms, _) | Self::Picture(at_ms, _) | Self::Sound(at_ms, _) => *at_ms,
        }
    }

    pub fn is_sound(&self) -> bool {
        matches!(self, Self::Sound(..))
    }
}

/// The picture of a slot, as a tag.
fn picture(slot: u64) -> Tag {
    let at_ms = ((slot * 1000 + 15) / 30) as u32;
    let is_key = slot.is_multiple_of(PICTURES);
    // One that needs the third byte of the length.
    let long = if slot == PICTURES { 70_000 } else { 0 };
    let length = 40 + slot as usize % 300 + long;
    let mut body = vec![if is_key { 0x17 } else { 0x27 }, 1, 0, 0, 0];
    body.extend((0..length).map(|at| (slot as usize * 7 + at) as u8));
    if is_key {
        Tag::Piece(slot / PICTURES, at_ms, body)
    } else {
        Tag::Picture(at_ms, body)
    }
}

/// The sound with this number, as a tag.
fn sound(number: u64) -> Tag {
    let at_ms = ((number * 1024 + 24) / 48) as u32;
    let body = (0..20 + number % 9).map(|at| (number * 3 + at) as u8);
    Tag::Sound(at_ms, [0xaf, 1].into_iter().chain(body).collect())
}

/// Some pieces in the order of their times, of two tags with one time the picture first.
pub fn pieces(numbers: impl IntoIterator<Item = u64>) -> Vec<Tag> {
    let mut all = Vec::new();
    for piece in numbers {
        let (from, to) = (piece * 2000, (piece + 1) * 2000);
        let slots = piece * PICTURES..(piece + 1) * PICTURES;
        all.extend(slots.map(picture));
        let sounds = from * 48 / 1024..=to * 48 / 1024 + 1;
        let is_in = |tag: &Tag| (from..to).contains(&u64::from(tag.at_ms()));
        all.extend(sounds.map(sound).filter(is_in));
    }
    all.sort_by_key(|tag| (tag.at_ms(), tag.is_sound()));
    all
}
