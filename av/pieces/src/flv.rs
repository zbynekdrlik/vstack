//! A piece as bytes: an FLV file of its own. What is in the bodies of the tags nobody here looks at.

use std::iter;

use crate::Error;

/// The name, the version, that there are picture and sound, and how long this is. Then that before the
/// first tag there is none.
const FILE: [u8; 13] = [b'F', b'L', b'V', 1, 5, 0, 0, 0, 9, 0, 0, 0, 0];

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Sound = 8,
    Picture = 9,
}

/// A tag as it lies in the file.
pub(crate) struct Tag {
    pub(crate) at_ms: u32,
    bytes: Vec<u8>,
}

impl Tag {
    pub(crate) fn new(kind: Kind, at_ms: u32, body: &[u8]) -> Result<Self, Error> {
        let length = u32::try_from(body.len()).ok().filter(|it| it >> 24 == 0);
        let length = length.ok_or(Error::TooLong { at_ms })?;
        let [high, time @ ..] = at_ms.to_be_bytes();
        let mut bytes = Vec::with_capacity(body.len() + 15);
        bytes.push(kind as u8);
        bytes.extend(&length.to_be_bytes()[1..]);
        bytes.extend(time);
        bytes.extend([high, 0, 0, 0]);
        bytes.extend(body);
        bytes.extend((length + 11).to_be_bytes());
        Ok(Self { at_ms, bytes })
    }
}

/// What every piece of a broadcast begins with.
pub(crate) fn head(picture: &[u8], sound: &[u8]) -> Result<Vec<u8>, Error> {
    let picture = Tag::new(Kind::Picture, 0, picture)?;
    let sound = Tag::new(Kind::Sound, 0, sound)?;
    Ok([&FILE[..], &picture.bytes, &sound.bytes].concat())
}

/// The whole file, its tags in the order of their times and of two with the same one the picture first.
/// Both have to be in order already.
pub(crate) fn file(head: &[u8], pictures: &[Tag], sounds: &[Tag]) -> Vec<u8> {
    let tags = pictures.iter().chain(sounds);
    let mut file = Vec::with_capacity(head.len() + tags.map(|it| it.bytes.len()).sum::<usize>());
    file.extend(head);
    let mut sounds = sounds.iter().peekable();
    for picture in pictures {
        let before = iter::from_fn(|| sounds.next_if(|it| it.at_ms < picture.at_ms));
        for tag in before.chain([picture]) {
            file.extend(&tag.bytes);
        }
    }
    sounds.for_each(|tag| file.extend(&tag.bytes));
    file
}

/// Whether it is a picture that can be shown without the one before it.
pub(crate) fn is_key(body: &[u8]) -> bool {
    let is_picture = matches!(code(Kind::Picture, body), Some(1 | 3));
    is_picture && body.first().is_some_and(|first| first >> 4 & 7 == 1)
}

/// Whether it is no picture or sound but what the decoder has to know first.
pub(crate) fn is_header(kind: Kind, body: &[u8]) -> bool {
    code(kind, body) == Some(0)
}

/// What the body says that it is, when it can say it: 0 is a header, 1 and 3 are pictures. H.264, AAC, and
/// H.265 as some have put it there, have a byte for it. The newer form for other codecs, which a bit or a
/// format shows that was free, has it in the first one.
fn code(kind: Kind, body: &[u8]) -> Option<u8> {
    let first = *body.first()?;
    let (is_new, has_second) = match kind {
        Kind::Picture => (first & 0x80 != 0, matches!(first & 15, 7 | 12)),
        Kind::Sound => (first >> 4 == 9, first >> 4 == 10),
    };
    match is_new {
        true => Some(first & 15),
        false => body.get(1).copied().filter(|_| has_second),
    }
}
