//! The health counters (vstack#51): what a verify check reads to grade "seka-neseka". Totals are
//! atomics the threads bump; the status reports them and their rate over the last window.

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::{Duration, Instant};
pub use vdisplay_config::{Rates, Totals, VideoBandwidth};

/// The most draw times kept per rate period (a second holds 60 at 60 fps): later ones in the
/// same period are not counted.
pub const DRAW_SAMPLES: usize = 256;

/// The draw times (µs) since the last read: a fixed array, no allocation per frame (vstack#51).
#[derive(Debug)]
pub struct DrawSamples {
    us: [u32; DRAW_SAMPLES],
    n: usize,
}

impl Default for DrawSamples {
    fn default() -> Self {
        Self {
            us: [0; DRAW_SAMPLES],
            n: 0,
        }
    }
}

impl DrawSamples {
    pub fn push(&mut self, us: u32) {
        if let Some(slot) = self.us.get_mut(self.n) {
            *slot = us;
            self.n += 1;
        }
    }

    /// The median (the upper one of an even count) and the 99th percentile (nearest rank) of
    /// the draws since the last take, which are then forgotten; `None` with none.
    pub fn take(&mut self) -> Option<(f64, f64)> {
        let n = std::mem::take(&mut self.n);
        let s = self.us.get_mut(..n).filter(|s| !s.is_empty())?;
        s.sort_unstable();
        Some((s[n / 2] as f64, s[(n * 99).div_ceil(100) - 1] as f64))
    }
}

/// This process's minor page faults since it started (getrusage `ru_minflt`); 0 if unreadable.
pub fn minor_faults() -> u64 {
    minflt(libc::RUSAGE_SELF)
}

/// The calling thread's minor page faults (a measurement other threads cannot disturb).
pub fn thread_minor_faults() -> u64 {
    minflt(libc::RUSAGE_THREAD)
}

fn minflt(who: libc::c_int) -> u64 {
    rusage(who).map_or(0, |u| u.ru_minflt as u64)
}

fn rusage(who: libc::c_int) -> Option<libc::rusage> {
    let mut u: libc::rusage = unsafe { std::mem::zeroed() };
    (unsafe { libc::getrusage(who, &mut u) } == 0).then_some(u)
}

/// A `timeval` as µs (a negative field, never from the kernel, reads as 0).
fn timeval_us(t: libc::timeval) -> u64 {
    u64::try_from(t.tv_sec).unwrap_or(0) * 1_000_000 + u64::try_from(t.tv_usec).unwrap_or(0)
}

/// This process's CPU time since it started, user + system, every thread (µs, getrusage,
/// vstack#51); 0 if unreadable.
pub fn cpu_us() -> u64 {
    rusage(libc::RUSAGE_SELF).map_or(0, |u| timeval_us(u.ru_utime) + timeval_us(u.ru_stime))
}

/// Where a frame that never showed went (vstack#130): each has its own cause and its own cure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lost {
    /// More came than may wait for the drawer.
    Arrival,
    /// No buffer to draw into.
    Buffer,
    /// More waited drawn than the delay line holds.
    Full,
    /// A newer one was due too when the screen could take one.
    Overtaken,
    /// It was due before a refresh that showed another one.
    Missed,
    /// Its flip failed.
    Flip,
    /// Its wall had no refresh free for it.
    NoRefresh,
}

impl Lost {
    /// How the log says each, in the enum's order.
    pub(crate) const LINE: [&'static str; 7] = [
        "waiting to be drawn",
        "with no buffer",
        "over the delay line's bound",
        "overtaken by a newer due one",
        "due before a refresh already used",
        "in a failed flip",
        "with no refresh free for it on the wall",
    ];
}

/// How often lost frames are logged at most.
pub const LOST_LOG_EVERY: Duration = Duration::from_secs(10);

/// What [`Counters::lost_line`] told last, and when.
#[derive(Debug, Default)]
pub struct Told {
    at: Option<Instant>,
    lost: [u64; Lost::LINE.len()],
    later: u64,
    alone: u64,
}

#[derive(Debug, Default)]
pub struct Counters {
    pub video_received: AtomicU64,
    /// Frames that reached the screen: page flips completed, not frames received.
    pub video_presented: AtomicU64,
    /// Frames never shown: replaced by a newer one first, or lost with a failed flip.
    pub video_dropped: AtomicU64,
    /// The same frames by where they went ([`Lost`]).
    pub lost: [AtomicU64; Lost::LINE.len()],
    /// Frames that could not be drawn (shorter than their size claims): received = presented +
    /// dropped + unreadable (+ the one waiting).
    pub video_unreadable: AtomicU64,
    pub audio_frames: AtomicU64,
    pub audio_underruns: AtomicU64,
    /// Audio dropped because the output could not take it (its queue was full).
    pub audio_overruns: AtomicU64,
    /// Audio frames dropped because the device reopened while they were mapped for it.
    pub audio_reopen_drops: AtomicU64,
    /// Pauses in the sound by the sender's own stamps, and those that arose after its submit
    /// ([`crate::sound_pause`]); one of both counts in both.
    pub audio_pauses_sender: AtomicU64,
    pub audio_pauses_way: AtomicU64,
    /// Times the sound was moved (dropped or padded) to play with the picture.
    pub av_corrections: AtomicU64,
    /// Pictures of a wall shown in another refresh than on its first screen (vstack#130).
    pub wall_apart: AtomicU64,
    /// Pictures of a wall that were ready too late for their due time.
    pub wall_late: AtomicU64,
    /// Pictures of a wall shown a refresh later, theirs being taken (the log's, vstack#130).
    pub wall_later: AtomicU64,
    /// Pictures of a wall that no other output got (the log's).
    pub wall_alone: AtomicU64,
    /// When a picture was last left out because the source is back but shows nothing good yet
    /// (vstack#148).
    pub left_out: std::sync::Mutex<Option<Instant>>,
    /// The sound's delay (queued + the device's) minus the picture's measured arrival-to-flip
    /// delay (µs, + = the sound is late); 0 while no picture is shown or no device plays.
    pub av_offset_us: AtomicI64,
    /// The sound's own delay: a frame's arrival to its last sample at the device's output (the
    /// queue + the device, µs); 0 while no device plays (a playing one always has a delay).
    pub sound_delay_us: AtomicI64,
    /// How far the sound's rate is moved to the device's clock (milli-ppm, + = the device is
    /// the faster one; vstack#51); 0 while no device plays.
    pub sound_rate_mppm: AtomicI64,
    /// The picture's arrival to its flip (its path + the hold, µs); 0 until a frame is shown.
    pub picture_delay_us: AtomicI64,
    /// How long the picture waits for the sound (µs).
    pub picture_hold_us: AtomicI64,
    /// The limiter's deepest gain reduction over the last window (milli-dB, 0 or negative).
    pub limiter_reduction_mdb: AtomicI64,
    /// Why the console could not be put in graphics mode (`None` = hidden, or no console).
    pub console_error: std::sync::Mutex<Option<String>>,
    /// The NDI source connected now (`None` while not connected).
    pub ndi_source_name: std::sync::Mutex<Option<String>>,
    /// The copies into the output's back buffer since the last rate reading.
    pub draws: std::sync::Mutex<DrawSamples>,
    /// What the connected NDI receiver takes: its pixel format (the library's name) and stream
    /// (`None` while not connected, vstack#51).
    pub receive: std::sync::Mutex<Option<(&'static str, VideoBandwidth)>>,
    /// The open HDMI output's buffer format (`None` while no output is open, vstack#51).
    pub output_format: std::sync::Mutex<Option<&'static str>>,
    /// The size of the last NDI frame given to the drawer, `width << 32 | height` (0 = none since
    /// the source connected, vstack#51): a size other than the output's is a scaled draw.
    pub ndi_frame: AtomicU64,
    /// The open output as the log names it, `card connector WxH@Hz` (`None` while none is
    /// open, vstack#67).
    pub output: std::sync::Mutex<Option<String>>,
    /// Why the output does not open, or what is wrong with the open one (vstack#216).
    pub output_problem: std::sync::Mutex<Option<String>>,
}

impl Counters {
    /// Note the connected NDI source (`None` = disconnected).
    pub fn set_source(&self, name: Option<String>) {
        *self
            .ndi_source_name
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = name;
    }

    /// Note what the connected receiver takes (`None` = disconnected).
    pub fn set_receive(&self, r: Option<(&'static str, VideoBandwidth)>) {
        *self.receive.lock().unwrap_or_else(|e| e.into_inner()) = r;
    }

    pub fn receive(&self) -> Option<(&'static str, VideoBandwidth)> {
        *self.receive.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The last picture stays though the source is back, or did until just now: the rates `health`
    /// is judged on follow a second later.
    pub fn returning(&self, now: Instant) -> bool {
        let last = *self.left_out.lock().unwrap_or_else(|e| e.into_inner());
        last.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(2))
    }

    /// Note the open output's buffer format (`None` = no output).
    pub fn set_output_format(&self, f: Option<&'static str>) {
        *self.output_format.lock().unwrap_or_else(|e| e.into_inner()) = f;
    }

    /// Note the open output (`None` = none).
    pub fn set_output(&self, o: Option<String>) {
        *self.output.lock().unwrap_or_else(|e| e.into_inner()) = o;
    }

    pub fn output(&self) -> Option<String> {
        self.output
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Note what is wrong with the output (`None` = nothing, vstack#216).
    pub fn set_output_problem(&self, p: Option<String>) {
        *self
            .output_problem
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = p;
    }

    pub fn output_problem(&self) -> Option<String> {
        self.output_problem
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Note the size of a frame the source sent (each frame: one relaxed store); `None` = none
    /// since the source connected.
    pub fn set_ndi_frame(&self, size: Option<(usize, usize)>) {
        let packed = size.map_or(0, |(w, h)| ((w as u64) << 32) + h as u64);
        self.ndi_frame.store(packed, Ordering::Relaxed);
    }

    /// The last frame's size as the status shows it, `WxH`; `None` while none arrived.
    pub fn ndi_frame(&self) -> Option<String> {
        match self.ndi_frame.load(Ordering::Relaxed) {
            0 => None,
            p => Some(format!("{}x{}", p >> 32, p & 0xffff_ffff)),
        }
    }

    pub fn output_format(&self) -> Option<&'static str> {
        *self.output_format.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn source(&self) -> Option<String> {
        self.ndi_source_name
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// One frame's draw (its copy into the back buffer) took `d`.
    pub fn note_draw(&self, d: Duration) {
        let us = u32::try_from(d.as_micros()).unwrap_or(u32::MAX);
        self.draws
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(us);
    }

    /// The draws since the last call as (median, p99) µs, forgotten after.
    pub fn take_draws(&self) -> Option<(f64, f64)> {
        self.draws.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    pub fn totals(&self) -> Totals {
        let r = |a: &AtomicU64| a.load(Ordering::Relaxed);
        Totals {
            video_received: r(&self.video_received),
            video_presented: r(&self.video_presented),
            video_dropped: r(&self.video_dropped),
            video_unreadable: r(&self.video_unreadable),
            audio_frames: r(&self.audio_frames),
            audio_underruns: r(&self.audio_underruns),
            audio_overruns: r(&self.audio_overruns),
            audio_reopen_drops: r(&self.audio_reopen_drops),
            audio_pauses_sender: r(&self.audio_pauses_sender),
            audio_pauses_way: r(&self.audio_pauses_way),
            av_corrections: r(&self.av_corrections),
            wall_apart: r(&self.wall_apart),
            wall_late: r(&self.wall_late),
            minor_faults: minor_faults(),
            cpu_us: cpu_us(),
        }
    }

    /// `n` frames never show: they went at `place`.
    pub fn lose(&self, place: Lost, n: u64) {
        Self::add(&self.video_dropped, n);
        Self::add(&self.lost[place as usize], n);
    }

    /// The frames lost since the last line, by place, those a wall showed a refresh later, and
    /// those no other output got; `None` for none, or within [`LOST_LOG_EVERY`] of it (they add up meanwhile).
    pub fn lost_line(&self, told: &mut Told, now: Instant) -> Option<String> {
        let soon = |t| now.saturating_duration_since(t) < LOST_LOG_EVERY;
        if told.at.is_some_and(soon) {
            return None;
        }
        let lost = self.lost.each_ref().map(|a| a.load(Ordering::Relaxed));
        let parts: Vec<String> = (lost.iter().zip(told.lost).zip(Lost::LINE))
            .filter(|((now, before), _)| *now > before)
            .map(|((now, before), what)| format!("{} {what}", now - before))
            .collect();
        let [later, alone] =
            [&self.wall_later, &self.wall_alone].map(|a| a.load(Ordering::Relaxed));
        let mut line = Vec::new();
        if !parts.is_empty() {
            line.push(format!("pictures not shown: {}", parts.join(", ")));
        }
        if later > told.later {
            let n = later - told.later;
            line.push(format!("{n} shown a refresh later, theirs was taken"));
        }
        if alone > told.alone {
            let n = alone - told.alone;
            line.push(format!("{n} that no other output got"));
        }
        if line.is_empty() {
            return None;
        }
        *told = Told {
            at: Some(now),
            lost,
            later,
            alone,
        };
        Some(format!("video: {}", line.join("; ")))
    }

    pub fn add(counter: &AtomicU64, n: u64) {
        counter.fetch_add(n, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_screen_counts_as_returning_for_two_seconds_after_a_picture_left_out() {
        let c = Counters::default();
        let t = Instant::now();
        assert!(!c.returning(t));
        *c.left_out.lock().unwrap() = Some(t);
        assert!(c.returning(t + Duration::from_millis(1_999)));
        assert!(!c.returning(t + Duration::from_secs(2)));
    }

    #[test]
    fn totals_read_every_counter() {
        let c = Counters::default();
        Counters::add(&c.video_received, 1);
        Counters::add(&c.video_presented, 2);
        Counters::add(&c.video_dropped, 3);
        Counters::add(&c.video_unreadable, 8);
        Counters::add(&c.audio_frames, 4);
        Counters::add(&c.audio_underruns, 5);
        Counters::add(&c.audio_overruns, 6);
        Counters::add(&c.audio_reopen_drops, 9);
        Counters::add(&c.audio_pauses_sender, 10);
        Counters::add(&c.audio_pauses_way, 11);
        Counters::add(&c.av_corrections, 7);
        let got = c.totals();
        // the process's own faults: some by now, never fewer on the next read
        assert!(got.minor_faults > 0);
        assert!(c.totals().minor_faults >= got.minor_faults);
        assert_eq!(
            got,
            Totals {
                video_received: 1,
                video_presented: 2,
                video_dropped: 3,
                video_unreadable: 8,
                audio_frames: 4,
                audio_underruns: 5,
                audio_overruns: 6,
                audio_reopen_drops: 9,
                audio_pauses_sender: 10,
                audio_pauses_way: 11,
                av_corrections: 7,
                wall_apart: 0,
                wall_late: 0,
                minor_faults: got.minor_faults,
                cpu_us: got.cpu_us,
            }
        );
    }

    #[test]
    fn lost_frames_are_told_by_place_once_a_while() {
        let c = Counters::default();
        let (mut told, t) = (Told::default(), Instant::now());
        assert_eq!(c.lost_line(&mut told, t), None);
        c.lose(Lost::Missed, 2);
        c.lose(Lost::Arrival, 1);
        c.lose(Lost::Buffer, 0);
        assert_eq!(c.video_dropped.load(Ordering::Relaxed), 3);
        assert_eq!(
            c.lost_line(&mut told, t).as_deref(),
            Some("video: pictures not shown: 1 waiting to be drawn, 2 due before a refresh already used")
        );
        c.lose(Lost::Missed, 1);
        let soon = t + LOST_LOG_EVERY - Duration::from_nanos(1);
        assert_eq!(c.lost_line(&mut told, soon), None);
        c.lose(Lost::Missed, 3);
        assert_eq!(
            c.lost_line(&mut told, t + LOST_LOG_EVERY).as_deref(),
            Some("video: pictures not shown: 4 due before a refresh already used")
        );
        assert_eq!(c.lost_line(&mut told, t + 3 * LOST_LOG_EVERY), None);
    }

    #[test]
    fn pictures_a_wall_showed_later_are_told_too() {
        let c = Counters::default();
        let (mut told, t) = (Told::default(), Instant::now());
        c.wall_alone.store(4, Ordering::Relaxed);
        Counters::add(&c.wall_later, 3);
        assert_eq!(
            c.lost_line(&mut told, t).as_deref(),
            Some("video: 3 shown a refresh later, theirs was taken; 4 that no other output got")
        );
        assert_eq!(c.lost_line(&mut told, t + LOST_LOG_EVERY), None);
        Counters::add(&c.wall_later, 2);
        c.wall_alone.store(5, Ordering::Relaxed);
        c.lose(Lost::NoRefresh, 1);
        assert_eq!(
            c.lost_line(&mut told, t + LOST_LOG_EVERY).as_deref(),
            Some(
                "video: pictures not shown: 1 with no refresh free for it on the wall; 2 shown a \
                 refresh later, theirs was taken; 1 that no other output got"
            )
        );
    }

    #[test]
    fn pictures_no_other_output_got_are_told_by_themselves_and_with_lost_pictures() {
        let c = Counters::default();
        let (mut told, t) = (Told::default(), Instant::now());
        c.wall_alone.store(4, Ordering::Relaxed);
        assert_eq!(
            c.lost_line(&mut told, t).as_deref(),
            Some("video: 4 that no other output got")
        );
        assert_eq!(c.lost_line(&mut told, t + LOST_LOG_EVERY), None);
        c.wall_alone.store(6, Ordering::Relaxed);
        c.lose(Lost::NoRefresh, 1);
        assert_eq!(
            c.lost_line(&mut told, t + LOST_LOG_EVERY).as_deref(),
            Some(
                "video: pictures not shown: 1 with no refresh free for it on the wall; 2 that no \
                 other output got"
            )
        );
    }

    /// Touching fresh pages counts their faults, in the process's and in the thread's counter.
    #[test]
    fn minor_faults_count_touched_fresh_pages() {
        const PAGES: usize = 64;
        let len = PAGES * 4096;
        let (before, thread_before) = (minor_faults(), thread_minor_faults());
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert_ne!(p, libc::MAP_FAILED);
        for i in 0..PAGES {
            unsafe { p.cast::<u8>().add(i * 4096).write_volatile(1) };
        }
        let (after, thread_after) = (minor_faults(), thread_minor_faults());
        unsafe { libc::munmap(p, len) };
        assert!(after - before >= PAGES as u64, "{before} -> {after}");
        assert!(
            thread_after - thread_before >= PAGES as u64,
            "{thread_before} -> {thread_after}"
        );
        // the process counts every thread's faults, never fewer than this one's
        assert!(after >= thread_after);
    }

    /// vstack#51: the process's CPU time grows by at least what a busy thread spent (the
    /// thread's own CPU time, so a loaded machine taking the thread off the CPU changes nothing),
    /// and a timeval reads as µs.
    #[test]
    fn cpu_time_counts_a_busy_thread() {
        let thread_us = || {
            let u = rusage(libc::RUSAGE_THREAD).unwrap();
            timeval_us(u.ru_utime) + timeval_us(u.ru_stime)
        };
        let (before, thread_before) = (cpu_us(), thread_us());
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let mut x = 0u64;
        while thread_us() - thread_before < 100_000 {
            assert!(std::time::Instant::now() < deadline, "no CPU in 30 s");
            for _ in 0..10_000 {
                x = std::hint::black_box(x.wrapping_mul(6364136223846793005).wrapping_add(1));
            }
        }
        let spent = thread_us() - thread_before;
        let after = cpu_us();
        assert!(
            after - before >= spent,
            "{before} -> {after}, thread {spent}"
        );
        // the sum of user and system time, read between two raw readings of the same
        let self_us = || {
            let u = rusage(libc::RUSAGE_SELF).unwrap();
            timeval_us(u.ru_utime) + timeval_us(u.ru_stime)
        };
        let (lo, now, hi) = (self_us(), cpu_us(), self_us());
        assert!(lo <= now && now <= hi, "{lo} <= {now} <= {hi}");
        assert!(Counters::default().totals().cpu_us >= after);
        assert_eq!(
            timeval_us(libc::timeval {
                tv_sec: 2,
                tv_usec: 345_678
            }),
            2_345_678
        );
        assert_eq!(
            timeval_us(libc::timeval {
                tv_sec: -1,
                tv_usec: -5
            }),
            0
        );
    }

    #[test]
    fn the_receive_and_the_output_format_are_noted() {
        let c = Counters::default();
        assert_eq!((c.receive(), c.output_format()), (None, None));
        c.set_receive(Some(("UYVY_BGRA", VideoBandwidth::Preview)));
        c.set_output_format(Some("UYVY"));
        assert_eq!(c.receive(), Some(("UYVY_BGRA", VideoBandwidth::Preview)));
        assert_eq!(c.output_format(), Some("UYVY"));
        c.set_receive(None);
        c.set_output_format(None);
        assert_eq!((c.receive(), c.output_format()), (None, None));
        // vstack#67: the open output, by its label
        assert_eq!(c.output(), None);
        c.set_output(Some("/dev/dri/card0 HDMI-A-2 1920x1080@50".into()));
        assert_eq!(
            c.output().as_deref(),
            Some("/dev/dri/card0 HDMI-A-2 1920x1080@50")
        );
        c.set_output(None);
        assert_eq!(c.output(), None);
        // vstack#216: what is wrong with it
        assert_eq!(c.output_problem(), None);
        c.set_output_problem(Some("no DRM card found".into()));
        assert_eq!(c.output_problem().as_deref(), Some("no DRM card found"));
        c.set_output_problem(None);
        assert_eq!(c.output_problem(), None);
        // vstack#51: the source's frame size, which tells a scaled draw
        assert_eq!(c.ndi_frame(), None);
        c.set_ndi_frame(Some((1280, 720)));
        assert_eq!(c.ndi_frame().as_deref(), Some("1280x720"));
        c.set_ndi_frame(Some((3840, 2160)));
        assert_eq!(c.ndi_frame().as_deref(), Some("3840x2160"));
        c.set_ndi_frame(None);
        assert_eq!(c.ndi_frame(), None);
    }

    #[test]
    fn draws_give_median_and_p99_then_start_over() {
        let mut d = DrawSamples::default();
        assert_eq!(d.take(), None);
        for us in [50, 10, 40, 20, 30] {
            d.push(us);
        }
        // sorted 10 20 30 40 50: median the 3rd, p99 = rank ceil(4.95) = 5
        assert_eq!(d.take(), Some((30.0, 50.0)));
        assert_eq!(d.take(), None, "forgotten after a take");
        // 100 draws: rank 99 of 1..=100 is 99, the median the upper one (51)
        for us in (1..=100).rev() {
            d.push(us);
        }
        assert_eq!(d.take(), Some((51.0, 99.0)));
        // two: the upper median, p99 the larger
        d.push(7);
        d.push(3);
        assert_eq!(d.take(), Some((7.0, 7.0)));
    }

    #[test]
    fn draws_past_the_bound_are_not_kept() {
        let mut d = DrawSamples::default();
        for _ in 0..DRAW_SAMPLES {
            d.push(1);
        }
        d.push(1_000_000);
        assert_eq!(d.take(), Some((1.0, 1.0)));
    }

    #[test]
    fn counters_take_the_draws_noted() {
        let c = Counters::default();
        c.note_draw(Duration::from_micros(1500));
        c.note_draw(Duration::from_micros(500));
        c.note_draw(Duration::from_secs(10_000));
        assert_eq!(c.take_draws(), Some((1500.0, u32::MAX as f64)));
        assert_eq!(c.take_draws(), None);
    }
}
