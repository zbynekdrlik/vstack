//! The sound's gain and peak limiter (vstack#51): a source can arrive at ~-33 dBFS, so the monitor
//! adds make-up gain, and the limiter keeps the result under a ceiling. Pure, per interleaved
//! frame, channels linked (one gain for all, so the image never shifts).

/// How fast the gain comes back after a peak: 100 ms to ~63 %.
pub const RELEASE_MS: f32 = 100.0;

/// The deepest reduction reported (dB).
pub const REDUCTION_FLOOR_DB: f32 = -120.0;

/// dB -> a linear factor.
pub fn db_to_linear(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// Gain, then a peak limiter with an instant attack (no sample ever passes the ceiling) and an
/// exponential release.
#[derive(Debug, Clone)]
pub struct Processor {
    gain: f32,
    ceiling: Option<f32>,
    release: f32,
    /// The limiter's current gain, 1.0 = no reduction.
    env: f32,
    /// The deepest gain since the last `take_reduction`.
    deepest: f32,
}

impl Processor {
    /// `gain_db` make-up gain, `ceiling_dbfs` the limiter's ceiling (`None` = no limiter).
    pub fn new(gain_db: f32, ceiling_dbfs: Option<f32>, sample_rate: u32) -> Self {
        let samples = (sample_rate.max(1) as f32) * RELEASE_MS / 1000.0;
        Self {
            gain: db_to_linear(gain_db),
            ceiling: ceiling_dbfs.map(db_to_linear),
            release: 1.0 - (-1.0 / samples).exp(),
            env: 1.0,
            deepest: 1.0,
        }
    }

    /// Process `samples` in place: interleaved, `channels` per frame.
    pub fn process(&mut self, samples: &mut [f32], channels: usize) {
        let channels = channels.max(1);
        for frame in samples.chunks_mut(channels) {
            let mut peak = 0f32;
            for s in frame.iter_mut() {
                // A NaN or infinite sample from the source would reach the device as NaN
                // (inf x 0 after the limiter): it plays as silence instead.
                *s *= self.gain;
                // Checked after the gain: a finite sample can overflow it (f32::MAX x +40 dB).
                if !s.is_finite() {
                    *s = 0.0;
                }
                peak = peak.max(s.abs());
            }
            let Some(ceiling) = self.ceiling else {
                continue;
            };
            let target = if peak > ceiling { ceiling / peak } else { 1.0 };
            if target < self.env {
                self.env = target;
            } else {
                let next = self.env + (target - self.env) * self.release;
                // In f32 the exponential step stops moving short of the target (~0.9997 at
                // 100 ms, 48 kHz) once it falls under the precision: land on it then.
                self.env = if next == self.env { target } else { next };
            }
            self.deepest = self.deepest.min(self.env);
            for s in frame.iter_mut() {
                *s *= self.env;
            }
        }
    }

    /// The deepest gain reduction since the last call, in dB (0 = none, negative = reduced).
    pub fn take_reduction_db(&mut self) -> f32 {
        // An infinite sample drives the gain to 0 (-inf dB): report the floor instead.
        let db = (20.0 * self.deepest.log10()).max(REDUCTION_FLOOR_DB);
        self.deepest = self.env;
        db
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peak(s: &[f32]) -> f32 {
        s.iter().fold(0f32, |m, x| m.max(x.abs()))
    }

    #[test]
    fn a_non_finite_sample_plays_as_silence() {
        let mut p = Processor::new(0.0, Some(-1.0), 48_000);
        let mut s = [f32::INFINITY, 0.5, f32::NAN, f32::NEG_INFINITY, 0.25, 0.0];
        p.process(&mut s, 2);
        assert_eq!(s, [0.0, 0.5, 0.0, 0.0, 0.25, 0.0]);
        assert_eq!(p.take_reduction_db(), 0.0);
    }

    #[test]
    fn a_sample_the_gain_overflows_plays_as_silence() {
        let mut p = Processor::new(40.0, Some(-1.0), 48_000);
        let mut s = [f32::MAX, 0.001];
        p.process(&mut s, 2);
        assert!(s.iter().all(|x| x.is_finite()), "{s:?}");
        assert_eq!(s[0], 0.0);
    }

    #[test]
    fn a_zero_gain_reports_the_floor_not_minus_infinity() {
        // The limiter's gain at 0 (a peak no finite ceiling can hold) reads the floor.
        let mut p = Processor::new(0.0, Some(-1.0), 48_000);
        p.deepest = 0.0;
        assert_eq!(p.take_reduction_db(), REDUCTION_FLOOR_DB);
    }

    #[test]
    fn db_converts_to_a_factor() {
        assert!((db_to_linear(0.0) - 1.0).abs() < 1e-6);
        assert!((db_to_linear(20.0) - 10.0).abs() < 1e-4);
        assert!((db_to_linear(-6.0) - 0.501_187).abs() < 1e-5);
    }

    #[test]
    fn gain_alone_scales_every_sample() {
        let mut p = Processor::new(20.0, None, 48_000);
        let mut s = vec![0.01, -0.02, 0.5, -0.5];
        p.process(&mut s, 2);
        for (got, want) in s.iter().zip([0.1, -0.2, 5.0, -5.0]) {
            assert!((got - want).abs() < 1e-4, "{got} vs {want}");
        }
        assert_eq!(p.take_reduction_db(), 0.0);
    }

    #[test]
    fn under_the_ceiling_nothing_changes() {
        let mut p = Processor::new(0.0, Some(-1.0), 48_000);
        let mut s: Vec<f32> = (0..96).map(|i| 0.5 * ((i as f32) * 0.3).sin()).collect();
        let before = s.clone();
        p.process(&mut s, 2);
        assert_eq!(s, before);
        assert_eq!(p.take_reduction_db(), 0.0);
    }

    #[test]
    fn no_sample_passes_the_ceiling_and_the_channels_stay_linked() {
        // -33 dBFS source, +40 dB gain: +7 dBFS into the limiter.
        let mut p = Processor::new(40.0, Some(-1.0), 48_000);
        let src = db_to_linear(-33.0);
        let mut s: Vec<f32> = (0..4800)
            .flat_map(|i| {
                let x = src * ((i as f32) * 0.05).sin();
                [x, 0.5 * x]
            })
            .collect();
        p.process(&mut s, 2);
        let ceiling = db_to_linear(-1.0);
        assert!(peak(&s) <= ceiling * (1.0 + 1e-6), "{}", peak(&s));
        // The right channel keeps its half of the left (one gain for both).
        for f in s.chunks(2) {
            assert!((f[1] - 0.5 * f[0]).abs() < 1e-6, "{f:?}");
        }
        let gr = p.take_reduction_db();
        assert!(gr < -7.0 && gr > -9.0, "{gr}");
    }

    #[test]
    fn the_gain_comes_back_over_the_release() {
        let sr = 48_000;
        let mut p = Processor::new(0.0, Some(-6.0), sr);
        let mut burst = vec![1.0f32; 2];
        p.process(&mut burst, 1);
        assert!(
            (burst[0] - db_to_linear(-6.0)).abs() < 1e-6,
            "instant attack"
        );
        // After one release time the reduction has recovered ~63 % of the way (in linear gain).
        let n = (sr as f32 * RELEASE_MS / 1000.0) as usize;
        let mut quiet = vec![0.1f32; n];
        p.process(&mut quiet, 1);
        let g = quiet[n - 1] / 0.1;
        let start = db_to_linear(-6.0);
        let recovered = (g - start) / (1.0 - start);
        assert!((recovered - 0.632).abs() < 0.01, "{recovered}");
        // Much later it is back to unity.
        let mut later = vec![0.1f32; 20 * n];
        p.process(&mut later, 1);
        assert!((later[20 * n - 1] - 0.1).abs() < 1e-6);
        // The window's deepest reduction was the burst's 6 dB; the next window starts from now.
        assert!((p.take_reduction_db() + 6.0).abs() < 1e-3);
        assert!(p.take_reduction_db() > -0.001);
    }
}
