//! A library in the place of NDI, for the tests of `ndi-stream`. It sends nothing. As NDI does, it
//! gives a source the first free port. What it is asked for it tells as nstack does, with `nstack_log`.

#![allow(unsafe_code)] // it is called as a library in C is

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs::File;
use std::net::{Ipv4Addr, TcpListener};
use std::ptr::{null, null_mut};
use std::slice::from_raw_parts;
use std::sync::{Mutex, PoisonError};

type Tell = unsafe extern "C" fn(user: *mut c_void, wrong: c_int, what: *const c_char);

static TELL: Mutex<Option<Tell>> = Mutex::new(None);

/// # Safety
/// `tell` can be called on every thread until the program ends, and needs no `user`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nstack_log(tell: Option<Tell>, _user: *mut c_void) {
    *TELL.lock().unwrap_or_else(PoisonError::into_inner) = tell;
    let Some(tell) = tell else { return };
    for (wrong, what) in [
        (0, c"stand-in 1.0".as_ptr()),
        (1, null()),
        (1, c"TXT: a listener is gone".as_ptr()),
    ] {
        // SAFETY: as the caller promises.
        unsafe { tell(null_mut(), wrong, what) };
    }
}

fn told(what: String) {
    let tell = *TELL.lock().unwrap_or_else(PoisonError::into_inner);
    let what = CString::new(what).unwrap_or_default();
    if let Some(tell) = tell {
        // SAFETY: as the one who gave it promised.
        unsafe { tell(null_mut(), 0, what.as_ptr()) };
    }
}

/// `NDIlib_send_create_t`
#[repr(C)]
pub struct Wanted {
    name: *const c_char,
    groups: *const c_char,
    clock_video: bool,
    clock_audio: bool,
}

/// `NDIlib_video_frame_v2_t`
#[repr(C)]
pub struct Picture {
    width: c_int,
    height: c_int,
    points: [u8; 4],
    rate: c_int,
    of_seconds: c_int,
    aspect: f32,
    kind: c_int,
    timecode: i64,
    data: *const u8,
    stride: c_int,
    metadata: *const c_char,
    timestamp: i64,
}

struct Source {
    name: String,
    _port: TcpListener,
}

#[unsafe(no_mangle)]
pub extern "C" fn NDIlib_version() -> *const c_char {
    c"NDI SDK LINUX 00:00:00 Jan  1 2027 6.0.0.0".as_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn NDIlib_is_supported_CPU() -> bool {
    true
}

#[unsafe(no_mangle)]
pub extern "C" fn NDIlib_initialize() -> bool {
    true
}

#[unsafe(no_mangle)]
pub extern "C" fn NDIlib_destroy() {}

/// There is no source `NONE`. It tells as well whether the program has its turn.
///
/// # Safety
/// As in NDI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn NDIlib_send_create(wanted: *const Wanted) -> *mut c_void {
    // SAFETY: it is a whole structure, with a text that ends with a zero.
    let (wanted, name) = unsafe { (&*wanted, CStr::from_ptr((*wanted).name)) };
    let name = name.to_string_lossy().into_owned();
    let mut ports = 5961..u16::MAX;
    let port = ports.find_map(|port| TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).ok());
    let Some(port) = port.filter(|_| name != "NONE") else {
        return null_mut();
    };
    let at = port.local_addr().map_or(0, |address| address.port());
    let clocks = [wanted.clock_video, wanted.clock_audio];
    let turn = File::open(std::env::temp_dir().join("wall-songs-ndi.lock"));
    let in_turn = turn.is_ok_and(|file| file.try_lock().is_err());
    told(format!(
        "{name} at {at}, clocks {clocks:?}, in its turn: {in_turn}"
    ));
    Box::into_raw(Box::new(Source { name, _port: port })).cast()
}

/// # Safety
/// As in NDI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn NDIlib_send_destroy(source: *mut c_void) {
    // SAFETY: it comes from `NDIlib_send_create`, and nobody uses it after this.
    let source = unsafe { Box::from_raw(source.cast::<Source>()) };
    told(format!("{} ends", source.name));
}

/// # Safety
/// As in NDI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn NDIlib_send_send_video_v2(source: *mut c_void, picture: *const Picture) {
    // SAFETY: both are whole, and the picture has so many rows of so many bytes.
    let (source, picture) = unsafe { (&*source.cast::<Source>(), &*picture) };
    let (stride, height) = (picture.stride as usize, picture.height as usize);
    // SAFETY: the last row may end where its points do.
    let rows = (0..height).map(|row| unsafe {
        from_raw_parts(picture.data.add(row * stride), picture.width as usize * 4)
    });
    told(format!(
        "{}: {} x {} {}, {} / {} a second, kind {}, {:?}",
        source.name,
        picture.width,
        picture.height,
        String::from_utf8_lossy(&picture.points),
        picture.rate,
        picture.of_seconds,
        picture.kind,
        rows.collect::<Vec<_>>(),
    ));
}

/// Two programs receive every source.
#[unsafe(no_mangle)]
pub extern "C" fn NDIlib_send_get_no_connections(_source: *mut c_void, _wait_ms: u32) -> c_int {
    2
}

/// The other functions without which no library is taken. Nothing in the crate calls them.
macro_rules! never_called {
    ($($name:ident)*) => {$(
        #[unsafe(no_mangle)]
        pub extern "C" fn $name() {
            std::process::abort()
        }
    )*};
}

never_called! {
    NDIlib_find_create_v2 NDIlib_find_destroy NDIlib_find_get_current_sources
    NDIlib_find_wait_for_sources
    NDIlib_recv_create_v3 NDIlib_recv_destroy NDIlib_recv_connect NDIlib_recv_capture_v3
    NDIlib_recv_free_video_v2 NDIlib_recv_free_audio_v3 NDIlib_recv_free_metadata
    NDIlib_recv_send_metadata NDIlib_recv_set_tally NDIlib_recv_get_performance
    NDIlib_recv_get_queue NDIlib_recv_get_no_connections
    NDIlib_recv_ptz_is_supported NDIlib_recv_ptz_zoom NDIlib_recv_ptz_zoom_speed
    NDIlib_recv_ptz_pan_tilt NDIlib_recv_ptz_pan_tilt_speed NDIlib_recv_ptz_store_preset
    NDIlib_recv_ptz_recall_preset NDIlib_recv_ptz_auto_focus NDIlib_recv_ptz_focus
    NDIlib_recv_ptz_focus_speed NDIlib_recv_ptz_white_balance_auto
    NDIlib_recv_ptz_white_balance_indoor NDIlib_recv_ptz_white_balance_outdoor
    NDIlib_recv_ptz_white_balance_oneshot NDIlib_recv_ptz_white_balance_manual
    NDIlib_recv_ptz_exposure_auto NDIlib_recv_ptz_exposure_manual
    NDIlib_recv_ptz_exposure_manual_v2
    NDIlib_send_send_video_async_v2 NDIlib_send_send_audio_v3 NDIlib_send_send_metadata
    NDIlib_send_get_tally NDIlib_send_clear_connection_metadata
    NDIlib_send_add_connection_metadata NDIlib_send_set_failover NDIlib_send_get_source_name
    NDIlib_framesync_create NDIlib_framesync_destroy NDIlib_framesync_capture_audio_v2
    NDIlib_framesync_free_audio_v2 NDIlib_framesync_audio_queue_depth
    NDIlib_framesync_capture_video NDIlib_framesync_free_video
}
