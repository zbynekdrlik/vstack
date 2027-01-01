//! The head of a QuickTime file: where its pictures are. Only what a loop needs, and nothing in a
//! damaged file may end the program: it draws for an audience.

use std::io::{Read, Seek, SeekFrom};

/// More than the head of an hour of video has, and as much as a picture of the largest texture.
const LARGEST: u64 = 64 * 1024 * 1024;
/// Pictures of 19 hours, at 60 a second. Where one length is for all of them, only the size of the
/// file limits their number otherwise; a list of the lengths is as long as the head allows.
const MOST: u32 = 1 << 22;
/// A loop has one track in the codec. So many are tried when the first ones are damaged.
const TRACKS: usize = 8;
/// The name of DXV3 in the file.
const CODEC: &[u8] = b"DXD3";

/// Where the pictures are.
#[derive(Debug, Clone, PartialEq)]
pub struct Movie {
    pub size: [u32; 2],
    pub seconds: f64,
    /// The place and the length of every picture in the file.
    pub places: Vec<(u64, usize)>,
}

/// Why it is not a loop for here.
type Why = &'static str;

const CUT: Why = "the file is damaged or was not copied whole";

/// Numbers one after another; behind the end there are none.
#[derive(Clone, Copy)]
struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn skip(self, count: usize) -> Bytes<'a> {
        Bytes(self.0.get(count..).unwrap_or_default())
    }

    fn take<const N: usize>(&mut self) -> Result<[u8; N], Why> {
        let (taken, rest) = self.0.split_first_chunk().ok_or(CUT)?;
        self.0 = rest;
        Ok(*taken)
    }

    fn short(&mut self) -> Result<u32, Why> {
        self.take().map(u16::from_be_bytes).map(u32::from)
    }

    fn word(&mut self) -> Result<u32, Why> {
        self.take().map(u32::from_be_bytes)
    }

    fn long(&mut self) -> Result<u64, Why> {
        self.take().map(u64::from_be_bytes)
    }

    /// The inside of the first box with this name.
    fn inside(self, name: &[u8; 4]) -> Result<Bytes<'a>, Why> {
        let mut found = self.boxes().filter(|(one, _)| one == name);
        found.next().map(|(_, inside)| inside).ok_or(CUT)
    }

    fn boxes(self) -> impl Iterator<Item = ([u8; 4], Bytes<'a>)> {
        let mut rest = self;
        std::iter::from_fn(move || {
            let mut head = rest;
            let length = head.word().ok()? as usize;
            let name = head.take().ok()?;
            let inside = rest.0.get(8..length)?;
            rest = rest.skip(length);
            Some((name, Bytes(inside)))
        })
    }

    /// A table: so many entries follow their number.
    fn table<T>(
        mut self,
        mut entry: impl FnMut(&mut Bytes<'a>) -> Result<T, Why>,
    ) -> Result<Vec<T>, Why> {
        let count = self.word()?;
        (0..count).map(|_| entry(&mut self)).collect()
    }
}

/// Reads the head of the file, wherever it stands.
pub fn read(file: &mut (impl Read + Seek)) -> Result<Movie, String> {
    let told = |e: std::io::Error| e.to_string();
    let end = file.seek(SeekFrom::End(0)).map_err(told)?;
    let mut at = 0_u64;
    loop {
        file.seek(SeekFrom::Start(at)).map_err(told)?;
        let mut head = Vec::new();
        let mut start = file.by_ref().take(16);
        start.read_to_end(&mut head).map_err(told)?;
        // Behind the end of the file there is nothing.
        if head.is_empty() {
            return Err(CUT.into());
        }
        let mut bytes = Bytes(&head);
        let short = u64::from(bytes.word()?);
        let name: [u8; 4] = bytes.take()?;
        let (length, head) = match short {
            // The last box goes to the end of the file.
            0 => (end.checked_sub(at).ok_or(CUT)?, 8),
            1 => (bytes.long()?, 16),
            _ => (short, 8),
        };
        if length < head {
            return Err(CUT.into());
        }
        if &name == b"moov" {
            let inside = length - head;
            if inside > LARGEST || at + length > end {
                return Err(CUT.into());
            }
            file.seek(SeekFrom::Start(at + head)).map_err(told)?;
            let mut bytes = vec![0; inside as usize];
            file.read_exact(&mut bytes).map_err(told)?;
            return Ok(movie(Bytes(&bytes), end)?);
        }
        at = at.checked_add(length).ok_or(CUT)?;
    }
}

fn movie(inside: Bytes, end: u64) -> Result<Movie, Why> {
    let tracks = inside.boxes().filter(|(name, _)| name == b"trak");
    let mut why = "there is no video in the DXV3 codec in it";
    // Sound and time codes have tracks as well.
    let films = tracks.filter_map(|(_, track)| {
        let media = track.inside(b"mdia").ok()?;
        let table = media.inside(b"minf").ok()?.inside(b"stbl").ok()?;
        Some((media, table, size(table)?))
    });
    for (media, table, size) in films.take(TRACKS) {
        match pictures(media, table, size, end) {
            Ok(movie) => return Ok(movie),
            Err(this) => why = this,
        }
    }
    Err(why)
}

/// Width and height when the track is DXV3.
fn size(table: Bytes) -> Option<[u32; 2]> {
    // Version and count, then the first entry: its length and its name.
    let entry = table.inside(b"stsd").ok()?.skip(8);
    if entry.skip(4).0.get(..4) != Some(CODEC) {
        return None;
    }
    let mut size = entry.skip(32);
    Some([size.short().ok()?, size.short().ok()?])
}

/// Whether so many pictures of one length cannot be in a file that ends there. A damaged number
/// would take all of the memory.
fn is_beyond(end: u64, count: u32, length: u32) -> bool {
    u64::from(count) * u64::from(length) > end
}

/// Where a picture ends that can be in a file which ends at `end`.
fn behind(at: u64, length: u32, end: u64) -> Option<u64> {
    let length = u64::from(length);
    let next = at.checked_add(length)?;
    (next <= end && length <= LARGEST).then_some(next)
}

fn pictures(media: Bytes, table: Bytes, size: [u32; 2], end: u64) -> Result<Movie, Why> {
    // Every table begins with its version.
    let of = |name| table.inside(name).map(|table| table.skip(4));
    let mut lengths = of(b"stsz")?;
    let same = lengths.word()?;
    let lengths: Vec<u32> = match same {
        0 => lengths.table(Bytes::word)?,
        same => {
            let count = lengths.word()?;
            if count > MOST || is_beyond(end, count, same) {
                return Err(CUT);
            }
            vec![same; count as usize]
        }
    };
    let chunks: Vec<u64> = match of(b"co64") {
        Ok(chunks) => chunks.table(Bytes::long)?,
        Err(_) => of(b"stco")?.table(|entry| entry.word().map(u64::from))?,
    };
    // From this chunk on, so many pictures are in every one.
    let groups = of(b"stsc")?.table(|entry| Ok([entry.word()?, entry.word()?, entry.word()?]))?;
    let mut places = Vec::with_capacity(lengths.len());
    let mut rest = lengths.iter();
    for (number, chunk) in (1..).zip(&chunks) {
        let known = groups.partition_point(|[from, ..]| *from <= number);
        let [_, count, _] = groups[known.checked_sub(1).ok_or(CUT)?];
        let mut at = *chunk;
        for length in rest.by_ref().take(count as usize) {
            let next = behind(at, *length, end).ok_or(CUT)?;
            places.push((at, *length as usize));
            at = next;
        }
    }
    if places.is_empty() || places.len() != lengths.len() {
        return Err(CUT);
    }
    let mut head = media.inside(b"mdhd")?;
    let [version, ..] = head.take::<4>()?;
    let mut head = head.skip(if version == 1 { 16 } else { 8 });
    let second = f64::from(head.word()?);
    let lasts = of(b"stts")?.table(|entry| Ok((entry.word()?, entry.word()?)))?;
    let lasts = lasts
        .iter()
        .map(|(count, one)| f64::from(*count) * f64::from(*one));
    let seconds = lasts.sum::<f64>() / second;
    if !(seconds.is_finite() && seconds > 0.0) || size.contains(&0) {
        return Err(CUT);
    }
    Ok(Movie {
        size,
        seconds,
        places,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_of_one_length_have_to_be_in_the_file() {
        assert!(!is_beyond(15, 3, 5));
        assert!(is_beyond(14, 3, 5));
        assert!(is_beyond(u64::from(u32::MAX), u32::MAX, u32::MAX));
    }

    #[test]
    fn a_picture_ends_at_the_latest_with_the_file() {
        assert_eq!(behind(10, 5, 15), Some(15));
        assert_eq!(behind(10, 5, 14), None);
        assert_eq!(behind(u64::MAX, 1, u64::MAX), None);
        let largest = u32::try_from(LARGEST).unwrap();
        assert_eq!(behind(0, largest, u64::MAX), Some(LARGEST));
        assert_eq!(behind(0, largest + 1, u64::MAX), None);
    }
}
