//! Quiet, very high steady tones under the audio marker of cam2's painter (vstack#151), so that the
//! full-path E2E sees every sample the way to the recorded program loses: between two markers there
//! is only silence, and a hole in silence cannot be seen.
//!
//! They sound only while a file asks for them, and end by themselves. On the box of the painter:
//!
//! ```text
//! echo 5400 > /run/rig-pilot-tones                              on for 5400 seconds
//! echo "5400 level=-30 freqs=17527,18428" > /run/rig-pilot-tones   the same, written out
//! rm /run/rig-pilot-tones                                       off (0 in it does the same)
//! ```
//!
//! What happened stands in `/run/rig-pilot-tones.csv`, a row at a time ([`EVENTS_HEADER`]).
//!
//! This is the pure part: the request, its end and the samples. The files and the sound card are in
//! `probe::qpsk_emit`.

use std::f64::consts::PI;
use std::time::{Duration, SystemTime};

/// Where the painter looks for a request when no `--pilot-tones` names another place.
pub const REQUEST_FILE: &str = "/run/rig-pilot-tones";

/// Not 17500 and 18500: together they repeat every 96 samples, so a loss of 96, 192 or 480 samples
/// would leave no trace (camera-box#1659).
const DEFAULT_FREQS_HZ: [u32; 2] = [17_527, 18_428];
const DEFAULT_LEVEL_DBFS: f64 = -30.0;
/// A wrong number must not leave a tone on for days; the longest E2E takes about an hour and a half.
const LONGEST_S: u64 = 4 * 3600;
const MOST_TONES: usize = 4;

/// The tones that sound together: their frequencies, and the peak of each against full scale.
#[derive(Debug, Clone, PartialEq)]
pub struct ToneSet {
    pub freqs_hz: Vec<u32>,
    pub amplitude: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub time: Duration,
    pub tones: ToneSet,
    level_dbfs: f64,
}

impl Request {
    /// For the events file, so without a comma.
    pub fn describe(&self) -> String {
        let freqs: Vec<String> = self.tones.freqs_hz.iter().map(u32::to_string).collect();
        format!(
            "{} Hz at {} dBFS for {} s",
            freqs.join("+"),
            self.level_dbfs,
            self.time.as_secs()
        )
    }
}

/// What a request says: `<seconds> [level=<dBFS per tone>] [freqs=<Hz>,<Hz>]`, or `0` for off
/// (`None`). `marker` is the marker's own peak: together with it the tones must fit in full scale.
pub fn parse_request(text: &str, rate: u32, marker: f64) -> Result<Option<Request>, String> {
    let mut words = text.split_whitespace();
    let first = words.next().unwrap_or_default();
    let seconds: u64 = first
        .parse()
        .map_err(|_| format!("'{first}' is not a number of seconds"))?;
    let mut freqs_hz = DEFAULT_FREQS_HZ.to_vec();
    let mut level_dbfs = DEFAULT_LEVEL_DBFS;
    for word in words {
        match word.split_once('=') {
            Some(("level", v)) => {
                level_dbfs = v
                    .parse()
                    .map_err(|_| format!("level '{v}' is not a number of dBFS"))?;
            }
            Some(("freqs", v)) => {
                freqs_hz = v
                    .split(',')
                    .map(|f| {
                        f.parse()
                            .map_err(|_| format!("'{f}' is not a frequency in Hz"))
                    })
                    .collect::<Result<_, _>>()?;
            }
            _ => return Err(format!("'{word}' is not known (level=, freqs=)")),
        }
    }
    if seconds == 0 {
        return Ok(None);
    }
    if seconds > LONGEST_S {
        return Err(format!(
            "{seconds} s is longer than the {LONGEST_S} s allowed"
        ));
    }
    if freqs_hz.len() > MOST_TONES {
        return Err(format!("more than {MOST_TONES} tones"));
    }
    if let Some(f) = freqs_hz.iter().find(|f| **f == 0 || **f >= rate / 2) {
        return Err(format!("{f} Hz does not fit in {rate} samples a second"));
    }
    let amplitude = 10f64.powf(level_dbfs / 20.0);
    let peak = marker + amplitude * freqs_hz.len() as f64;
    let clips = (peak * f64::from(i16::MAX)).round() > f64::from(i16::MAX);
    if clips || !level_dbfs.is_finite() {
        return Err(format!(
            "level={level_dbfs} does not fit: with the marker the peak would be {peak:.2} of full scale"
        ));
    }
    Ok(Some(Request {
        time: Duration::from_secs(seconds),
        tones: ToneSet {
            freqs_hz,
            amplitude,
        },
        level_dbfs,
    }))
}

/// The request file as it was read.
#[derive(Debug, Clone, PartialEq)]
pub struct RequestFile {
    pub text: String,
    pub written: SystemTime,
    /// How long ago it was written.
    pub age: Duration,
}

/// Which tones shall sound now. `now` is a clock that never jumps; the time of a request counts from
/// the writing of its file, so a painter that starts again goes on only for what is left (or for the
/// whole time, when the clock of the box was set back behind the writing meanwhile).
#[derive(Default)]
pub struct ToneControl {
    seen: Option<(SystemTime, String)>,
    /// The request that runs and the end of it.
    running: Option<(Request, Duration)>,
}

impl ToneControl {
    /// Take in the file as it is now, `None` = there is none. A new request answers with what it asks
    /// for, or with why nothing comes of it: once for each file.
    pub fn look(
        &mut self,
        file: Option<RequestFile>,
        now: Duration,
        rate: u32,
        marker: f64,
    ) -> Result<Option<String>, String> {
        let Some(file) = file else {
            *self = Self::default();
            return Ok(None);
        };
        // `echo` empties the file before it writes: what ran goes on until the words are there.
        if file.text.trim().is_empty() {
            return Ok(None);
        }
        let this = Some((file.written, file.text));
        if self.seen == this {
            return Ok(None);
        }
        self.running = None;
        self.seen = this;
        let text = self.seen.as_ref().map_or("", |(_, text)| text);
        let Some(request) = parse_request(text, rate, marker)? else {
            return Ok(None);
        };
        let asked = request.describe();
        let left = request.time.saturating_sub(file.age);
        if left.is_zero() {
            return Err(format!(
                "{asked}: its time is over since the file was written"
            ));
        }
        self.running = Some((request, now + left));
        Ok(Some(asked))
    }

    pub fn wanted(&self, now: Duration) -> Option<&Request> {
        self.running
            .as_ref()
            .filter(|(_, end)| now < *end)
            .map(|(request, _)| request)
    }
}

/// The tones begin with the frame of this place in the block, or have ended before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    On(usize),
    Off(usize),
}

/// Makes the samples. Every written frame is counted, with tones or without, and the phase is
/// reckoned from that count in whole numbers: it never drifts, and it never jumps while a set sounds.
pub struct Tones {
    rate: u32,
    frame: u64,
    sounding: Option<ToneSet>,
    /// How far the fade is, `0..=fade`.
    faded_in: u32,
    fade: u32,
}

impl Tones {
    /// With fades of 50 ms.
    pub fn new(rate: u32) -> Self {
        Self {
            rate,
            frame: 0,
            sounding: None,
            faded_in: 0,
            fade: rate / 20,
        }
    }

    pub fn sounding(&self) -> bool {
        self.sounding.is_some()
    }

    /// Add the tones to a block of interleaved stereo, the same on both sides. A set that is no
    /// longer wanted fades out first, then the wanted one fades in.
    pub fn add(&mut self, stereo: &mut [i16], wanted: Option<&ToneSet>) -> Vec<Edge> {
        let mut edges = Vec::new();
        for (i, frame) in stereo.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            if self.sounding.is_none() {
                let Some(set) = wanted else {
                    self.frame += 1;
                    continue;
                };
                self.sounding = Some(set.clone());
                edges.push(Edge::On(i));
            }
            let set = self.sounding.as_ref().expect("a set sounds");
            let tone = self.gain() * sample(set, self.rate, self.frame) * f64::from(i16::MAX);
            for side in frame {
                *side = (f64::from(*side) + tone).round() as i16;
            }
            self.frame += 1;
            if wanted == Some(set) {
                self.faded_in = (self.faded_in + 1).min(self.fade);
            } else if self.faded_in > 0 {
                self.faded_in -= 1;
            } else {
                self.sounding = None;
                edges.push(Edge::Off(i + 1));
            }
        }
        edges
    }

    /// Half a cosine.
    fn gain(&self) -> f64 {
        0.5 - 0.5 * (PI * f64::from(self.faded_in) / f64::from(self.fade)).cos()
    }
}

fn sample(set: &ToneSet, rate: u32, frame: u64) -> f64 {
    let rate = u64::from(rate);
    let turn = |f: &u32| ((u64::from(*f) * frame) % rate) as f64 / rate as f64;
    let sum: f64 = set
        .freqs_hz
        .iter()
        .map(|f| (2.0 * PI * turn(f)).sin())
        .sum();
    set.amplitude * sum
}

/// The first line of the events file. `event` is one of:
///
/// - `start`: the painter opened its sound card (again)
/// - `asked`: a request was taken, also a new one while tones sound
/// - `on`: the first sample of the tones plays at `ts_ns`
/// - `off`: their last one has played
/// - `underrun`: cam2's own card stood still from `ts_ns` for about `samples` samples. A USB card
///   can lose a few milliseconds more, which it had taken and not played yet
/// - `lost`: the card failed at `ts_ns`; there is no sound at all until the next `start`
/// - `refused`: nothing comes of the request, `detail` says why
pub const EVENTS_HEADER: &str = "event,ts_ns,samples,detail\n";

pub fn event_row(event: &str, ts_ns: i64, samples: u64, detail: &str) -> String {
    format!(
        "{event},{ts_ns},{samples},{}\n",
        detail.replace([',', '\n'], ";")
    )
}

/// A time as a number of samples.
pub fn samples_in(time: Duration, rate: u32) -> u64 {
    (time.as_nanos() * u128::from(rate) / 1_000_000_000) as u64
}

#[cfg(test)]
#[path = "pilot_tones_tests.rs"]
mod tests;
