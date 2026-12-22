//! The sound follows the source's clock (vstack#51). The source stamps out samples on its own
//! crystal and the HDMI device takes them on another; a few ppm between them drained the queue
//! dry about once an hour on Besiedka (12 ppm), or filled it until the aligner cut the sound.
//! dstack's resampler and rate controller (the ones dlisten and SongPlayer run on) leave the
//! samples' rate a few ppm off nominal, so the delay the sound started with stays.
//!
//! - While nothing plays yet the sound passes untouched: the queue only fills up.
//! - Once it plays, every sample goes through the converter. It is first run over the sound just
//!   passed ([`HISTORY`]) and its delay is skipped, so the joint is inaudible.
//! - The delay to keep is the mean of the first [`SETTLE_S`]; a move by the aligner and an
//!   underrun measure it again ([`RateMatch::restart`]). The rate found is kept.

use dstack_resample::asrc::{Basis, Controller, Step};
use dstack_resample::{ConvertError, Converter, Fixed};

/// The converter's filter length: 24 frames of delay (0.5 ms at 48 kHz), flat to 20 kHz at equal
/// rates (measured in dstack#382).
pub const TAPS: usize = 48;
/// The frames the converter takes per call; a rest waits for the next NDI frame.
pub const BLOCK: usize = 64;
/// The frames of passed sound the converter is run over before it takes the sound over.
pub const HISTORY: usize = 2 * BLOCK;
/// How long the delay to keep is measured (s).
pub const SETTLE_S: f64 = 1.0;

const _: () = assert!(HISTORY >= 2 * TAPS && HISTORY.is_multiple_of(BLOCK));

/// One screen's sound between the source's clock and its device's.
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
    /// Frames taken from the source and made for the device since the converter took over.
    taken: u64,
    made: u64,
    steer: Steer,
}

enum Steer {
    /// Measuring the delay to keep: from when (s of the source), the sum (s) and the count.
    Settling { from_s: f64, sum_s: f64, n: u32 },
    Holding {
        controller: Box<Controller>,
        locked: bool,
    },
}

impl RateMatch {
    pub fn new(rate: u32, channels: usize) -> Self {
        Self {
            rate,
            channels,
            waiting: Vec::new(),
            running: None,
            ppm: 0.0,
        }
    }

    /// Made for this sound's `rate` and channel count.
    pub fn fits(&self, rate: u32, channels: usize) -> bool {
        self.rate == rate && self.channels == channels
    }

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
    /// because the device takes no sound yet (`playing`).
    pub fn convert(
        &mut self,
        samples: &[f32],
        playing: bool,
    ) -> Result<Option<Vec<f32>>, ConvertError> {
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
        self.run(&mut out)?;
        Ok(Some(out))
    }

    /// The sound's whole delay after a frame was queued (queue + device, s): steers the rate.
    pub fn observe(&mut self, delay_s: f64) -> Result<(), ConvertError> {
        let rate = f64::from(self.rate);
        let Some(r) = &mut self.running else {
            return Ok(());
        };
        // the source's clock, and the device's: what was made for it less what it has not played
        let source_s = r.taken as f64 / rate;
        let device_s = r.made as f64 / rate - delay_s;
        match &mut r.steer {
            Steer::Settling { from_s, sum_s, n } => {
                *sum_s += delay_s;
                *n += 1;
                if source_s - *from_s >= SETTLE_S {
                    let target_s = *sum_s / f64::from(*n);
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
            r.steer = settling(r.taken, self.rate);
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
            steer: settling(0, self.rate),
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
                    r.input[c * BLOCK + f] = f64::from(*s);
                }
            }
            let (_, frames) = r.converter.process(&r.input, BLOCK, &mut r.output, room)?;
            let left_out = r.skip.min(frames);
            r.skip -= left_out;
            for f in left_out..frames {
                out.extend((0..ch).map(|c| r.output[c * room + f] as f32));
            }
            r.taken += BLOCK as u64;
            r.made += (frames - left_out) as u64;
        }
        self.waiting.drain(..blocks * BLOCK * ch);
        Ok(())
    }
}

fn settling(taken: u64, rate: u32) -> Steer {
    Steer::Settling {
        from_s: taken as f64 / f64::from(rate),
        sum_s: 0.0,
        n: 0,
    }
}

#[cfg(test)]
#[path = "rate_match_tests.rs"]
mod tests;
