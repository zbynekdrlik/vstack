//! Writes a loop, so that tests need no file of anybody.

use crate::Kind;
use std::io::Write;
use std::path::Path;

/// A loop to be written. Every picture stands here as in the file, see [`plain`].
#[derive(Debug, Clone)]
pub struct Loop {
    pub size: [u32; 2],
    /// Pictures in a second.
    pub rate: u32,
    pub pictures: Vec<Vec<u8>>,
}

/// A picture that is not packed.
pub fn plain(kind: Kind, words: &[u32]) -> Vec<u8> {
    let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    with_head(kind, true, &bytes)
}

/// The bytes of a picture behind their head.
pub fn with_head(kind: Kind, is_plain: bool, bytes: &[u8]) -> Vec<u8> {
    let name = match kind {
        Kind::Bc1 => b"1TXD",
        _ => b"5TXD",
    };
    let length = (bytes.len() as u32).to_le_bytes();
    [&name[..], &[4, 0, u8::from(is_plain), 0], &length, bytes].concat()
}

/// A whole picture of one colour: red, green and blue of 5, 6 and 5 bits.
pub fn alike(size: [u32; 2], colour: u16) -> Vec<u32> {
    let blocks = size.map(|size| size.next_multiple_of(16) as usize / 4);
    let colour = u32::from(colour);
    [colour << 16 | colour, 0].repeat(blocks[0] * blocks[1])
}

impl Loop {
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        std::fs::File::create(path)?.write_all(&self.bytes())
    }

    /// A QuickTime file with the pictures before the head, two of them in a chunk.
    pub fn bytes(&self) -> Vec<u8> {
        let start = named(b"ftyp", b"qt  \0\0\0\0qt  ");
        let pictures = self.pictures.concat();
        let first = start.len() as u32 + 8;
        let mut at = first;
        let mut chunks = Vec::new();
        for pair in self.pictures.chunks(2) {
            chunks.push(vec![at]);
            at += pair.iter().map(|picture| picture.len() as u32).sum::<u32>();
        }
        let count = self.pictures.len() as u32;
        let lengths: Vec<_> = self.pictures.iter().map(|p| vec![p.len() as u32]).collect();
        let mut groups = vec![vec![1, 2, 1]];
        if !count.is_multiple_of(2) {
            groups.push(vec![chunks.len() as u32, 1, 1]);
        }
        let [width, height] = self.size;
        let mut entry = [&b"DXD3"[..], &[0; 24]].concat();
        entry.extend((width as u16).to_be_bytes());
        entry.extend((height as u16).to_be_bytes());
        entry.extend([0; 50]);
        let entry = [&(entry.len() as u32 + 4).to_be_bytes()[..], &entry].concat();
        let tables = [
            named(b"stsd", &[&words(&[0, 1])[..], &entry].concat()),
            named(b"stts", &words(&[0, 1, count, 1])),
            named(b"stsc", &table(&groups)),
            named(
                b"stsz",
                &[words(&[0, 0]), table(&lengths)[4..].to_vec()].concat(),
            ),
            named(b"stco", &table(&chunks)),
        ];
        let video = named(b"minf", &named(b"stbl", &tables.concat()));
        let clock = named(b"mdhd", &words(&[0, 0, 0, self.rate, count, 0]));
        let track = named(b"trak", &named(b"mdia", &[clock, video].concat()));
        let sound = named(b"trak", &named(b"mdia", b""));
        let head = named(b"moov", &[sound, track].concat());
        [start, named(b"mdat", &pictures), head].concat()
    }
}

fn named(name: &[u8; 4], inside: &[u8]) -> Vec<u8> {
    [&(inside.len() as u32 + 8).to_be_bytes(), &name[..], inside].concat()
}

fn words(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_be_bytes()).collect()
}

/// Version, count and the entries.
fn table(entries: &[Vec<u32>]) -> Vec<u8> {
    [&[0, entries.len() as u32][..], &entries.concat()]
        .iter()
        .flat_map(|part| words(part))
        .collect()
}
