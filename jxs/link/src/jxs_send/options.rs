//! Issue 1387: how the JPEG XS sender picks its bpp (fixed or automatic) and whether its
//! encoder runs SCHED_FIFO; pure parsing of the environment, every platform.

/// The environment variable that sets the encoder's bits per pixel (owner decision 29.10.2026).
pub const BPP_ENV: &str = "CAMERA_BOX_JXS_BPP";
/// The default bits per pixel (comment 6489868243: ~250 Mb/s at 30 fps).
pub const DEFAULT_BPP: u32 = 4;
/// The highest bpp the wire format carries: a 16-line 1080p slice at 12 bpp is ~46 KB, under the
/// 64 KB slice length field.
pub const MAX_BPP: u32 = 12;
// the automatic bpp tracks a back-off penalty for every level a sender can run
const _: () = assert!((MAX_BPP as usize) < crate::jxs_auto_bpp::LEVELS);

/// The encoder's bits per pixel from [`BPP_ENV`]: unset or blank = [`DEFAULT_BPP`]; a whole
/// number 1..=[`MAX_BPP`] is taken; anything else is refused (`Err`, the caller logs it and keeps
/// the default).
pub fn parse_bpp(value: Option<&str>) -> Result<u32, String> {
    let Some(v) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(DEFAULT_BPP);
    };
    match v.parse::<u32>() {
        Ok(b) if (1..=MAX_BPP).contains(&b) => Ok(b),
        _ => Err(format!(
            "{BPP_ENV}='{v}' is not a whole number 1..={MAX_BPP}"
        )),
    }
}

/// The automatic bpp's floor and ceiling (issue 1387 auto bpp). Used only when [`BPP_ENV`] is
/// NOT set: a set `CAMERA_BOX_JXS_BPP` pins a fixed bpp and turns the automatic one off.
pub const BPP_MIN_ENV: &str = "CAMERA_BOX_JXS_BPP_MIN";
pub const BPP_MAX_ENV: &str = "CAMERA_BOX_JXS_BPP_MAX";
/// The automatic bpp's defaults: start (and floor) at the measured 4, climb to 8 (~500 Mb/s at
/// 30 fps, the owner's budget on the 1 GbE cambox link).
pub const DEFAULT_AUTO_MIN_BPP: u32 = 4;
pub const DEFAULT_AUTO_MAX_BPP: u32 = 8;
/// The SCHED_FIFO priority of the encoder threads, `off` = SCHED_OTHER; unset = the camera's own
/// choice ([`camera_fifo`]). Must stay below the capture's
/// [`crate::affinity::CAPTURE_FIFO_PRIORITY`].
pub const FIFO_ENV: &str = "CAMERA_BOX_JXS_FIFO_PRIO";

/// How the sender picks its bpp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BppMode {
    /// `CAMERA_BOX_JXS_BPP` is set: this bpp, always.
    Fixed(u32),
    /// The automatic controller (`crate::jxs_auto_bpp`) between these bounds, starting at `min`.
    Auto { min: u32, max: u32 },
}

impl BppMode {
    /// The bpp the first session opens at.
    pub fn start(&self) -> u32 {
        match *self {
            Self::Fixed(b) => b,
            Self::Auto { min, .. } => min,
        }
    }

    /// The highest bpp the sender may run.
    pub fn max(&self) -> u32 {
        match *self {
            Self::Fixed(b) => b,
            Self::Auto { max, .. } => max,
        }
    }

    /// The same way of picking with `cap` as its ceiling (vstack#126): the automatic one climbs to
    /// `cap` (its floor comes down with it), a fixed one runs at it.
    pub fn with_max(self, cap: u32) -> Self {
        match self {
            Self::Fixed(_) => Self::Fixed(cap),
            Self::Auto { min, .. } => Self::Auto {
                min: min.min(cap),
                max: cap,
            },
        }
    }
}

/// The bpp mode from [`BPP_ENV`] / [`BPP_MIN_ENV`] / [`BPP_MAX_ENV`], plus a warning per value it
/// refused (the caller logs them). `CAMERA_BOX_JXS_BPP` alone pins a fixed bpp (a refused value
/// keeps [`DEFAULT_BPP`], fixed, as before); otherwise the automatic mode between the floor and
/// the ceiling (each refused value keeps its default; a floor above the ceiling keeps both
/// defaults).
pub fn parse_bpp_mode(
    bpp: Option<&str>,
    min: Option<&str>,
    max: Option<&str>,
) -> (BppMode, Vec<String>) {
    fn set(v: Option<&str>) -> Option<&str> {
        v.map(str::trim).filter(|v| !v.is_empty())
    }
    let mut warnings = Vec::new();
    if set(bpp).is_some() {
        let b = parse_bpp(bpp).unwrap_or_else(|e| {
            warnings.push(format!("{e} -- using {DEFAULT_BPP} bpp"));
            DEFAULT_BPP
        });
        if set(min).is_some() || set(max).is_some() {
            warnings.push(format!(
                "{BPP_ENV} pins a fixed bpp: {BPP_MIN_ENV} / {BPP_MAX_ENV} are ignored (the automatic bpp is off)"
            ));
        }
        return (BppMode::Fixed(b), warnings);
    }
    let mut bound = |name: &str, v: Option<&str>, default: u32| match set(v) {
        None => default,
        Some(_) => parse_bpp(v).unwrap_or_else(|e| {
            warnings.push(format!(
                "{} -- using {default} as {name}",
                e.replace(BPP_ENV, name)
            ));
            default
        }),
    };
    let lo = bound(BPP_MIN_ENV, min, DEFAULT_AUTO_MIN_BPP);
    let hi = bound(BPP_MAX_ENV, max, DEFAULT_AUTO_MAX_BPP);
    if lo > hi {
        warnings.push(format!(
            "{BPP_MIN_ENV}={lo} is above {BPP_MAX_ENV}={hi} -- using {DEFAULT_AUTO_MIN_BPP}..={DEFAULT_AUTO_MAX_BPP}"
        ));
        return (
            BppMode::Auto {
                min: DEFAULT_AUTO_MIN_BPP,
                max: DEFAULT_AUTO_MAX_BPP,
            },
            warnings,
        );
    }
    (BppMode::Auto { min: lo, max: hi }, warnings)
}

/// A SCHED_FIFO priority as [`FIFO_ENV`] names it: unset / blank / `0` / `off` = `None`
/// (SCHED_OTHER); a whole number 1 .. capture priority - 1 is taken; anything else is refused.
pub fn parse_fifo_prio(value: Option<&str>) -> Result<Option<i32>, String> {
    let Some(v) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    if v == "0" || v.eq_ignore_ascii_case("off") {
        return Ok(None);
    }
    let top = crate::affinity::CAPTURE_FIFO_PRIORITY - 1;
    match v.parse::<i32>() {
        Ok(p) if (1..=top).contains(&p) => Ok(Some(p)),
        _ => Err(format!(
            "{FIFO_ENV}='{v}' is not 1..={top} (below the capture's SCHED_FIFO {})",
            crate::affinity::CAPTURE_FIFO_PRIORITY
        )),
    }
}

/// The SCHED_FIFO priority of a camera's encoder and packet thread (vstack#182): what
/// [`FIFO_ENV`] names (also `off`), else [`crate::affinity::JXS_ENCODER_FIFO_PRIORITY`] where the
/// kernel's unbound `workers` share no core with the `encoder`. Those workers copy the capture
/// card's pictures at a lower priority (vstack#119): beside them, or when it is not known where
/// either runs, the encoder stays SCHED_OTHER.
pub fn camera_fifo(
    value: Option<&str>,
    encoder: &[usize],
    workers: Option<&[usize]>,
) -> Result<Option<i32>, String> {
    if value.is_some_and(|v| !v.trim().is_empty()) {
        return parse_fifo_prio(value);
    }
    let apart = !encoder.is_empty()
        && workers.is_some_and(|w| w.iter().all(|core| !encoder.contains(core)));
    if !apart {
        tracing::info!(
            "jxs send: the encoder on cores {encoder:?} stays SCHED_OTHER, the kernel's copy workers run on {workers:?} (vstack#182)"
        );
    }
    Ok(apart.then_some(crate::affinity::JXS_ENCODER_FIFO_PRIORITY))
}

/// The cambox's send pacing override (issue 1387): unset / blank / `0` = AUTOMATIC, the default
/// (`jxs_link::pace_auto`: when the receiver's link is slower than this one, each frame spread over
/// 80 % of its interval, never over 90 % of that link (vstack #18, #23), else line rate -- a 1 GbE cambox
/// into the strih's 10 GbE stays at line rate); else a fixed rate
/// in Mb/s of Ethernet wire, `jxs_link::pace::PACE_MBPS_MIN..=PACE_MBPS_MAX`.
pub const PACE_ENV: &str = "CAMERA_BOX_JXS_PACE_MBPS";

/// The send pacing from [`PACE_ENV`]: unset / blank = 0 (automatic); a whole number 0 or
/// `PACE_MBPS_MIN..=PACE_MBPS_MAX` is taken; anything else is refused (the caller logs it and
/// keeps the automatic pace).
pub fn parse_pace_mbps(value: Option<&str>) -> Result<u32, String> {
    let Some(v) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(0);
    };
    v.parse::<u32>()
        .map_err(|_| format!("{PACE_ENV}='{v}' is not a whole number"))
        .and_then(|m| {
            crate::jxs_link::pace::check_pace_mbps(m).map_err(|e| format!("{PACE_ENV}: {e}"))
        })
}

/// The "link ON" line's pacing words.
pub fn pace_text(mbps: u32) -> String {
    if mbps == 0 {
        format!(
            "paced automatically (each frame spread over 80% of its interval, never over {}% of the receiver's link, when that is slower than this one, else line rate; half the interval until its first report)",
            crate::jxs_link::pace_auto::LINK_PACE_PERCENT
        )
    } else {
        format!(
            "paced at {mbps} Mb/s of wire, at most {} datagrams per send",
            crate::jxs_link::pace::PACE_BURST_SEGMENTS
        )
    }
}

/// vstack#64: the reserve the camera link's receiver holds, in ms (0 / unset / blank = resends
/// off, the default). Must match the receiver's hold: the sender keeps that many frames.
pub const RESEND_HOLD_ENV: &str = "CAMERA_BOX_JXS_RESEND_HOLD_MS";
/// vstack#64: datagrams resent for one frame at most (0 / unset / blank = 64).
pub const RESEND_CAP_ENV: &str = "CAMERA_BOX_JXS_RESEND_CAP";
/// vstack#38: the most datagrams a resend cap may name: more than any frame has (1080p 4:4:4 at
/// 12 bpp is ~2.6k datagrams).
pub const MAX_RESEND_CAP: u32 = 4096;
/// Datagrams resent for one frame at most, by default (`SenderOptions::resend_cap`).
pub const MAX_RESEND_PER_FRAME: u32 = 64;

/// The resend `(hold_ms, cap)` from [`RESEND_HOLD_ENV`] / [`RESEND_CAP_ENV`], plus a warning
/// per value it could not take as given. A hold over `MAX_HOLD_MS` is cut to it, as the receiver
/// cuts its own (`jxs_recv::Receiver`), so one setting means the same reserve on both sides; a
/// hold that is not a whole number keeps resends off (a guessed hold would keep the wrong
/// frames); a cap that is not a whole number 0..=[`MAX_RESEND_CAP`] keeps the default (64).
pub fn parse_resend(hold: Option<&str>, cap: Option<&str>) -> (u32, u32, Vec<String>) {
    let max_hold = crate::jxs_link::assembler::MAX_HOLD_MS;
    let given = |value: Option<&str>| {
        value
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    let mut warnings = Vec::new();
    let hold_ms = match given(hold) {
        None => 0,
        // a number too big for any integer (PosOverflow) is still over the bound, cut like the rest
        Some(v) => match v.parse::<u32>().map_err(|e| *e.kind()).and_then(|n| {
            (n <= max_hold)
                .then_some(n)
                .ok_or(std::num::IntErrorKind::PosOverflow)
        }) {
            Err(std::num::IntErrorKind::PosOverflow) => {
                warnings.push(format!(
                    "{RESEND_HOLD_ENV}={v} is over {max_hold} ms -- cut to {max_hold}, as the receiver does"
                ));
                max_hold
            }
            Ok(n) => n,
            Err(_) => {
                warnings.push(format!(
                    "{RESEND_HOLD_ENV}='{v}' is not a whole number of ms -- resends stay off"
                ));
                0
            }
        },
    };
    let cap = match given(cap) {
        None => 0,
        Some(v) => match v.parse::<u32>() {
            Ok(n) if n <= MAX_RESEND_CAP => n,
            _ => {
                warnings.push(format!(
                    "{RESEND_CAP_ENV}='{v}' is not a whole number 0..={MAX_RESEND_CAP} -- the default cap ({MAX_RESEND_PER_FRAME})"
                ));
                0
            }
        },
    };
    (hold_ms, cap, warnings)
}

/// The "link ON" line's resend words.
pub fn resend_text(o: &SenderOptions) -> String {
    if o.resend_frames == 0 {
        "resends off (the receiver holds no reserve)".to_string()
    } else {
        let cap = if o.resend_cap == 0 {
            MAX_RESEND_PER_FRAME
        } else {
            o.resend_cap
        };
        format!(
            "resends of the last {} frames, at most {cap} datagrams per frame",
            o.resend_frames
        )
    }
}

/// What the sender runs with besides its target.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SenderOptions {
    pub bpp: BppMode,
    /// The encoder threads' SCHED_FIFO priority (`None` = SCHED_OTHER).
    pub fifo: Option<i32>,
    /// The send pacing override in Mb/s of Ethernet wire, 0 = automatic
    /// (`crate::jxs_link::pace_auto`).
    pub pace_mbps: u32,
    /// The automatic bpp's tuning (`None` = `AutoBppConfig::new(min, max)`, the sender's
    /// setting; tests shorten the clean run).
    pub auto_config: Option<crate::jxs_auto_bpp::AutoBppConfig>,
    /// vstack#38: frames kept for resends (0 = off, the default: no history, requests ignored).
    /// Only a link whose receiver holds a reserve sets it.
    pub resend_frames: u32,
    /// vstack#38: datagrams resent for one frame at most (0 = the default, 64).
    pub resend_cap: u32,
    /// vstack#45: the packet thread's (`jxs-send`) EEVDF slice in us, 0 = the kernel's own. A
    /// short slice lets it preempt on waking, so a paced burst waits less on a loaded run queue.
    pub send_slice_us: u32,
    /// vstack#45: the packet thread's nice, 0 = unchanged (lowering it needs RLIMIT_NICE or
    /// CAP_SYS_NICE).
    pub send_nice: i32,
    /// vstack#58: the permission to try jumbo (`CAMERA_BOX_JXS_DATAGRAM`): the default (1472)
    /// never probes and sends 1472 only; [`DatagramSize::JUMBO`](crate::jxs_link::DatagramSize)
    /// sends 8972 only while a probe of the path passes (`jxs_link::jumbo`). The receiver needs
    /// no setting.
    pub datagram: crate::jxs_link::DatagramSize,
    /// vstack#126: the size of the frames to come, so the link's pictures are allocated where it is
    /// started, not by its first offers on the capture thread (`None` = by those).
    pub(crate) picture: Option<(u32, u32)>,
    /// vstack#117: the pictures the link holds (`FRAMES_IN_FLIGHT` unless a receiver's reserve
    /// allows more, [`Self::with_resend`]).
    pub(crate) frames_in_flight: usize,
    /// Test only: how much longer than the library's own time closing an encoder session takes
    /// on any thread, and opening one for a step (vstack#97: an open took 50-120 ms on a loaded camera).
    #[cfg(test)]
    pub(super) session_stall: std::time::Duration,
}

impl SenderOptions {
    pub fn new(bpp: BppMode, fifo: Option<i32>) -> Self {
        Self {
            bpp,
            fifo,
            pace_mbps: 0,
            auto_config: None,
            resend_frames: 0,
            resend_cap: 0,
            send_slice_us: 0,
            send_nice: 0,
            datagram: crate::jxs_link::DatagramSize::DEFAULT,
            picture: None,
            frames_in_flight: super::FRAMES_IN_FLIGHT,
            #[cfg(test)]
            session_stall: std::time::Duration::ZERO,
        }
    }

    /// vstack#117: the pictures the link holds (set only through [`Self::with_resend`]).
    pub fn frames_in_flight(&self) -> usize {
        self.frames_in_flight
    }

    /// vstack#126: the frames to come are `width` x `height`.
    pub fn with_picture(self, width: u32, height: u32) -> Self {
        Self {
            picture: Some((width, height)),
            ..self
        }
    }

    /// vstack#58: the permission to try jumbo (see the field).
    pub fn with_datagram(self, datagram: crate::jxs_link::DatagramSize) -> Self {
        Self { datagram, ..self }
    }

    /// vstack#45: the packet thread's nice (0 = unchanged).
    pub fn with_send_nice(self, send_nice: i32) -> Self {
        Self { send_nice, ..self }
    }

    /// vstack#45: the packet thread's EEVDF slice (`us`, 0 = the kernel's own).
    pub fn with_send_slice_us(self, send_slice_us: u32) -> Self {
        Self {
            send_slice_us,
            ..self
        }
    }

    /// vstack#38: resends for a receiver that holds `hold_ms` (0 = off), at most `cap` datagrams
    /// per frame (0 = 64). The sender keeps the frames that reserve needs: the receiver's held
    /// frames plus one.
    ///
    /// vstack#117: that receiver pins its pictures `hold_ms` later, so a frame that leaves up to
    /// the reserve late still makes its pin. The link then holds as many pictures as whole frame
    /// intervals fit in the reserve (at least `FRAMES_IN_FLIGHT`, at most
    /// `MAX_FRAMES_IN_FLIGHT`), and a host stall costs latency instead of a frame. A camera's
    /// 27 ms hold is under one interval: it keeps 3, because there a frame held back misses the
    /// pin anyway.
    pub fn with_resend(self, hold_ms: u32, cap: u32) -> Self {
        let resend_frames = if hold_ms == 0 {
            0
        } else {
            crate::jxs_link::HoldConfig::new(hold_ms, crate::jxs_link::JXS_FPS as u32).slots as u32
                + 1
        };
        let reserve_frames = (hold_ms as u64 * crate::jxs_link::JXS_FPS / 1000) as usize;
        Self {
            resend_frames,
            resend_cap: cap,
            frames_in_flight: reserve_frames
                .clamp(super::FRAMES_IN_FLIGHT, super::MAX_FRAMES_IN_FLIGHT),
            ..self
        }
    }

    /// The same options sending at `pace_mbps` (0 = automatic).
    pub fn with_pace(self, pace_mbps: u32) -> Self {
        Self { pace_mbps, ..self }
    }
}

/// The "link ON" line's bpp words.
pub fn bpp_mode_text(m: BppMode) -> String {
    match m {
        BppMode::Fixed(b) => format!("{b} bpp (fixed, auto off)"),
        BppMode::Auto { min, max } => format!(
            "auto bpp {min}..={max} (starts at {min}, climbs only on the receiver's reports)"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// vstack#126: the camera's config sets the ceiling, never a way of picking the box does not
    /// have.
    #[test]
    fn a_ceiling_is_a_fixed_bpps_value_and_moves_the_automatic_ones_top() {
        let auto = BppMode::Auto { min: 4, max: 8 };
        assert_eq!((auto.max(), BppMode::Fixed(6).max()), (8, 6));
        assert_eq!(auto.with_max(10), BppMode::Auto { min: 4, max: 10 });
        assert_eq!(auto.with_max(4), BppMode::Auto { min: 4, max: 4 });
        assert_eq!(auto.with_max(3), BppMode::Auto { min: 3, max: 3 });
        assert_eq!(BppMode::Fixed(6).with_max(5), BppMode::Fixed(5));
        assert_eq!(BppMode::Fixed(6).with_max(8), BppMode::Fixed(8));
    }

    #[test]
    fn the_datagram_permission_is_kept_beside_the_other_options() {
        use crate::jxs_link::DatagramSize;
        let o = SenderOptions::new(BppMode::Fixed(8), None).with_pace(700);
        assert_eq!(o.datagram, DatagramSize::DEFAULT, "1472 only by default");
        let j = o.with_datagram(DatagramSize::JUMBO);
        assert_eq!((j.datagram, j.pace_mbps), (DatagramSize::JUMBO, 700));
    }

    #[test]
    fn resends_keep_the_receivers_held_frames_plus_one() {
        let o = SenderOptions::new(BppMode::Fixed(8), None);
        assert_eq!((o.resend_frames, o.resend_cap), (0, 0), "off by default");
        let on = o.with_resend(33, 0);
        assert_eq!((on.resend_frames, on.resend_cap), (5, 0), "4 held + 1");
        assert_eq!(o.with_resend(100, 200).resend_frames, 3 + 3 + 1);
        assert_eq!(o.with_resend(100, 200).resend_cap, 200);
        assert_eq!(o.with_resend(0, 200).resend_frames, 0, "0 = off");
    }

    /// vstack#117: a receiver that holds a reserve pins its pictures that much later, so the link
    /// holds as many pictures as whole frame intervals fit in it, 3 to 8.
    #[test]
    fn the_pool_is_as_deep_as_the_receivers_reserve_allows() {
        use super::super::{FRAMES_IN_FLIGHT, MAX_FRAMES_IN_FLIGHT};
        let o = SenderOptions::new(BppMode::Fixed(8), None);
        assert_eq!(o.frames_in_flight(), FRAMES_IN_FLIGHT, "no reserve");
        let pool = |hold_ms| o.with_resend(hold_ms, 0).frames_in_flight();
        assert_eq!(pool(0), FRAMES_IN_FLIGHT, "resends off");
        assert_eq!(
            pool(27),
            FRAMES_IN_FLIGHT,
            "a camera's hold is under one frame"
        );
        assert_eq!(pool(133), FRAMES_IN_FLIGHT, "3.99 intervals");
        assert_eq!(pool(134), 4, "4.02 intervals");
        assert_eq!(pool(200), 6);
        assert_eq!(pool(266), 7, "7.98 intervals");
        assert_eq!(pool(267), MAX_FRAMES_IN_FLIGHT);
        assert_eq!(
            pool(800),
            MAX_FRAMES_IN_FLIGHT,
            "the program link to the stream"
        );
    }

    #[test]
    fn the_bpp_is_fixed_when_pinned_else_automatic_between_the_bounds() {
        let auto = |lo, hi| BppMode::Auto { min: lo, max: hi };
        assert_eq!(parse_bpp_mode(None, None, None), (auto(4, 8), vec![]));
        assert_eq!(parse_bpp_mode(Some(" "), None, None).0, auto(4, 8));
        assert_eq!(
            parse_bpp_mode(None, Some("5"), Some("10")),
            (auto(5, 10), vec![])
        );
        assert_eq!(parse_bpp_mode(None, Some("6"), Some("6")).0, auto(6, 6));
        // BPP alone pins it: auto off
        assert_eq!(
            parse_bpp_mode(Some("6"), None, None),
            (BppMode::Fixed(6), vec![])
        );
        let (m, w) = parse_bpp_mode(Some("6"), Some("4"), None);
        assert_eq!(m, BppMode::Fixed(6));
        assert!(w[0].contains("ignored"), "{w:?}");
        // a refused pinned value keeps the old default, still fixed
        let (m, w) = parse_bpp_mode(Some("x"), None, None);
        assert_eq!(m, BppMode::Fixed(DEFAULT_BPP));
        assert_eq!(w.len(), 1);
        // a refused bound keeps its default and names its own variable
        let (m, w) = parse_bpp_mode(None, Some("0"), Some("99"));
        assert_eq!(m, auto(4, 8));
        assert!(
            w[0].contains(BPP_MIN_ENV) && w[1].contains(BPP_MAX_ENV),
            "{w:?}"
        );
        // a floor above the ceiling keeps both defaults
        let (m, w) = parse_bpp_mode(None, Some("9"), Some("5"));
        assert_eq!(m, auto(4, 8));
        assert!(w[0].contains("above"), "{w:?}");
        assert_eq!(auto(5, 9).start(), 5);
        assert_eq!(BppMode::Fixed(7).start(), 7);
        assert!(bpp_mode_text(auto(4, 8)).contains("auto bpp 4..=8"));
        assert!(bpp_mode_text(BppMode::Fixed(6)).contains("6 bpp (fixed"));
    }

    #[test]
    fn the_cambox_resend_is_off_unless_a_hold_is_named() {
        let quiet = |h, c| {
            let (hold, cap, w) = parse_resend(h, c);
            assert!(w.is_empty(), "{w:?}");
            (hold, cap)
        };
        assert_eq!(quiet(None, None), (0, 0));
        assert_eq!(quiet(Some(" "), Some("")), (0, 0));
        assert_eq!(quiet(Some(" 70\n"), None), (70, 0));
        assert_eq!(quiet(Some("1000"), Some("4096")), (1000, 4096));
        assert_eq!(quiet(Some("33"), Some("200")), (33, 200));
        // over the receiver's bound: cut as the receiver cuts, so both keep the same reserve
        let (hold, cap, w) = parse_resend(Some("2000"), Some("10"));
        assert_eq!((hold, cap), (1000, 10));
        assert_eq!(
            w,
            ["CAMERA_BOX_JXS_RESEND_HOLD_MS=2000 is over 1000 ms -- cut to 1000, as the receiver does"]
        );
        for big in ["99999999999", "99999999999999999999999"] {
            let (hold, _, w) = parse_resend(Some(big), None);
            assert_eq!(
                hold, 1000,
                "{big}: past any integer is still over the bound"
            );
            assert!(w[0].contains(&format!("={big} is over 1000 ms")), "{w:?}");
        }
        for bad in ["-1", "x", "7.5"] {
            let (hold, cap, w) = parse_resend(Some(bad), Some("10"));
            assert_eq!((hold, cap), (0, 10), "{bad}");
            assert_eq!(
                w,
                [format!("CAMERA_BOX_JXS_RESEND_HOLD_MS='{bad}' is not a whole number of ms -- resends stay off")]
            );
        }
        for bad in ["4097", "-1", "x"] {
            let (hold, cap, w) = parse_resend(Some("70"), Some(bad));
            assert_eq!((hold, cap), (70, 0), "{bad}");
            assert_eq!(
                w,
                [format!("CAMERA_BOX_JXS_RESEND_CAP='{bad}' is not a whole number 0..=4096 -- the default cap (64)")]
            );
        }
        let o = SenderOptions::new(BppMode::Fixed(4), None);
        assert_eq!(
            resend_text(&o),
            "resends off (the receiver holds no reserve)"
        );
        assert_eq!(
            resend_text(&o.with_resend(70, 0)),
            "resends of the last 7 frames, at most 64 datagrams per frame"
        );
        assert_eq!(
            resend_text(&o.with_resend(70, 300)),
            "resends of the last 7 frames, at most 300 datagrams per frame"
        );
    }

    #[test]
    fn the_cambox_pace_is_automatic_unless_set_to_a_bounded_rate() {
        assert_eq!(parse_pace_mbps(None), Ok(0));
        assert_eq!(parse_pace_mbps(Some(" ")), Ok(0));
        assert_eq!(parse_pace_mbps(Some("0")), Ok(0));
        assert_eq!(parse_pace_mbps(Some(" 900\n")), Ok(900));
        assert_eq!(parse_pace_mbps(Some("100")), Ok(100));
        for bad in ["99", "100001", "-5", "x", "9.5"] {
            let e = parse_pace_mbps(Some(bad)).unwrap_err();
            assert!(e.contains(PACE_ENV), "{bad}: {e}");
        }
        let opts = SenderOptions::new(BppMode::Fixed(4), None);
        assert_eq!(opts.pace_mbps, 0, "automatic unless asked");
        assert_eq!(opts.with_pace(900).pace_mbps, 900);
        assert_eq!(opts.with_pace(900).bpp, BppMode::Fixed(4));
        assert!(
            pace_text(0).contains("paced automatically (each frame spread over 80% of its interval, never over 90% of the receiver's link"),
            "{}",
            pace_text(0)
        );
        assert!(
            pace_text(900).contains("paced at 900 Mb/s"),
            "{}",
            pace_text(900)
        );
    }

    /// vstack#182: nice -10 let a monitor's threads (nice 9) hold the encoder's cores for a slice
    /// at a time, so the slowest pictures took 28-58 ms. FIFO ends that, but it also runs ahead of
    /// the kernel workers that copy the capture card's pictures (vstack#119), so a camera takes it
    /// by itself only where they run elsewhere.
    #[test]
    fn a_cameras_encoder_runs_ahead_of_the_box_where_the_copy_workers_do_not_share_its_cores() {
        let own = Ok(Some(crate::affinity::JXS_ENCODER_FIFO_PRIORITY));
        assert_eq!(camera_fifo(None, &[0, 1], Some(&[2])), own);
        assert_eq!(camera_fifo(Some(" "), &[0, 1], Some(&[2, 3])), own);
        for (encoder, workers, why) in [
            (
                &[0, 1][..],
                Some(&[0, 1, 2][..]),
                "the workers share both cores",
            ),
            (&[0, 1], Some(&[1, 2]), "the workers share one core"),
            (&[0, 1], None, "where the workers run is unknown"),
            (&[], Some(&[2]), "the encoder's cores are unknown"),
        ] {
            assert_eq!(camera_fifo(None, encoder, workers), Ok(None), "{why}");
        }
    }

    #[test]
    fn a_named_priority_goes_before_the_cameras_own() {
        for (clear, workers) in [(true, &[2][..]), (false, &[0, 1, 2])] {
            for off in ["0", "off"] {
                assert_eq!(camera_fifo(Some(off), &[0, 1], Some(workers)), Ok(None));
            }
            assert_eq!(
                camera_fifo(Some("7"), &[0, 1], Some(workers)),
                Ok(Some(7)),
                "clear={clear}"
            );
            assert!(camera_fifo(Some("90"), &[0, 1], Some(workers)).is_err());
        }
    }

    #[test]
    fn a_cameras_link_starts_with_the_priority_its_box_allows() {
        let fifo = |env: Option<&str>, workers: &[usize]| {
            crate::jxs_send::EnvSettings::from_box(
                |k| env.filter(|_| k == FIFO_ENV).map(str::to_string),
                &[0, 1],
                Some(workers),
            )
            .options
            .unwrap()
            .fifo
        };
        let own = Some(crate::affinity::JXS_ENCODER_FIFO_PRIORITY);
        assert_eq!(fifo(None, &[2]), own);
        assert_eq!(fifo(None, &[0, 1, 2]), None);
        assert_eq!(fifo(Some("off"), &[2]), None);
        assert_eq!(
            fifo(Some("x"), &[2]),
            None,
            "a refused value is no priority"
        );
    }

    #[test]
    fn the_encoder_fifo_is_opt_in_and_stays_below_the_capture() {
        assert_eq!(parse_fifo_prio(None), Ok(None));
        assert_eq!(parse_fifo_prio(Some("")), Ok(None));
        assert_eq!(parse_fifo_prio(Some("0")), Ok(None));
        assert_eq!(parse_fifo_prio(Some("OFF")), Ok(None));
        assert_eq!(parse_fifo_prio(Some(" 50\n")), Ok(Some(50)));
        assert_eq!(parse_fifo_prio(Some("89")), Ok(Some(89)));
        for bad in ["90", "99", "-1", "x", "5.5"] {
            let e = parse_fifo_prio(Some(bad)).unwrap_err();
            assert!(e.contains(FIFO_ENV), "{bad}: {e}");
        }
        // (JXS_ENCODER_FIFO_PRIORITY < CAPTURE_FIFO_PRIORITY is a const assert in affinity.rs)
        assert_eq!(
            parse_fifo_prio(Some(
                &crate::affinity::JXS_ENCODER_FIFO_PRIORITY.to_string()
            )),
            Ok(Some(crate::affinity::JXS_ENCODER_FIFO_PRIORITY))
        );
    }
}
