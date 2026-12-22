//! The sound follows the source's clock (vstack#51). The source stamps out samples on its own
//! crystal and the HDMI device takes them on another; a few ppm between them drained the queue
//! dry about once an hour on Besiedka (12 ppm), or filled it until the aligner cut the sound.
//! dstack's resampler and rate controller (the ones dlisten and SongPlayer run on) leave the
//! samples' rate a few ppm off nominal, so the delay the sound started with stays.
//!
//! - While nothing plays yet the sound passes untouched: the queue only fills up.
//! - Once it plays, every sample goes through the converter. It is first run over the sound just
//!   passed ([`HISTORY`]) and its delay is skipped, so the joint is inaudible.
//! - The delay to keep is the mean of the first [`SETTLE_S`], and more where a callback left less
//!   than [`FLOOR_MARGIN`] queued then: a start before the source's bursts were known would else
//!   be held on the brink of an underrun for good. A move by the aligner and an underrun measure it
//!   again ([`RateMatch::restart`]). The rate found is kept.

use crate::audio::FLOOR_MARGIN;
use dstack_resample::asrc::{Basis, Controller, Step};
use dstack_resample::{ConvertError, Converter, Fixed};
use std::time::Duration;

/// The converter's filter length: 24 frames of delay (0.5 ms at 48 kHz), flat to 20 kHz at equal
/// rates (measured in dstack#382).
pub const TAPS: usize = 48;
/// The frames the converter takes per call; a rest waits for the next NDI frame.
pub const BLOCK: usize = 64;
/// The frames of passed sound the converter is run over before it takes the sound over.
pub const HISTORY: usize = 2 * BLOCK;
/// How long the delay to keep is measured (s).
pub const SETTLE_S: u64 = 1;

const _: () = assert!(HISTORY >= 2 * TAPS && HISTORY.is_multiple_of(BLOCK));

/// One screen's sound between the source's clock and its device's.
#[derive(Default)]
pub struct RateMatch {
    rate: u32,
    channels: usize,
    /// Interleaved input not converted yet; before the converter runs, the last passed sound.
    waiting: Vec<f32>,
    /// `None` while the sound passes untouched.
    running: Option<Running>,
    /// The device's rate against the source's (ppm), as last found.
    ppm: f64,
}

struct Running {
    converter: Converter,
    /// Output frames still to leave out: they repeat what passed untouched.
    skip: usize,
    /// Channel-major buffers of one call.
    input: Vec<f64>,
    output: Vec<f64>,
    /// Frames taken from the source and made for the device since the converter took over (the
    /// ones left out too: only the difference's change counts).
    taken: u64,
    made: u64,
    steer: Steer,
}

enum Steer {
    /// Measuring the delay to keep: from which frame of the source, the sum (s) and the count, and
    /// the least a callback left queued.
    Settling {
        from: u64,
        sum_s: f64,
        n: u32,
        low: Duration,
    },
    Holding {
        controller: Box<Controller>,
        locked: bool,
    },
}

impl RateMatch {
    /// How far the sound's rate is moved now (ppm, + = the device is the faster one); 0 while it
    /// passes untouched.
    pub fn applied_ppm(&self) -> f64 {
        match &self.running {
            Some(Running {
                steer: Steer::Holding { controller, .. },
                ..
            }) => controller.ppm(),
            Some(_) => self.ppm,
            None => 0.0,
        }
    }

    /// One NDI frame's interleaved samples at the device's rate; `None` = they pass untouched,
    /// because the device takes no sound yet (`playing`). Sound of another `rate` or channel
    /// count starts over.
    pub fn convert(
        &mut self,
        samples: &[f32],
        rate: u32,
        channels: usize,
        playing: bool,
    ) -> Result<Option<Vec<f32>>, ConvertError> {
        if (self.rate, self.channels) != (rate, channels) {
            *self = Self {
                rate,
                channels,
                ..Self::default()
            };
        }
        if !playing || self.channels == 0 || self.rate == 0 {
            self.running = None;
            self.waiting.extend_from_slice(samples);
            let old = self.waiting.len().saturating_sub(HISTORY * self.channels);
            self.waiting.drain(..old);
            return Ok(None);
        }
        if self.running.is_none() {
            self.take_over()?;
        }
        self.waiting.extend_from_slice(samples);
        let mut out = Vec::with_capacity(samples.len() + 2 * BLOCK * self.channels);
        let done = self.run(&mut out);
        if done.is_err() {
            self.running = None;
            self.waiting.clear();
        }
        done.map(|()| Some(out))
    }

    /// After a frame was queued: the sound's whole delay (queue + device, s) steers the rate.
    /// `low` = the least a callback left queued since the frame before (`None`: none played).
    pub fn observe(&mut self, delay_s: f64, low: Option<Duration>) -> Result<(), ConvertError> {
        let rate = f64::from(self.rate);
        let Some(r) = &mut self.running else {
            return Ok(());
        };
        // the source's clock, and the device's: what was made for it less what it has not played
        let source_s = r.taken as f64 / rate;
        let device_s = r.made as f64 / rate - delay_s;
        match &mut r.steer {
            Steer::Settling {
                from,
                sum_s,
                n,
                low: least,
            } => {
                *sum_s += delay_s;
                *n += 1;
                *least = low.map_or(*least, |low| low.min(*least));
                if r.taken - *from >= u64::from(self.rate) * SETTLE_S {
                    let short = FLOOR_MARGIN.saturating_sub(*least);
                    let target_s = *sum_s / f64::from(*n) + short.as_secs_f64();
                    // No re-centre of its own: the aligner cuts an excess, an underrun refills.
                    let mut controller =
                        Controller::new(target_s, 0.0, f64::INFINITY, Basis::Arrival);
                    controller.seed_ppm(self.ppm);
                    r.steer = Steer::Holding {
                        controller: Box::new(controller),
                        locked: false,
                    };
                }
            }
            Steer::Holding { controller, locked } => {
                // the delay is never under a floor of 0 nor an infinite excess away: always a hold
                if let Step::Hold(ppm) = controller.observe(source_s, delay_s, device_s) {
                    r.converter.set_ppm(ppm)?;
                }
                if controller.locked() {
                    self.ppm = controller.rate_ppm();
                    // a long stall makes the controller forget its rate: it goes on from this
                    controller.seed_ppm(self.ppm);
                    if !*locked {
                        *locked = true;
                        tracing::info!(
                            "audio: the device's clock runs {:+.1} ppm against the source's, \
                             the sound follows it",
                            self.ppm
                        );
                    }
                }
            }
        }
        Ok(())
    }

    /// The sound was moved: measure the delay to keep again.
    pub fn restart(&mut self) {
        if let Some(r) = &mut self.running {
            r.steer = settling(r.taken);
        }
    }

    /// Start the converter on the sound that just passed, silence where there was less of it.
    fn take_over(&mut self) -> Result<(), ConvertError> {
        let mut converter = Converter::drifting_with_taps(
            self.rate,
            self.rate,
            self.channels,
            BLOCK,
            Fixed::Input,
            TAPS,
        )?;
        converter.set_ppm(self.ppm)?;
        let missing = HISTORY * self.channels - self.waiting.len();
        self.waiting.splice(..0, std::iter::repeat_n(0.0, missing));
        let running = Running {
            input: vec![0.0; BLOCK * self.channels],
            output: vec![0.0; converter.output_frames_max() * self.channels],
            // the filter's delay, then the history's own output, which passed untouched (the
            // first output frame lies one frame in, so the delay is one less than reported)
            skip: HISTORY + converter.delay_frames() - 1,
            converter,
            taken: 0,
            made: 0,
            steer: settling(0),
        };
        self.running = Some(running);
        Ok(())
    }

    /// Convert every whole block that waits, appending to `out`.
    fn run(&mut self, out: &mut Vec<f32>) -> Result<(), ConvertError> {
        let ch = self.channels;
        let Some(r) = &mut self.running else {
            return Ok(());
        };
        let room = r.output.len() / ch;
        let blocks = self.waiting.len() / (BLOCK * ch);
        for block in self.waiting.chunks_exact(BLOCK * ch) {
            for (f, frame) in block.chunks_exact(ch).enumerate() {
                for (c, s) in frame.iter().enumerate() {
                    // a sample that is no number would silence the filter's whole length
                    r.input[c * BLOCK + f] = if s.is_finite() { f64::from(*s) } else { 0.0 };
                }
            }
            let (_, frames) = r.converter.process(&r.input, BLOCK, &mut r.output, room)?;
            let left_out = r.skip.min(frames);
            r.skip -= left_out;
            for f in left_out..frames {
                out.extend((0..ch).map(|c| r.output[c * room + f] as f32));
            }
            r.taken += BLOCK as u64;
            r.made += frames as u64;
        }
        self.waiting.drain(..blocks * BLOCK * ch);
        Ok(())
    }
}

fn settling(from: u64) -> Steer {
    Steer::Settling {
        from,
        sum_s: 0.0,
        n: 0,
        low: Duration::MAX,
    }
}

#[cfg(test)]
#[path = "rate_match_tests.rs"]
mod tests;
