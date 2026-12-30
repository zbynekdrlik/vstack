//! Issue 1501: the cameraman preview's source switch and the local-camera frame tap.
//!
//! After every start the HDMI preview shows the picture the camera's settings name (vstack#179), the
//! strih NDI feed where they name none. A double press of the power button moves [`PreviewSwitch`] on: strih, the local camera, the local camera over the
//! strih tiles (vstack#119, layout 3), strih again. While it shows the camera, the capture thread
//! offers every second emitted frame to [`PreviewTap`]: one row memcpy into a free slot under
//! `try_lock`, a busy slot is a counted skip, never a wait. The display thread takes the newest
//! frame. While the switch says strih, `offer` returns after one atomic load.
//! Pure std, no I/O, so it unit-tests on default features.

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

/// Owner 13.11.2026: the preview switches by a command too, not only the button (an injected KEY_POWER
/// also reaches logind, which powers the box off). `systemctl kill -s SIGUSR1 --kill-whom=main
/// camera-box` = one double press: the handler only stores this flag, the power-button loop takes it.
static PREVIEW_TOGGLE_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Ask for one preview flip (what the SIGUSR1 handler does).
pub fn request_preview_toggle() {
    PREVIEW_TOGGLE_REQUESTED.store(true, Ordering::Relaxed);
}

/// Take a pending flip request: true once per request.
pub fn take_preview_toggle_request() -> bool {
    PREVIEW_TOGGLE_REQUESTED.swap(false, Ordering::Relaxed)
}

#[cfg(target_os = "linux")]
static PREVIEW_SIGNAL_INSTALLED: std::sync::Once = std::sync::Once::new();

/// The SIGUSR1 handler: async-signal-safe, its whole body is one atomic store.
#[cfg(target_os = "linux")]
extern "C" fn handle_preview_toggle_signal(_sig: libc::c_int) {
    request_preview_toggle();
}

/// Install the SIGUSR1 handler (idempotent; a no-op off Linux).
pub fn install_preview_toggle_signal() {
    #[cfg(target_os = "linux")]
    PREVIEW_SIGNAL_INSTALLED.call_once(|| {
        // SAFETY: a standard sigaction with a zeroed struct; the handler only stores an atomic flag.
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = handle_preview_toggle_signal as *const () as libc::sighandler_t;
            sa.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut sa.sa_mask);
            if libc::sigaction(libc::SIGUSR1, &sa, std::ptr::null_mut()) != 0 {
                tracing::warn!(
                    "preview: could not install the SIGUSR1 preview toggle (issue 1501)"
                );
            }
        }
    });
}

/// Which picture the cameraman preview shows; in the settings by its [`PreviewSource::mode`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PreviewSource {
    /// The strih NDI feed (`STRIH-SNV (interkom)`).
    #[default]
    #[serde(rename = "interkom")]
    Strih,
    /// The camera this box grabs.
    #[serde(rename = "camera")]
    Local,
    /// vstack#119, layout 3: the camera this box grabs with autofocus's faces on it, over a row of
    /// four tiles cut from the strih interkom feed (Ableset, Camera info, PVW, PGM).
    #[serde(rename = "camera_info")]
    CameraAndInfo,
}

impl PreviewSource {
    /// The next picture of the double-press cycle.
    pub fn next(self) -> Self {
        match self {
            PreviewSource::Strih => PreviewSource::Local,
            PreviewSource::Local => PreviewSource::CameraAndInfo,
            PreviewSource::CameraAndInfo => PreviewSource::Strih,
        }
    }

    /// Whether the preview draws the local camera, so the capture thread feeds the tap.
    pub fn shows_camera(self) -> bool {
        self != PreviewSource::Strih
    }

    /// video.json's `display.mode`.
    pub fn mode(self) -> &'static str {
        match self {
            PreviewSource::Strih => "interkom",
            PreviewSource::Local => "camera",
            PreviewSource::CameraAndInfo => "camera_info",
        }
    }

    /// For the log line of a double press.
    pub fn describe(self) -> &'static str {
        match self {
            PreviewSource::Strih => "the strih NDI feed",
            PreviewSource::Local => "the LOCAL camera",
            PreviewSource::CameraAndInfo => {
                "the LOCAL camera over Ableset, Camera info, PVW and PGM (layout 3)"
            }
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => PreviewSource::Local,
            2 => PreviewSource::CameraAndInfo,
            _ => PreviewSource::Strih,
        }
    }

    fn as_u8(self) -> u8 {
        match self {
            PreviewSource::Strih => 0,
            PreviewSource::Local => 1,
            PreviewSource::CameraAndInfo => 2,
        }
    }
}

/// The shared switch: the button thread moves it on, the capture and display threads read it.
#[derive(Debug, Default)]
pub struct PreviewSwitch {
    source: AtomicU8,
    /// The picture after a start (vstack#179).
    start: AtomicU8,
}

impl PreviewSwitch {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn source(&self) -> PreviewSource {
        PreviewSource::from_u8(self.source.load(Ordering::Relaxed))
    }

    /// Move on to the next picture of the cycle; returns the new one. Only the button thread
    /// calls it, so a plain load and store cannot lose a press.
    pub fn toggle(&self) -> PreviewSource {
        let next = self.source().next();
        self.source.store(next.as_u8(), Ordering::Relaxed);
        next
    }

    /// Back to the picture of a start (vstack#134: the camera was switched off).
    pub fn reset(&self) {
        let start = self.start.load(Ordering::Relaxed);
        self.source.store(start, Ordering::Relaxed);
    }

    /// The picture after a start (vstack#179). Another one than so far shows at once; the same one
    /// leaves what a double press chose.
    pub fn set_start(&self, start: PreviewSource) {
        if self.start.swap(start.as_u8(), Ordering::Relaxed) != start.as_u8() {
            self.reset();
        }
    }
}

/// One packed frame (no row padding) as the capture delivered it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TapFrame {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// The FourCC as the display reads it (`u32::from_le_bytes(*b"YUYV")`).
    pub fourcc: u32,
    /// Increases with every frame put into the tap.
    pub seq: u64,
}

/// What a capture-thread offer did (for the counters and the tests).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfferResult {
    /// The switch says strih: nothing copied.
    Inactive,
    /// The odd frame of the 60 -> 30 fps thinning: nothing copied.
    Thinned,
    /// The display holds the slot right now: skipped, counted.
    Busy,
    /// The frame does not fit `stride * height` or has a zero size: skipped, counted.
    Malformed,
    /// Copied into the slot.
    Stored,
}

/// The latest-frame mailbox between the capture thread and the display thread.
#[derive(Debug)]
pub struct PreviewTap {
    switch: Arc<PreviewSwitch>,
    slot: Mutex<TapFrame>,
    offers: AtomicU64,
    stored: AtomicU64,
    busy: AtomicU64,
    malformed: AtomicU64,
}

impl PreviewTap {
    pub fn new(switch: Arc<PreviewSwitch>) -> Arc<Self> {
        Arc::new(Self {
            switch,
            slot: Mutex::new(TapFrame::default()),
            offers: AtomicU64::new(0),
            stored: AtomicU64::new(0),
            busy: AtomicU64::new(0),
            malformed: AtomicU64::new(0),
        })
    }

    pub fn switch(&self) -> &Arc<PreviewSwitch> {
        &self.switch
    }

    /// Capture thread: offer one emitted frame. Never blocks.
    pub fn offer(
        &self,
        data: &[u8],
        width: u32,
        height: u32,
        stride: u32,
        fourcc: u32,
    ) -> OfferResult {
        if !self.switch.source().shows_camera() {
            return OfferResult::Inactive;
        }
        let n = self.offers.fetch_add(1, Ordering::Relaxed);
        if n % 2 == 1 {
            return OfferResult::Thinned;
        }
        let row = (width as usize) * 2;
        let stride = stride as usize;
        if width == 0 || height == 0 || stride < row || data.len() < stride * height as usize {
            self.malformed.fetch_add(1, Ordering::Relaxed);
            return OfferResult::Malformed;
        }
        let Ok(mut slot) = self.slot.try_lock() else {
            self.busy.fetch_add(1, Ordering::Relaxed);
            return OfferResult::Busy;
        };
        slot.data.resize(row * height as usize, 0);
        if stride == row {
            slot.data.copy_from_slice(&data[..row * height as usize]);
        } else {
            for (y, dst) in slot.data.chunks_exact_mut(row).enumerate() {
                dst.copy_from_slice(&data[y * stride..y * stride + row]);
            }
        }
        slot.width = width;
        slot.height = height;
        slot.fourcc = fourcc;
        slot.seq = self.stored.fetch_add(1, Ordering::Relaxed) + 1;
        OfferResult::Stored
    }

    /// Display thread: copy the newest frame into `out` when it is newer than `out.seq`.
    /// Returns whether `out` changed.
    pub fn take_newer(&self, out: &mut TapFrame) -> bool {
        let slot = match self.slot.lock() {
            Ok(s) => s,
            Err(p) => p.into_inner(),
        };
        if slot.seq == 0 || slot.seq == out.seq {
            return false;
        }
        out.data.clear();
        out.data.extend_from_slice(&slot.data);
        out.width = slot.width;
        out.height = slot.height;
        out.fourcc = slot.fourcc;
        out.seq = slot.seq;
        true
    }

    /// `(stored, busy, malformed)` since the start.
    pub fn counters(&self) -> (u64, u64, u64) {
        (
            self.stored.load(Ordering::Relaxed),
            self.busy.load(Ordering::Relaxed),
            self.malformed.load(Ordering::Relaxed),
        )
    }
}

/// YUYV (Y0 U Y1 V) to UYVY (U Y0 V Y1), byte pairs swapped; the display renders UYVY. A trailing
/// odd byte is dropped.
pub fn yuyv_to_uyvy(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len() & !1);
    for pair in src.as_chunks::<2>().0 {
        out.push(pair[1]);
        out.push(pair[0]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const YUYV: u32 = u32::from_le_bytes(*b"YUYV");

    /// vstack#134: a camera switched on again shows the strih picture, as after a start.
    #[test]
    fn a_reset_goes_back_to_the_strih_picture() {
        let switch = PreviewSwitch::new();
        assert_ne!(switch.toggle(), PreviewSource::Strih);
        switch.reset();
        assert_eq!(switch.source(), PreviewSource::Strih);
    }

    /// vstack#179 (owner 26.12.2026, cam5 starts on layout 3).
    #[test]
    fn a_start_shows_the_set_picture_and_the_button_still_moves_on() {
        let switch = PreviewSwitch::new();
        switch.set_start(PreviewSource::CameraAndInfo);
        assert_eq!(switch.source(), PreviewSource::CameraAndInfo, "at once");
        assert_eq!(switch.toggle(), PreviewSource::Strih);
        // the setting written again is no change
        switch.set_start(PreviewSource::CameraAndInfo);
        assert_eq!(switch.source(), PreviewSource::Strih);
        assert_eq!(switch.toggle(), PreviewSource::Local);
        switch.reset();
        assert_eq!(switch.source(), PreviewSource::CameraAndInfo);
        switch.set_start(PreviewSource::Strih);
        assert_eq!(switch.source(), PreviewSource::Strih);
    }

    /// Owner 13.11.2026: switch the preview by a command, not the button. One request = one flip, taken
    /// once; a real SIGUSR1 after the install is a request (the handler only stores the flag).
    #[test]
    fn a_preview_toggle_request_is_taken_once_and_sigusr1_makes_one_1501() {
        let _ = take_preview_toggle_request();
        assert!(!take_preview_toggle_request());
        request_preview_toggle();
        assert!(take_preview_toggle_request());
        assert!(
            !take_preview_toggle_request(),
            "one request flips the preview once"
        );
        install_preview_toggle_signal();
        install_preview_toggle_signal(); // idempotent
        #[cfg(target_os = "linux")]
        {
            // SAFETY: raise is a plain POSIX call; the installed handler only stores an atomic flag.
            assert_eq!(unsafe { libc::raise(libc::SIGUSR1) }, 0);
            assert!(
                take_preview_toggle_request(),
                "SIGUSR1 is a preview toggle request"
            );
        }
    }

    fn frame(width: u32, height: u32, stride: u32, fill: u8) -> Vec<u8> {
        let mut v = vec![0xEE; (stride * height) as usize];
        for y in 0..height {
            for x in 0..width * 2 {
                v[(y * stride + x) as usize] = fill.wrapping_add((y * 7 + x) as u8);
            }
        }
        v
    }

    #[test]
    fn yuyv_becomes_uyvy_pair_by_pair() {
        // Y0=10 U=20 Y1=30 V=40 -> U Y0 V Y1
        assert_eq!(
            yuyv_to_uyvy(&[10, 20, 30, 40, 11, 21]),
            vec![20, 10, 40, 30, 21, 11]
        );
        assert_eq!(yuyv_to_uyvy(&[1, 2, 3]), vec![2, 1]);
        assert!(yuyv_to_uyvy(&[]).is_empty());
    }

    /// vstack#119 (owner 21.12.2026): a double press moves on strih -> camera -> layout 3 -> strih.
    #[test]
    fn the_switch_starts_on_strih_and_cycles_through_the_three_pictures() {
        let s = PreviewSwitch::new();
        assert_eq!(s.source(), PreviewSource::Strih);
        assert_eq!(s.toggle(), PreviewSource::Local);
        assert_eq!(s.source(), PreviewSource::Local);
        assert_eq!(s.toggle(), PreviewSource::CameraAndInfo);
        assert_eq!(s.source(), PreviewSource::CameraAndInfo);
        assert_eq!(s.toggle(), PreviewSource::Strih);
        assert_eq!(s.source(), PreviewSource::Strih);
    }

    #[test]
    fn each_picture_names_its_mode_and_whether_it_shows_the_camera() {
        let all = [
            PreviewSource::Strih,
            PreviewSource::Local,
            PreviewSource::CameraAndInfo,
        ];
        assert_eq!(
            all.map(PreviewSource::mode),
            ["interkom", "camera", "camera_info"]
        );
        assert_eq!(all.map(PreviewSource::shows_camera), [false, true, true]);
        assert_eq!(
            all.map(PreviewSource::describe),
            [
                "the strih NDI feed",
                "the LOCAL camera",
                "the LOCAL camera over Ableset, Camera info, PVW and PGM (layout 3)"
            ]
        );
        for p in all {
            assert_eq!(PreviewSource::from_u8(p.as_u8()), p);
        }
        assert_eq!(PreviewSource::from_u8(7), PreviewSource::Strih);
    }

    #[test]
    fn layout_3_feeds_the_tap_like_the_local_camera() {
        let s = PreviewSwitch::new();
        s.toggle();
        s.toggle();
        assert_eq!(s.source(), PreviewSource::CameraAndInfo);
        let tap = PreviewTap::new(s);
        let f = frame(4, 2, 8, 1);
        assert_eq!(tap.offer(&f, 4, 2, 8, YUYV), OfferResult::Stored);
        let mut out = TapFrame::default();
        assert!(tap.take_newer(&mut out));
        assert_eq!(out.data, f);
    }

    #[test]
    fn nothing_is_copied_while_the_switch_says_strih() {
        let tap = PreviewTap::new(PreviewSwitch::new());
        let f = frame(4, 2, 8, 1);
        assert_eq!(tap.offer(&f, 4, 2, 8, YUYV), OfferResult::Inactive);
        let mut out = TapFrame::default();
        assert!(!tap.take_newer(&mut out));
        assert_eq!(tap.counters(), (0, 0, 0));
    }

    /// vstack#205: 4 MB a picture, 30 a second, beside the capture.
    #[test]
    fn the_display_takes_the_picture_s_own_memory_and_copies_nothing() {
        let s = PreviewSwitch::new();
        s.toggle();
        let tap = PreviewTap::new(s);
        let mut out = TapFrame::default();
        let mut next = |tag| {
            let f = frame(4, 2, 8, tag);
            assert_eq!(tap.offer(&f, 4, 2, 8, YUYV), OfferResult::Stored);
            assert_eq!(tap.offer(&f, 4, 2, 8, YUYV), OfferResult::Thinned);
            assert!(tap.take_newer(&mut out));
            assert_eq!(out.data, f);
            // the older picture that lies in the slot now is not a newer one
            assert!(!tap.take_newer(&mut out));
            assert_eq!(out.data, f);
            out.data.as_ptr()
        };
        let (first, second) = (next(1), next(50));
        assert_ne!(first, second);
        // the two change places from then on
        assert_eq!((next(99), next(120)), (first, second));
    }

    #[test]
    fn every_second_frame_is_stored_and_the_display_gets_the_newest() {
        let s = PreviewSwitch::new();
        s.toggle();
        let tap = PreviewTap::new(s);
        let a = frame(4, 2, 8, 1);
        let b = frame(4, 2, 8, 50);
        let c = frame(4, 2, 8, 99);
        assert_eq!(tap.offer(&a, 4, 2, 8, YUYV), OfferResult::Stored);
        assert_eq!(tap.offer(&b, 4, 2, 8, YUYV), OfferResult::Thinned);
        assert_eq!(tap.offer(&c, 4, 2, 8, YUYV), OfferResult::Stored);
        let mut out = TapFrame::default();
        assert!(tap.take_newer(&mut out));
        assert_eq!(out.data, c);
        assert_eq!(
            (out.width, out.height, out.fourcc, out.seq),
            (4, 2, YUYV, 2)
        );
        assert!(!tap.take_newer(&mut out), "nothing newer");
    }

    #[test]
    fn row_padding_is_dropped() {
        let s = PreviewSwitch::new();
        s.toggle();
        let tap = PreviewTap::new(s);
        let f = frame(3, 2, 10, 5);
        assert_eq!(tap.offer(&f, 3, 2, 10, YUYV), OfferResult::Stored);
        let mut out = TapFrame::default();
        tap.take_newer(&mut out);
        assert_eq!(out.data.len(), 12);
        assert_eq!(&out.data[..6], &f[..6]);
        assert_eq!(&out.data[6..], &f[10..16]);
        assert!(!out.data.contains(&0xEE));
    }

    #[test]
    fn a_held_slot_is_a_counted_skip_never_a_wait() {
        let s = PreviewSwitch::new();
        s.toggle();
        let tap = PreviewTap::new(s);
        let f = frame(4, 2, 8, 1);
        let guard = tap.slot.lock().unwrap();
        assert_eq!(tap.offer(&f, 4, 2, 8, YUYV), OfferResult::Busy);
        drop(guard);
        assert_eq!(tap.counters(), (0, 1, 0));
    }

    #[test]
    fn a_short_or_empty_frame_is_refused_and_counted() {
        let s = PreviewSwitch::new();
        s.toggle();
        let tap = PreviewTap::new(s);
        assert_eq!(tap.offer(&[0; 10], 4, 2, 8, YUYV), OfferResult::Malformed);
        tap.offer(&[0; 16], 4, 2, 8, YUYV); // thinned slot
        assert_eq!(tap.offer(&[0; 16], 4, 2, 6, YUYV), OfferResult::Malformed);
        tap.offer(&[0; 16], 4, 2, 8, YUYV);
        assert_eq!(tap.offer(&[], 0, 0, 0, YUYV), OfferResult::Malformed);
        assert_eq!(tap.counters(), (0, 0, 3));
    }

    #[test]
    fn switching_back_to_strih_stops_the_copies() {
        let s = PreviewSwitch::new();
        s.toggle();
        let tap = PreviewTap::new(Arc::clone(&s));
        let f = frame(4, 2, 8, 1);
        assert_eq!(tap.offer(&f, 4, 2, 8, YUYV), OfferResult::Stored);
        s.toggle();
        s.toggle();
        assert_eq!(s.source(), PreviewSource::Strih);
        assert_eq!(tap.offer(&f, 4, 2, 8, YUYV), OfferResult::Inactive);
        assert_eq!(tap.counters().0, 1);
    }
}
