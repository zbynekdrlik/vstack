//! What encoders give, and a look into a file.

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use recording_file::{Codec, Head, Sound};
use serde_json::Value;

pub const WIDTH: u32 = 320;
pub const HEIGHT: u32 = 180;
pub const RATE: usize = 30;
/// So many pictures has a stream, two seconds.
pub const PICTURES: usize = 2 * RATE;
/// So many samples has a packet of AAC.
pub const PACKET: usize = 1024;
pub const SECOND: i64 = 1_000_000_000;

/// A stream of pictures, one access unit after another, with a key picture every second.
pub struct Stream {
    pub codec: Codec,
    /// As ffprobe names the pixels and the profile.
    pub pixels: &'static str,
    pub profile: &'static str,
    ffmpeg: &'static str,
    units: OnceLock<Vec<Vec<u8>>>,
}

/// H.264 as streamer's encoder makes it, and in the profile that has no values in its record.
pub static H264: Stream = Stream::new(
    Codec::H264,
    ["yuv420p", "High"],
    "-c:v libx264 -preset veryfast -profile:v high -x264-params keyint=30:min-keyint=30:scenecut=0:bframes=0:aud=1:repeat-headers=1 -f h264",
);
pub static H264_BASELINE: Stream = Stream::new(
    Codec::H264,
    ["yuv420p", "Constrained Baseline"],
    "-c:v libx264 -preset ultrafast -profile:v baseline -x264-params keyint=30:min-keyint=30:scenecut=0:aud=1:repeat-headers=1 -f h264",
);
pub static H264_FULL: Stream = Stream::new(
    Codec::H264,
    ["yuv444p", "High 4:4:4 Predictive"],
    "-c:v libx264 -preset veryfast -x264-params keyint=30:min-keyint=30:scenecut=0:bframes=0:aud=1:repeat-headers=1 -f h264",
);
/// H.265 as vswitcher records the program and the cameras.
pub static H265: Stream = Stream::new(
    Codec::H265,
    ["yuv420p", "Main"],
    "-c:v libx265 -preset ultrafast -x265-params keyint=30:min-keyint=30:scenecut=0:bframes=0:aud=1:repeat-headers=1:log-level=none -f hevc",
);
pub static H265_FULL: Stream = Stream::new(
    Codec::H265,
    ["yuv444p", "Rext"],
    "-c:v libx265 -preset ultrafast -x265-params keyint=30:min-keyint=30:scenecut=0:bframes=0:aud=1:repeat-headers=1:log-level=none -f hevc",
);

impl Stream {
    const fn new(codec: Codec, is: [&'static str; 2], ffmpeg: &'static str) -> Self {
        let [pixels, profile] = is;
        Self {
            codec,
            pixels,
            profile,
            ffmpeg,
            units: OnceLock::new(),
        }
    }

    fn units(&self) -> &[Vec<u8>] {
        self.units.get_or_init(|| {
            let from = format!("-f lavfi -i testsrc2=size={WIDTH}x{HEIGHT}:rate={RATE}");
            let what = format!(
                "{from} -frames:v {PICTURES} -pix_fmt {} {}",
                self.pixels, self.ffmpeg
            );
            let stream = ffmpeg(&what);
            // Each picture begins with a unit that marks that.
            let mark: &[u8] = match self.codec {
                Codec::H264 => &[0, 0, 0, 1, 9],
                Codec::H265 => &[0, 0, 0, 1, 35 << 1],
            };
            let is_mark = |at: &usize| stream[*at..].starts_with(mark);
            let starts: Vec<_> = (0..stream.len()).filter(is_mark).collect();
            assert_eq!(starts.len(), PICTURES);
            let ends = starts.iter().skip(1).copied().chain([stream.len()]);
            let units = starts.iter().zip(ends);
            units.map(|(&s, e)| stream[s..e].to_vec()).collect()
        })
    }

    /// The access unit of the picture `n`, and whether a player can begin there. After the last one
    /// they come again.
    pub fn unit(&self, n: usize) -> (&[u8], bool) {
        (&self.units()[n % PICTURES], n.is_multiple_of(RATE))
    }

    pub fn head(&self, sound: Sound) -> Head {
        Head {
            codec: self.codec,
            width: WIDTH,
            height: HEIGHT,
            rate: (RATE as u32).try_into().unwrap(),
            sound,
            start_ns: 1_797_757_200 * SECOND,
            time_code: None,
        }
    }

    /// As ffmpeg calls it.
    pub fn format(&self) -> &'static str {
        match self.codec {
            Codec::H264 => "h264",
            Codec::H265 => "hevc",
        }
    }
}

/// The time of the picture `n`.
pub fn time(n: usize) -> i64 {
    n as i64 * SECOND / RATE as i64
}

/// Three seconds of noise in AAC, in packets without a header.
pub struct Aac {
    /// As ffmpeg gave it, each packet with a header (ADTS).
    pub stream: Vec<u8>,
    pub packets: Vec<Vec<u8>>,
}

pub fn aac() -> &'static Aac {
    static AAC: OnceLock<Aac> = OnceLock::new();
    AAC.get_or_init(|| {
        let from = "-f lavfi -i anoisesrc=sample_rate=48000:duration=3:seed=7:amplitude=0.3";
        // Without noise that the decoder makes up itself (PNS), which is another one each time.
        let how = "-ac 2 -c:a aac -aac_pns 0 -b:a 160k -f adts";
        let stream = ffmpeg(&format!("{from} {how}"));
        let (mut packets, mut rest) = (Vec::new(), &stream[..]);
        while let [0xff, 0xf1, _, a, b, c, _, ..] = *rest {
            let length = usize::from(a & 3) << 11 | usize::from(b) << 3 | usize::from(c >> 5);
            packets.push(rest[7..length].to_vec());
            rest = &rest[length..];
        }
        assert!(rest.is_empty() && packets.len() > 140);
        Aac { stream, packets }
    })
}

impl Aac {
    pub fn sound() -> Sound {
        let config = vec![0x11, 0x90];
        Sound::Aac { config }
    }

    /// The time of the packet `n`, when the encoder's first sample belongs to `from`. A decoder gives
    /// out each packet's sound with the next one, so the first packet is one from before.
    pub fn time(n: usize, from: i64) -> i64 {
        let samples = (n as i64 - 1) * PACKET as i64;
        from + samples * SECOND / 48_000
    }
}

fn ffmpeg(what: &str) -> Vec<u8> {
    let mut ffmpeg = Command::new("ffmpeg");
    let ffmpeg = ffmpeg.args(["-v", "error"]).args(what.split(' ')).arg("-");
    let made = ffmpeg.stdin(Stdio::null()).output();
    let made = made.expect("these tests need ffmpeg");
    let errors = String::from_utf8_lossy(&made.stderr);
    assert!(made.status.success() && errors.is_empty(), "{errors}");
    made.stdout
}

/// What ffmpeg makes of a file, without a complaint.
pub fn decode(file: &Path, how: &str) -> Vec<u8> {
    ffmpeg(&format!("-i {} {how}", file.to_str().unwrap()))
}

/// What a file is, as ffprobe says it without a complaint.
pub fn probe(file: &Path) -> Value {
    let (is, complaints) = look(file);
    assert_eq!(complaints, "");
    is
}

/// What a file is, and what ffprobe complains about.
pub fn look(file: &Path) -> (Value, String) {
    ask(file, "-show_format -show_streams -show_packets")
}

pub fn ask(file: &Path, what: &str) -> (Value, String) {
    let mut ffprobe = Command::new("ffprobe");
    let ffprobe = ffprobe.args(["-v", "error", "-of", "json"]);
    let said = ffprobe.args(what.split(' ')).arg(file).output();
    let said = said.expect("these tests need ffprobe");
    let complaints = String::from_utf8_lossy(&said.stderr).into_owned();
    (serde_json::from_slice(&said.stdout).unwrap(), complaints)
}

/// The packets of a track in ms, 0 for the pictures and 1 for the sound.
pub fn times(is: &Value, track: usize) -> Vec<i64> {
    let packets = is["packets"].as_array().unwrap().iter();
    let packets = packets.filter(|p| p["stream_index"] == track);
    packets.map(|p| p["pts"].as_i64().unwrap()).collect()
}
