//! H.264 from files, unit by unit, and what ffmpeg shows of it.

/// A stream, with what ffmpeg decodes from it.
pub struct Sample {
    pub units: Vec<Vec<u8>>,
    /// Of each picture in the order of showing.
    sums: Vec<u32>,
}

/// The sums that ffmpeg gives for the pictures of each file, in its order of showing:
/// `ffmpeg -i <file> -pix_fmt nv12 -fps_mode passthrough -f framecrc -`.
const FFMPEG: &str = include_str!("../data/ffmpeg.txt");

macro_rules! library {
    ($name:literal) => {
        Sample::new(
            $name,
            include_bytes!(concat!(
                "../../../../vendor/pixelforge/tests/data/",
                $name,
                ".264"
            )),
        )
    };
}

/// 320x240, 30 pictures. Only the first is a key picture, and each of the others is made from the
/// one before it.
pub fn chain() -> Sample {
    library!("zerolatency")
}

/// 642x362, 12 pictures, every sixth a key picture.
pub fn size() -> Sample {
    Sample::new("size", include_bytes!("../data/size.264"))
}

/// 320x240, 3 pictures, each of whole frames whose blocks can be in two fields.
pub fn interlaced() -> Sample {
    Sample::new("interlaced", include_bytes!("../data/interlaced.264"))
}

/// 320x240, the first 6 pictures of `base`. Every second one uses a picture parameter set of its own,
/// with another number and the same contents. Both are sent once, before the key picture.
pub fn two_picture_sets() -> Sample {
    Sample::new("two-pps", include_bytes!("../data/two-pps.264"))
}

/// Every kind of stream that the library has a sample of, all of 320x240 and 30 pictures.
pub fn all_kinds() -> [(&'static str, Sample); 8] {
    [
        ("zerolatency", chain()),
        ("base", library!("base")),
        ("bframes", library!("bframes")),
        ("bpyramid", library!("bpyramid")),
        ("bstrict", library!("bstrict")),
        ("multislice", library!("multislice")),
        ("novui", library!("novui")),
        ("novui_poc2", library!("novui_poc2")),
    ]
}

impl Sample {
    fn new(name: &str, file: &[u8]) -> Self {
        let mut lines = FFMPEG.lines().map(|line| line.split(' '));
        let mut line = lines
            .find(|line| line.clone().next() == Some(name))
            .expect("its sums");
        line.next();
        let sum = |text| u32::from_str_radix(text, 16).expect("a sum");
        Self {
            units: units(file),
            sums: line.map(sum).collect(),
        }
    }

    /// Whether these are the planes of picture `n`.
    pub fn is(&self, n: usize, planes: &[Vec<u8>; 2]) -> bool {
        // ffmpeg's Adler-32 begins with 0.
        let (mut a, mut b) = (0_u32, 0_u32);
        for byte in planes.iter().flatten() {
            a = (a + u32::from(*byte)) % 65521;
            b = (b + a) % 65521;
        }
        self.sums[n] == b << 16 | a
    }
}

/// The access units of a stream in Annex B.
pub fn units(stream: &[u8]) -> Vec<Vec<u8>> {
    let starts: Vec<usize> = (0..stream.len().saturating_sub(3))
        .filter(|&i| stream[i..i + 3] == [0, 0, 1])
        .collect();
    let ends = starts.iter().skip(1).copied().chain([stream.len()]);
    let mut units: Vec<Vec<u8>> = Vec::new();
    let mut has_picture = true;
    for (start, end) in starts.iter().zip(ends) {
        let nal = &stream[*start..end];
        let (kind, first_slice) = (nal[3] & 0x1f, nal.get(4).is_some_and(|b| b & 0x80 != 0));
        let of_picture = matches!(kind, 1 | 5);
        // Parameter sets and the like, or the first slice of a picture, after another picture.
        if has_picture && (!of_picture || first_slice) {
            units.push(Vec::new());
            has_picture = false;
        }
        has_picture |= of_picture;
        units.last_mut().expect("begun").extend(nal);
    }
    units
}
