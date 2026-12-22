//! Issue 1387 slice 2: a C ABI over camera-box's JPEG XS receiver.
//!
//! The strih OBS source (`vendor/distroav/src/jxs-source.cpp`) links this crate's static library
//! and calls the functions declared in `include/camera_box_jxs.h` (written by hand; `tests/it/abi.rs`
//! pins every size, offset and name against this file). Every call wraps ONE existing type,
//! `camera_box_jxs::jxs_recv::JxsReceiver`, the receive loop `jxs-recv-probe` runs too: reassembly,
//! slice-wise decode, concealment and the 32-byte receiver report back to the sender all happen
//! inside it, so there is one receiver implementation for the probe and for OBS.
//!
//! No panic crosses the boundary: each call that reaches the receiver's own code runs under
//! `catch_unwind` (the plain setters only store a value). A panic marks the receiver
//! unusable (`-2` from then on); the caller closes it and opens a new one.
#![cfg(target_os = "linux")]

use std::ffi::c_char;
use std::net::{Ipv4Addr, SocketAddr};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::Duration;

use camera_box_jxs::jxs_recv::{JxsReceiver, ReceiverConfig};
use svt_jpegxs_sys::ChromaFormat;

/// Issue 1387 slice 3: the SENDER's C ABI (`cbjxs_send_*`, `jxs/send-ffi`) is linked into this
/// crate's static library, so DistroAV links ONE Rust archive carrying both.
pub use jxs_send_ffi;

/// `CBJXS_ABI_VERSION` of `include/camera_box_jxs.h`.
pub const CBJXS_ABI_VERSION: u32 = 10;

/// `cbjxs_frame.chroma` (`CBJXS_CHROMA_*`; the same numbers as the sender's `CBJXS_SEND_I420` /
/// `_I422` / `_I444`).
pub const CBJXS_CHROMA_420: u8 = 1;
pub const CBJXS_CHROMA_422: u8 = 2;
pub const CBJXS_CHROMA_444: u8 = 3;

/// The `CBJXS_CHROMA_*` code of a decoded frame.
pub fn chroma_code(c: ChromaFormat) -> u8 {
    match c {
        ChromaFormat::Yuv420 => CBJXS_CHROMA_420,
        ChromaFormat::Yuv422 => CBJXS_CHROMA_422,
        ChromaFormat::Yuv444 => CBJXS_CHROMA_444,
    }
}

/// `cbjxs_frame`: one decoded frame, planar 8 bit of `chroma`, the planes valid until the next
/// `cbjxs_next_frame` / `cbjxs_close` on the receiver.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CbjxsFrame {
    pub width: u32,
    pub height: u32,
    pub y: *const u8,
    pub u: *const u8,
    pub v: *const u8,
    pub y_stride: u32,
    pub uv_stride: u32,
    pub timecode_100ns: i64,
    pub first_arrival_100ns: i64,
    pub last_arrival_100ns: i64,
    pub decoded_at_100ns: i64,
    pub lost_slices: u32,
    pub camera_id: u8,
    /// `CBJXS_CHROMA_*` (ABI 2).
    pub chroma: u8,
    pub reserved: [u8; 2],
}

impl Default for CbjxsFrame {
    fn default() -> Self {
        Self {
            width: 0,
            height: 0,
            y: std::ptr::null(),
            u: std::ptr::null(),
            v: std::ptr::null(),
            y_stride: 0,
            uv_stride: 0,
            timecode_100ns: 0,
            first_arrival_100ns: 0,
            last_arrival_100ns: 0,
            decoded_at_100ns: 0,
            lost_slices: 0,
            camera_id: 0,
            chroma: 0,
            reserved: [0; 2],
        }
    }
}

/// `cbjxs_hold_stats` (ABI 7, vstack#38): what the receiver's hold did.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CbjxsHoldStats {
    /// The reserve in ms (0 = no hold).
    pub hold_ms: u32,
    /// The most datagrams one frame missed since the last call (held or not).
    pub max_missing_dgrams: u32,
    /// Since the receiver opened.
    pub asked_datagrams: u64,
    pub asked_slices: u64,
    pub asked_again: u64,
    pub recovered: u64,
    pub too_late: u64,
    pub requests_sent: u64,
    /// Frames of which no datagram came, since the receiver opened.
    pub frames_skipped: u64,
}

/// `cbjxs_stats`: the counters since the receiver opened.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct CbjxsStats {
    pub frames: u64,
    pub concealed_frames: u64,
    pub lost_slices: u64,
    pub undecodable_frames: u64,
    pub datagrams: u64,
    pub bytes: u64,
    pub duplicate: u64,
    pub stale: u64,
    pub malformed: u64,
    pub resyncs: u64,
    pub foreign: u64,
    pub reports_sent: u64,
    pub report_errors: u64,
    pub header_changes: u64,
    pub dropped_unread: u64,
    pub camera_id: u8,
    pub reserved: [u8; 7],
    /// ABI 3: the speed of the link the slices arrive on (Mb/s, 0 = unknown).
    pub link_mbps: u32,
    /// Decoders opened from a whole frame (vstack #20; was `reserved2`, always 0 before).
    pub decoder_opens: u32,
    /// ABI 3: datagrams the FEC parity rebuilt.
    pub fec_repaired: u64,
    /// ABI 8 (vstack#47): datagrams from another address than the declared sender, dropped.
    pub foreign_sender: u64,
    /// ABI 9 (vstack#58): datagrams longer than 1472 (the sender runs jumbo), and the sender's
    /// jumbo probes answered.
    pub jumbo_dgrams: u64,
    pub probes: u64,
}

/// `cbjxs_receiver`: opaque to C.
pub struct CbjxsReceiver {
    rx: JxsReceiver,
    port: u16,
    error: Option<String>,
    poisoned: bool,
}

/// Copy `msg` into a C buffer, truncated, always NUL-terminated when `len > 0`. Returns the bytes
/// written without the NUL.
///
/// # Safety
/// `buf` is NULL or valid for `len` bytes.
unsafe fn write_c(buf: *mut c_char, len: usize, msg: &str) -> usize {
    if buf.is_null() || len == 0 {
        return 0;
    }
    let mut n = msg.len().min(len - 1);
    // never cut a UTF-8 character in two
    while !msg.is_char_boundary(n) {
        n -= 1;
    }
    std::ptr::copy_nonoverlapping(msg.as_ptr().cast::<c_char>(), buf, n);
    *buf.add(n) = 0;
    n
}

#[no_mangle]
pub extern "C" fn cbjxs_abi_version() -> u32 {
    CBJXS_ABI_VERSION
}

/// # Safety
/// `err` is NULL or valid for `err_len` bytes.
#[no_mangle]
pub unsafe extern "C" fn cbjxs_open(
    port: u16,
    camera: u8,
    max_bpp: u8,
    err: *mut c_char,
    err_len: usize,
) -> *mut CbjxsReceiver {
    let opened = catch_unwind(|| {
        let mut cfg = ReceiverConfig::new(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)));
        cfg.camera = (camera != 0).then_some(camera);
        cfg.max_bpp = max_bpp;
        JxsReceiver::bind(cfg)
            .and_then(|rx| Ok((rx.local_addr()?.port(), rx)))
            .map_err(|e| format!("UDP 0.0.0.0:{port}: {e}"))
    });
    match opened {
        Ok(Ok((bound, rx))) => Box::into_raw(Box::new(CbjxsReceiver {
            rx,
            port: bound,
            error: None,
            poisoned: false,
        })),
        Ok(Err(msg)) => {
            write_c(err, err_len, &msg);
            std::ptr::null_mut()
        }
        Err(_) => {
            write_c(err, err_len, "the receiver panicked while opening");
            std::ptr::null_mut()
        }
    }
}

/// # Safety
/// `rx` is NULL or a live receiver from `cbjxs_open`.
#[no_mangle]
pub unsafe extern "C" fn cbjxs_local_port(rx: *const CbjxsReceiver) -> u16 {
    rx.as_ref().map_or(0, |r| r.port)
}

/// # Safety
/// `rx` is NULL or a live receiver; `out` is NULL or valid for one `CbjxsFrame`.
#[no_mangle]
pub unsafe extern "C" fn cbjxs_next_frame(
    rx: *mut CbjxsReceiver,
    timeout_ms: u32,
    out: *mut CbjxsFrame,
) -> i32 {
    let (Some(r), Some(out)) = (rx.as_mut(), out.as_mut()) else {
        return -2;
    };
    if r.poisoned {
        return -2;
    }
    let polled = catch_unwind(AssertUnwindSafe(|| {
        match r.rx.poll(Duration::from_millis(timeout_ms as u64)) {
            Ok(Some(f)) => {
                let p = &f.planes;
                *out = CbjxsFrame {
                    width: p.width(),
                    height: p.height(),
                    y: p.y().as_ptr(),
                    u: p.u().as_ptr(),
                    v: p.v().as_ptr(),
                    y_stride: p.width(),
                    uv_stride: p.chroma_width(),
                    timecode_100ns: f.timecode_100ns as i64,
                    first_arrival_100ns: f.first_arrival_100ns,
                    last_arrival_100ns: f.last_arrival_100ns,
                    decoded_at_100ns: f.decoded_at_100ns,
                    lost_slices: f.lost_slices,
                    camera_id: f.camera_id,
                    chroma: chroma_code(p.chroma()),
                    reserved: [0; 2],
                };
                Ok(1)
            }
            Ok(None) => Ok(0),
            Err(e) => Err(e.to_string()),
        }
    }));
    match polled {
        Ok(Ok(n)) => {
            if let Some(e) = r.rx.take_last_error() {
                r.error = Some(e);
            }
            n
        }
        Ok(Err(e)) => {
            r.error = Some(format!("socket: {e}"));
            -1
        }
        Err(_) => {
            r.poisoned = true;
            r.error = Some("the receiver panicked; close and reopen it".into());
            -2
        }
    }
}

/// # Safety
/// `rx` is NULL or a live receiver from `cbjxs_open`.
#[no_mangle]
pub unsafe extern "C" fn cbjxs_set_max_bpp(rx: *mut CbjxsReceiver, max_bpp: u8) -> i32 {
    match rx.as_mut() {
        Some(r) => {
            r.rx.set_max_bpp(max_bpp);
            0
        }
        None => -1,
    }
}

/// # Safety
/// `rx` is NULL or a live receiver from `cbjxs_open`.
#[no_mangle]
pub unsafe extern "C" fn cbjxs_set_hold_ms(rx: *mut CbjxsReceiver, hold_ms: u32) -> i32 {
    let Some(r) = rx.as_mut() else {
        return -1;
    };
    if hold_ms > camera_box_jxs::jxs_link::assembler::MAX_HOLD_MS {
        r.error = Some(format!(
            "hold_ms {hold_ms} is over {} ms",
            camera_box_jxs::jxs_link::assembler::MAX_HOLD_MS
        ));
        return -2;
    }
    match r.rx.set_hold_ms(hold_ms) {
        Ok(()) => 0,
        Err(e) => {
            r.error = Some(e.to_string());
            -2
        }
    }
}

/// # Safety
/// `rx` is NULL or a live receiver; `out` is NULL or valid for one `CbjxsHoldStats`.
#[no_mangle]
pub unsafe extern "C" fn cbjxs_take_hold_stats(
    rx: *mut CbjxsReceiver,
    out: *mut CbjxsHoldStats,
) -> i32 {
    let (Some(r), Some(out)) = (rx.as_mut(), out.as_mut()) else {
        return -1;
    };
    let h = r.rx.take_hold_stats();
    *out = CbjxsHoldStats {
        hold_ms: h.hold_ms,
        max_missing_dgrams: h.max_missing_dgrams,
        asked_datagrams: h.counts.asked_datagrams,
        asked_slices: h.counts.asked_slices,
        asked_again: h.counts.repeated,
        recovered: h.counts.recovered,
        too_late: h.counts.too_late,
        requests_sent: h.requests_sent,
        frames_skipped: h.frames_skipped,
    };
    0
}

/// # Safety
/// `rx` is NULL or a live receiver from `cbjxs_open`.
#[no_mangle]
pub unsafe extern "C" fn cbjxs_set_late_ms(rx: *mut CbjxsReceiver, late_ms: u32) -> i32 {
    match rx.as_mut() {
        Some(r) => {
            // the floor holds whatever the caller passes (a latency of 3 ms is never 3 ms late)
            r.rx.set_late_ms(camera_box_jxs::jxs_recv::late_ms_for_latency(late_ms));
            0
        }
        None => -1,
    }
}

/// # Safety
/// `rx` is NULL or a live receiver from `cbjxs_open`; `cores` is NULL or NUL-terminated.
#[no_mangle]
pub unsafe extern "C" fn cbjxs_set_decoder_cores(
    rx: *mut CbjxsReceiver,
    cores: *const c_char,
) -> i32 {
    let Some(r) = rx.as_mut() else {
        return -1;
    };
    let text = if cores.is_null() {
        String::new()
    } else {
        std::ffi::CStr::from_ptr(cores)
            .to_string_lossy()
            .into_owned()
    };
    match strict_cpulist(text.trim()) {
        Some(list) => {
            r.rx.set_decoder_cores(list);
            0
        }
        None => {
            r.error = Some(format!(
                "decoder cores '{text}' is not a cpulist of cores below {MAX_CORE}"
            ));
            -2
        }
    }
}

/// vstack#47 (ABI 8): take datagrams only from `ipv4` (dotted, any port); NULL or "" = from anyone.
/// A switch away from the current source finishes its open frames through the decoder, so the
/// call runs under `catch_unwind` and refuses a receiver a panic made unusable, like
/// `cbjxs_next_frame`.
///
/// # Safety
/// `rx` is NULL or a live receiver; `ipv4` is NULL or a NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn cbjxs_set_sender(rx: *mut CbjxsReceiver, ipv4: *const c_char) -> i32 {
    let Some(r) = rx.as_mut() else {
        return -1;
    };
    let text = if ipv4.is_null() {
        String::new()
    } else {
        std::ffi::CStr::from_ptr(ipv4)
            .to_string_lossy()
            .into_owned()
    };
    if r.poisoned {
        return -2;
    }
    match parse_sender(&text) {
        Ok(sender) => match catch_unwind(AssertUnwindSafe(|| r.rx.set_sender(sender))) {
            Ok(()) => 0,
            Err(_) => {
                r.poisoned = true;
                r.error = Some("the receiver panicked while switching its sender".into());
                -2
            }
        },
        Err(()) => {
            r.error = Some(format!("sender '{text}' is not an IPv4 address"));
            -2
        }
    }
}

/// `""` (blanks only) = any sender, else a dotted IPv4 address; 0.0.0.0 is no host's address.
fn parse_sender(text: &str) -> Result<Option<Ipv4Addr>, ()> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    match text.parse::<Ipv4Addr>() {
        Ok(ip) if !ip.is_unspecified() => Ok(Some(ip)),
        _ => Err(()),
    }
}

/// One past the highest core a cpulist may name (the kernel's `CPU_SETSIZE`).
const MAX_CORE: usize = 1024;

/// A cpulist ("8-11", "8,9,12") where every field is a core or an ascending range below
/// [`MAX_CORE`]; `None` for anything else, so a typo is refused instead of half applied. An empty
/// text is the empty list.
fn strict_cpulist(text: &str) -> Option<Vec<usize>> {
    let mut cores = Vec::new();
    if text.is_empty() {
        return Some(cores);
    }
    for field in text.split(',') {
        let field = field.trim();
        let (lo, hi) = match field.split_once('-') {
            Some((a, b)) => (
                a.trim().parse::<usize>().ok()?,
                b.trim().parse::<usize>().ok()?,
            ),
            None => {
                let c = field.parse::<usize>().ok()?;
                (c, c)
            }
        };
        if lo > hi || hi >= MAX_CORE {
            return None;
        }
        cores.extend(lo..=hi);
    }
    cores.sort_unstable();
    cores.dedup();
    Some(cores)
}

/// # Safety
/// `rx` is NULL or a live receiver from `cbjxs_open`.
#[no_mangle]
pub unsafe extern "C" fn cbjxs_recv_buffer_bytes(rx: *const CbjxsReceiver) -> i64 {
    rx.as_ref().map_or(-1, |r| r.rx.recv_buffer())
}

/// # Safety
/// `rx` is NULL or a live receiver; `out` is NULL or valid for one `CbjxsStats`.
#[no_mangle]
pub unsafe extern "C" fn cbjxs_get_stats(rx: *const CbjxsReceiver, out: *mut CbjxsStats) -> i32 {
    let (Some(r), Some(out)) = (rx.as_ref(), out.as_mut()) else {
        return -1;
    };
    let t = r.rx.totals();
    *out = CbjxsStats {
        frames: t.frames,
        concealed_frames: t.concealed_frames,
        lost_slices: t.lost_slices,
        undecodable_frames: t.undecodable_frames,
        datagrams: t.datagrams,
        bytes: t.bytes,
        duplicate: t.duplicate,
        stale: t.stale,
        malformed: t.malformed,
        resyncs: t.resyncs,
        foreign: t.foreign,
        reports_sent: t.reports_sent,
        report_errors: t.report_errors,
        header_changes: t.header_changes,
        dropped_unread: t.dropped_unread,
        camera_id: r.rx.camera().unwrap_or(0),
        reserved: [0; 7],
        link_mbps: r.rx.link_mbps().unwrap_or(0),
        decoder_opens: t.decoder_opens.min(u32::MAX as u64) as u32,
        fec_repaired: t.fec_repaired,
        foreign_sender: t.foreign_sender,
        jumbo_dgrams: t.jumbo_dgrams,
        probes: t.probes,
    };
    0
}

/// # Safety
/// `rx` is NULL or a live receiver; `buf` is NULL or valid for `len` bytes.
#[no_mangle]
pub unsafe extern "C" fn cbjxs_take_error(
    rx: *mut CbjxsReceiver,
    buf: *mut c_char,
    len: usize,
) -> usize {
    let Some(r) = rx.as_mut() else {
        return 0;
    };
    if buf.is_null() || len == 0 {
        return 0;
    }
    match r.error.take() {
        Some(e) => write_c(buf, len, &e),
        None => 0,
    }
}

/// vstack#124: the receiver's `jxs recv:` line of its last finished window (every 5 s), once:
/// per window, stamp to first datagram, first to last datagram and stamp to decoded, so strih's
/// log tells the camera and the network from its own receive and decode.
///
/// # Safety
/// `rx` is NULL or a live receiver; `buf` is NULL or valid for `len` bytes.
#[no_mangle]
pub unsafe extern "C" fn cbjxs_take_window_line(
    rx: *mut CbjxsReceiver,
    buf: *mut c_char,
    len: usize,
) -> usize {
    let Some(r) = rx.as_mut() else {
        return 0;
    };
    if r.poisoned || buf.is_null() || len == 0 {
        return 0;
    }
    match catch_unwind(AssertUnwindSafe(|| r.rx.take_window_line())) {
        Ok(Some(line)) => write_c(buf, len, &line),
        Ok(None) => 0,
        Err(_) => {
            r.poisoned = true;
            r.error = Some("the receiver panicked; close and reopen it".into());
            0
        }
    }
}

/// # Safety
/// `rx` is NULL or a live receiver from `cbjxs_open`, not used again afterwards.
#[no_mangle]
pub unsafe extern "C" fn cbjxs_close(rx: *mut CbjxsReceiver) {
    if !rx.is_null() {
        // a panic in a destructor must not unwind into C either
        let _ = catch_unwind(AssertUnwindSafe(|| drop(Box::from_raw(rx))));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// vstack#30 review: a cpulist is taken whole or refused, never half applied, and never
    /// names a core the kernel's set cannot hold.
    #[test]
    fn a_decoder_cpulist_is_taken_whole_or_refused() {
        assert_eq!(strict_cpulist(""), Some(vec![]));
        assert_eq!(strict_cpulist("8-11"), Some(vec![8, 9, 10, 11]));
        assert_eq!(strict_cpulist("9, 8,8"), Some(vec![8, 9]));
        assert_eq!(strict_cpulist("1023"), Some(vec![1023]));
        for bad in [
            "8,x",
            "x",
            "11-8",
            "1024",
            "0-4294967295",
            "8,",
            "-3",
            "1-2-3",
        ] {
            assert_eq!(strict_cpulist(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_c_string_never_cuts_a_utf8_character() {
        // "ab" + a 2-byte character: a 4-byte buffer holds 3 bytes, the character does not fit
        let mut b = [1 as c_char; 4];
        assert_eq!(unsafe { write_c(b.as_mut_ptr(), b.len(), "ab\u{e9}x") }, 2);
        assert_eq!(b[2], 0);
    }

    #[test]
    fn a_c_string_is_truncated_and_always_terminated() {
        let mut b = [1 as c_char; 5];
        assert_eq!(unsafe { write_c(b.as_mut_ptr(), b.len(), "abcdefgh") }, 4);
        assert_eq!(b, [b'a', b'b', b'c', b'd', 0].map(|x| x as c_char));
        let mut one = [9 as c_char; 1];
        assert_eq!(unsafe { write_c(one.as_mut_ptr(), 1, "x") }, 0);
        assert_eq!(one[0], 0);
        assert_eq!(unsafe { write_c(std::ptr::null_mut(), 9, "x") }, 0);
    }

    #[test]
    fn take_error_hands_each_error_out_once() {
        let rx = unsafe { cbjxs_open(0, 0, 0, std::ptr::null_mut(), 0) };
        assert!(!rx.is_null());
        unsafe { (*rx).error = Some("socket: boom".into()) };
        let mut b = [0 as c_char; 32];
        assert_eq!(unsafe { cbjxs_take_error(rx, b.as_mut_ptr(), b.len()) }, 12);
        assert_eq!(unsafe { cbjxs_take_error(rx, b.as_mut_ptr(), b.len()) }, 0);
        unsafe { cbjxs_close(rx) };
    }

    /// vstack#124: the receiver's window line (stamp to first datagram, spread, stamp to decoded)
    /// comes out through the C ABI, each window once. NULL, an empty buffer and a poisoned
    /// receiver give 0 and leave the line for the next call, as `cbjxs_take_error` does.
    #[test]
    fn take_window_line_hands_each_window_line_out_once() {
        // 300 ms windows, the first from the bind: the receiver thread rolls one at ~300-350 ms
        // and the next ~300 ms after it
        let t0 = std::time::Instant::now();
        let mut cfg = ReceiverConfig::new(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)));
        cfg.window = Duration::from_millis(300);
        let rx = Box::into_raw(Box::new(CbjxsReceiver {
            rx: JxsReceiver::bind(cfg).unwrap(),
            port: 0,
            error: None,
            poisoned: false,
        }));
        let take =
            move |buf: *mut c_char, len: usize| unsafe { cbjxs_take_window_line(rx, buf, len) };
        let mut b = [0 as c_char; 2048];
        assert_eq!(take(b.as_mut_ptr(), b.len()), 0, "no window yet");
        // the first poll starts the receiver's thread, which rolls the windows
        let mut f = CbjxsFrame::default();
        assert_eq!(unsafe { cbjxs_next_frame(rx, 0, &mut f) }, 0);
        // the first window rolls while only NULL and empty buffers ask: they take nothing
        let mut tiny = [7 as c_char; 10];
        while t0.elapsed() < Duration::from_millis(500) {
            assert_eq!(take(std::ptr::null_mut(), 10), 0);
            assert_eq!(take(tiny.as_mut_ptr(), 0), 0);
            assert_eq!(
                unsafe { cbjxs_take_window_line(std::ptr::null_mut(), tiny.as_mut_ptr(), 10) },
                0
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(tiny, [7 as c_char; 10], "nothing written");
        let n = take(b.as_mut_ptr(), b.len());
        let line = unsafe { std::ffi::CStr::from_ptr(b.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        assert!(n > 0, "the first window's line is still there");
        assert_eq!(n, line.len(), "{line}");
        assert!(line.starts_with("jxs recv: fps="), "{line}");
        for key in [
            " latency_ms_p50/p99/max=",
            " first_arrival_ms_p50/max=",
            " spread_ms_p50/max=",
        ] {
            assert!(line.contains(key), "{key} in {line}");
        }
        assert_eq!(
            take(b.as_mut_ptr(), b.len()),
            0,
            "once: the next window is ~300 ms away"
        );
        // the second window rolls (~600-700 ms, the third not before ~900) while the receiver is
        // poisoned: it refuses and takes nothing, so once it is usable again the line is there
        unsafe { (*rx).poisoned = true };
        while t0.elapsed() < Duration::from_millis(850) {
            assert_eq!(take(b.as_mut_ptr(), b.len()), 0, "poisoned: nothing");
            std::thread::sleep(Duration::from_millis(2));
        }
        unsafe { (*rx).poisoned = false };
        assert!(
            take(b.as_mut_ptr(), b.len()) > 0,
            "the refusal left the line"
        );
        unsafe { cbjxs_close(rx) };
    }

    /// vstack#47: the declared sender is a dotted IPv4 address, NULL or "" = anyone; anything
    /// else is refused, named and leaves the setting as it was.
    #[test]
    fn the_declared_sender_is_an_ipv4_address_or_anyone() {
        assert_eq!(parse_sender(""), Ok(None));
        assert_eq!(parse_sender("  "), Ok(None));
        assert_eq!(
            parse_sender(" 10.0.0.5 "),
            Ok(Some(Ipv4Addr::new(10, 0, 0, 5)))
        );
        assert_eq!(parse_sender("0.0.0.0"), Err(()));
        assert_eq!(parse_sender("10.0.0.5:9000"), Err(()));
        assert_eq!(parse_sender("::1"), Err(()));
        assert_eq!(parse_sender("strih"), Err(()));
        let rx = unsafe { cbjxs_open(0, 0, 0, std::ptr::null_mut(), 0) };
        assert_eq!(
            unsafe { cbjxs_set_sender(std::ptr::null_mut(), c"10.0.0.5".as_ptr()) },
            -1
        );
        assert_eq!(unsafe { cbjxs_set_sender(rx, c"10.0.0.5".as_ptr()) }, 0);
        assert_eq!(
            unsafe { (*rx).rx.config().sender },
            Some(Ipv4Addr::new(10, 0, 0, 5))
        );
        assert_eq!(unsafe { cbjxs_set_sender(rx, c"10.0.0".as_ptr()) }, -2);
        assert_eq!(
            unsafe { (*rx).rx.config().sender },
            Some(Ipv4Addr::new(10, 0, 0, 5)),
            "unchanged"
        );
        let mut e = [0 as c_char; 96];
        let n = unsafe { cbjxs_take_error(rx, e.as_mut_ptr(), e.len()) };
        let msg = unsafe { std::ffi::CStr::from_ptr(e.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        assert!(n > 0 && msg.contains("'10.0.0'"), "{msg}");
        assert_eq!(unsafe { cbjxs_set_sender(rx, std::ptr::null()) }, 0);
        assert_eq!(unsafe { (*rx).rx.config().sender }, None);
        unsafe { cbjxs_close(rx) };
    }

    #[test]
    fn a_poisoned_receiver_refuses_every_poll() {
        let rx = unsafe { cbjxs_open(0, 0, 0, std::ptr::null_mut(), 0) };
        unsafe { (*rx).poisoned = true };
        let mut f = CbjxsFrame::default();
        assert_eq!(unsafe { cbjxs_next_frame(rx, 0, &mut f) }, -2);
        // vstack#47: nor does it switch its sender
        assert_eq!(unsafe { cbjxs_set_sender(rx, c"10.0.0.5".as_ptr()) }, -2);
        assert_eq!(unsafe { (*rx).rx.config().sender }, None);
        unsafe { cbjxs_close(rx) };
    }

    /// vstack#38: the reserve is set before the first datagram, never past 1000 ms or after one
    /// came; the hold's counters come out and the frame maximum restarts per call.
    #[test]
    fn the_hold_is_set_before_the_first_datagram_and_its_counters_come_out() {
        let mut err = [0 as c_char; 64];
        let rx = unsafe { cbjxs_open(0, 0, 0, err.as_mut_ptr(), err.len()) };
        assert!(!rx.is_null());
        let mut h = CbjxsHoldStats::default();
        assert_eq!(unsafe { cbjxs_take_hold_stats(rx, &mut h) }, 0);
        assert_eq!(h, CbjxsHoldStats::default(), "no hold by default");
        assert_eq!(unsafe { cbjxs_set_hold_ms(rx, 1001) }, -2);
        let mut e = [0 as c_char; 128];
        let n = unsafe { cbjxs_take_error(rx, e.as_mut_ptr(), e.len()) };
        assert!(n > 0, "the refusal is named");
        assert_eq!(unsafe { cbjxs_set_hold_ms(rx, 20) }, 0);
        assert_eq!(unsafe { cbjxs_take_hold_stats(rx, &mut h) }, 0);
        assert_eq!(h.hold_ms, 20);
        // a datagram arrives: the reserve is fixed from now on
        let port = unsafe { cbjxs_local_port(rx) };
        let tx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        tx.send_to(b"not a slice", ("127.0.0.1", port)).unwrap();
        let mut f = std::mem::MaybeUninit::<CbjxsFrame>::zeroed();
        assert_eq!(unsafe { cbjxs_next_frame(rx, 50, f.as_mut_ptr()) }, 0);
        assert_eq!(unsafe { cbjxs_set_hold_ms(rx, 33) }, -2);
        assert_eq!(unsafe { cbjxs_set_hold_ms(rx, 0) }, -2, "nor turned off");
        assert_eq!(unsafe { cbjxs_take_hold_stats(rx, &mut h) }, 0);
        assert_eq!(h.hold_ms, 20);
        assert_eq!(unsafe { cbjxs_set_hold_ms(std::ptr::null_mut(), 0) }, -1);
        assert_eq!(
            unsafe { cbjxs_take_hold_stats(rx, std::ptr::null_mut()) },
            -1
        );
        assert_eq!(
            unsafe { cbjxs_take_hold_stats(std::ptr::null_mut(), &mut h) },
            -1
        );
        unsafe { cbjxs_close(rx) };
    }
}
