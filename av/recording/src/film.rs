//! The file: Matroska with one track of pictures and one of sound.

use std::io::{Seek, Write};
use std::num::NonZeroU32;

use oxideav_core::{
    CodecId, CodecParameters, Muxer, Packet, Rational, SampleFormat, StreamInfo, TimeBase,
};
use oxideav_mkv::demux::{ColourRange, MatrixCoefficients, Primaries, TransferCharacteristics};
use oxideav_mkv::mux::{MkvMuxer, MkvTag, MkvTrackTiming, MkvVideoColour};

use crate::{h264, h265, units, Error};

/// Samples of a channel in a second.
pub const SAMPLES: u32 = 48_000;
/// The channels, left and right.
const CHANNELS: u16 = 2;
/// The bytes of a sample of both channels in 24 bits.
const PCM_FRAME: usize = CHANNELS as usize * 3;
/// Samples of a channel in a packet of AAC.
const AAC_PACKET: usize = 1024;
/// How the AudioSpecificConfig of AAC-LC with 48 kHz, two channels and packets of 1024 samples
/// begins.
const AAC_LC: [u8; 2] = [0x11, 0x90];

const PICTURE: u32 = 0;
const SOUND: u32 = 1;
/// A block of the file is closed after so many ms. Players find their way by the blocks.
const BLOCK_MS: u32 = 1000;
/// A block with more bytes is closed sooner. A second has 15 MB at 120 Mb/s.
const BLOCK_BYTES: u64 = 64_000_000;
/// Matroska counts its dates from the year 2001, in ns.
const SINCE_2001: i64 = 978_307_200 * SECOND;
const SECOND: i64 = 1_000_000_000;
const MS: i64 = 1_000_000;
const NS: TimeBase = TimeBase::new(1, SECOND);

/// How the pictures are encoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    H265,
}

/// What the sound is. Both have 48 kHz and two channels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sound {
    /// Without compression, 24 bits a sample, as [`pcm`] makes it.
    Pcm,
    /// AAC-LC in packets of 1024 samples without a header (no ADTS).
    Aac {
        /// What the encoder says of itself (AudioSpecificConfig).
        config: Vec<u8>,
    },
}

/// What is in the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Head {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    /// Pictures a second.
    pub rate: NonZeroU32,
    pub sound: Sound,
    /// The time of the first picture, in ns since 1970.
    pub start_ns: i64,
    /// The same as hours, minutes, seconds and pictures, for programs that edit.
    pub time_code: Option<String>,
}

/// A file that is being written.
///
/// All times are in ns from its first picture on, which is at 0. The file has them in whole ms, the
/// nearest ones.
/// Pictures come in their order, and so does the sound: an earlier one is an error. Which of the two
/// comes first does not matter within some seconds. Where nothing comes, the file has a hole of that
/// length.
pub struct Film {
    muxer: MkvMuxer,
    /// How long one picture is shown, in ns.
    length: i64,
    is_aac: bool,
    /// Where the last picture and the last sound were put in, in ms.
    last: [i64; 2],
}

impl Film {
    /// `first` is the first access unit of the stream, with start codes: a key picture with the
    /// parameter sets. It still has to be put in. An encoder that is made anew needs a new file,
    /// because the head of this one describes the stream of the first.
    pub fn begin(
        to: impl Write + Seek + Send + 'static,
        head: &Head,
        first: &[u8],
    ) -> Result<Self, Error> {
        let rate = head.rate.get();
        let (codec, record) = match head.codec {
            Codec::H264 => ("h264", h264::record(first)?),
            Codec::H265 => ("h265", h265::record(first)?),
        };
        let mut picture = CodecParameters::video(CodecId::new(codec));
        picture.width = Some(head.width);
        picture.height = Some(head.height);
        picture.frame_rate = Some(Rational::new(rate.into(), 1));
        picture.extradata = record;

        let mut sound = match &head.sound {
            Sound::Pcm => {
                let mut pcm = CodecParameters::audio(CodecId::new("pcm_s24le"));
                pcm.sample_format = Some(SampleFormat::S24);
                pcm
            }
            Sound::Aac { config } => {
                if !config.starts_with(&AAC_LC) {
                    let what = "the sound is not AAC-LC with 48 kHz and two channels";
                    return Err(Error::Wrong(what));
                }
                let mut aac = CodecParameters::audio(CodecId::new("aac"));
                aac.extradata = config.clone();
                aac
            }
        };
        sound.sample_rate = Some(SAMPLES);
        sound.channels = Some(CHANNELS);

        let stream = |(index, params)| StreamInfo {
            index,
            time_base: NS,
            duration: None,
            start_time: Some(0),
            params,
        };
        let streams = [(PICTURE, picture), (SOUND, sound)].map(stream);

        let mut muxer = MkvMuxer::new_matroska(Box::new(to), &streams)?;
        muxer.with_cluster_limits(BLOCK_MS, BLOCK_BYTES)?;
        // Else a block of a picture that stands would wait in the library for the next ones.
        muxer.with_output_buffer(0)?;
        let timing = MkvTrackTiming::from_frame_rate(f64::from(rate))?;
        muxer.set_track_timing(PICTURE as usize, timing)?;
        let is_aac = head.sound != Sound::Pcm;
        if is_aac {
            let length = Some(long(AAC_PACKET) as u64);
            let timing = MkvTrackTiming::default().with_default_duration(length);
            muxer.set_track_timing(SOUND as usize, timing)?;
        }
        let colour = MkvVideoColour::default()
            .with_matrix_coefficients(MatrixCoefficients::BT709)
            .with_primaries(Primaries::BT709)
            .with_transfer_characteristics(TransferCharacteristics::BT709)
            .with_range(ColourRange::Broadcast);
        muxer.set_video_colour(PICTURE as usize, colour)?;
        muxer.set_date_utc_ns(head.start_ns - SINCE_2001)?;
        if let Some(time_code) = &head.time_code {
            muxer.add_tag(MkvTag::global("TIMECODE", time_code.as_str()))?;
        }
        muxer.write_header()?;
        Ok(Self {
            muxer,
            length: SECOND / i64::from(rate),
            is_aac,
            last: [0; 2],
        })
    }

    /// Puts in an access unit with start codes. `is_key` says that a player can begin with it.
    pub fn picture(&mut self, at: i64, is_key: bool, access_unit: &[u8]) -> Result<(), Error> {
        let data = units::with_lengths(access_unit);
        if data.is_empty() {
            return Err(Error::Wrong("a picture has no start code"));
        }
        self.put(PICTURE, at, self.length, is_key, data)
    }

    /// Puts in sound as the [`Head`] says it: a packet of AAC, or any number of samples of PCM. `at`
    /// is the time of its first sample; with AAC of the first one that a decoder gives out for it,
    /// so an encoder's first packet is from before its beginning.
    ///
    /// What begins before the first picture is left out, because not every player knows times
    /// before 0. So with AAC the sound begins up to one packet later than the picture.
    pub fn sound(&mut self, at: i64, data: Vec<u8>) -> Result<(), Error> {
        if at < 0 {
            return Ok(());
        }
        let samples = if self.is_aac {
            AAC_PACKET
        } else if data.len().is_multiple_of(PCM_FRAME) {
            data.len() / PCM_FRAME
        } else {
            return Err(Error::Wrong("the sound has no whole samples"));
        };
        self.put(SOUND, at, long(samples), true, data)
    }

    fn put(
        &mut self,
        stream: u32,
        at: i64,
        length: i64,
        is_key: bool,
        data: Vec<u8>,
    ) -> Result<(), Error> {
        // The library would cut the rest of a ms, and one ns too few would be a whole ms.
        let at = (at + MS / 2).div_euclid(MS);
        let last = &mut self.last[stream as usize];
        if at < *last {
            let what = "a picture or sound is earlier than the one before it or than the beginning";
            return Err(Error::Wrong(what));
        }
        *last = at;
        let mut packet = Packet::new(stream, NS, data).with_pts(at * MS);
        packet.duration = Some(length);
        packet.flags.keyframe = is_key;
        Ok(self.muxer.write_packet(&packet)?)
    }

    /// Writes the index, without which a player has to look for every place. A film that goes
    /// without this may also miss its last second.
    pub fn end(mut self) -> Result<(), Error> {
        Ok(self.muxer.write_trailer()?)
    }
}

/// How many ns so many samples take.
fn long(samples: usize) -> i64 {
    samples as i64 * SECOND / i64::from(SAMPLES)
}

/// Sound for [`Sound::Pcm`], from samples between -1 and 1. What is louder is cut.
pub fn pcm(frames: &[[f32; 2]]) -> Vec<u8> {
    let mut data = Vec::with_capacity(frames.len() * PCM_FRAME);
    for value in frames.iter().flatten() {
        // One more than the highest value would be the lowest one.
        let value = (value.clamp(-1.0, 1.0) * 8_388_607.0).round() as i32;
        data.extend(&value.to_le_bytes()[..3]);
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sound_that_is_too_loud_does_not_turn_over() {
        let value = |n: i32| n.to_le_bytes()[..3].to_vec();
        let most = 8_388_607;
        let expected = [most, -most, most, -most, 4_194_304, 0].map(value).concat();
        assert_eq!(pcm(&[[1.5, -1.5], [1.0, -1.0], [0.5, 0.0]]), expected);
        assert_eq!(
            pcm(&[[f32::NAN, f32::INFINITY]]),
            [value(0), value(most)].concat()
        );
    }
}
