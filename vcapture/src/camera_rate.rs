//! vstack#190 -- whether the camera sends its pictures at a rate the rig can use.
//!
//! The rig runs at 60 pictures a second (59.94 or 60). A camera set to 50 or 30 is captured without
//! a fault, at the rate its card negotiated, and judders in everything that shows it: only a look at
//! the rate itself finds it. It is judged by the pictures that arrive in the capture's 5-s report
//! windows, and only once every window for a minute was wrong, so that no stall reads as a wrong
//! camera.

use std::time::Duration;

/// The rate the rig needs ...
pub const RIG_FPS: f64 = 60.0;

/// ... and how far from it a window may be: 59.94 and a window cut a little early or late fit in.
pub const TOLERANCE_FPS: f64 = 3.0;

/// How long the rate must have been wrong, in every window, before it is the camera's.
pub const WRONG_FOR: Duration = Duration::from_secs(60);

/// The fault in one sentence, for the status and the log.
pub fn sentence(fps: f64) -> String {
    format!(
        "the camera's pictures come at {fps:.1} a second, the rig needs 59.94 or 60: the camera is \
         set to another rate, or its card loses or doubles pictures"
    )
}

/// How long the pictures have come at a wrong rate without a break.
#[derive(Debug, Default)]
pub struct CameraRate(Duration);

impl CameraRate {
    /// Whether the pictures come at a rate that the rig cannot use.
    pub fn wrong(&self) -> bool {
        self.0 >= WRONG_FOR
    }

    /// The next report window: `fps` over `time`. Without a camera's signal the card sends its own
    /// picture, at its own rate, which is no fault. Returns what to log when the verdict changed.
    pub fn window(&mut self, fps: f64, time: Duration, no_signal: bool) -> Option<String> {
        let before = self.wrong();
        if no_signal || (fps - RIG_FPS).abs() <= TOLERANCE_FPS {
            self.0 = Duration::ZERO;
        } else {
            self.0 += time;
        }
        match (before, self.wrong()) {
            (false, true) => Some(sentence(fps)),
            (true, false) if no_signal => Some("the camera's signal is gone".to_string()),
            (true, false) => Some(format!(
                "the camera's pictures come at {fps:.1} a second again"
            )),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: Duration = Duration::from_secs(5);

    /// `n` windows at `fps`, with the camera's signal: what was logged.
    fn feed(rate: &mut CameraRate, n: usize, fps: f64) -> Vec<String> {
        (0..n)
            .filter_map(|_| rate.window(fps, WINDOW, false))
            .collect()
    }

    #[test]
    fn a_camera_at_50_is_wrong_after_a_whole_minute_and_said_once() {
        let mut rate = CameraRate::default();
        assert_eq!(feed(&mut rate, 11, 50.0), [""; 0]);
        assert!(!rate.wrong(), "55 s");
        assert_eq!(feed(&mut rate, 1, 50.0), [sentence(50.0)]);
        assert!(rate.wrong(), "60 s");
        assert_eq!(feed(&mut rate, 100, 50.0), [""; 0]);
        assert!(rate.wrong());
        assert!(sentence(49.98).contains("come at 50.0 a second"));
    }

    #[test]
    fn only_a_rate_outside_57_to_63_is_wrong() {
        for (fps, wrong) in [
            (59.94, false),
            (60.0, false),
            (57.0, false),
            (63.0, false),
            (56.9, true),
            (63.1, true),
            (29.97, true),
            (0.0, true),
        ] {
            let mut rate = CameraRate::default();
            feed(&mut rate, 12, fps);
            assert_eq!(rate.wrong(), wrong, "{fps}");
        }
    }

    /// One good window ends it: a camera set right again is well at once, and stalls that come now
    /// and then never add up.
    #[test]
    fn a_good_window_starts_the_minute_anew() {
        let mut rate = CameraRate::default();
        feed(&mut rate, 11, 40.0);
        feed(&mut rate, 1, 60.0);
        assert_eq!(feed(&mut rate, 11, 40.0), [""; 0]);
        assert!(!rate.wrong());
        feed(&mut rate, 1, 40.0);
        assert!(rate.wrong());
        let said = feed(&mut rate, 1, 59.94);
        assert!(said[0].contains("at 59.9 a second again"), "{said:?}");
        assert!(!rate.wrong());
    }

    #[test]
    fn a_cards_own_picture_is_never_wrong() {
        let mut rate = CameraRate::default();
        for _ in 0..100 {
            assert_eq!(rate.window(25.0, WINDOW, true), None);
        }
        assert!(!rate.wrong());
        // a camera at 50 that is switched off
        feed(&mut rate, 12, 50.0);
        let said = rate.window(50.0, WINDOW, true);
        assert_eq!(said.as_deref(), Some("the camera's signal is gone"));
        assert!(!rate.wrong());
    }
}
