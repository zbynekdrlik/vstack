//! What can be received. The test says which sources there are and what they show, and it can stop
//! every receiver, as a network does.

use crate::{Picture, told};
use std::collections::BTreeMap;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr::{null, null_mut};
use std::slice::from_raw_parts;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// A picture of a source. Whoever received it keeps it.
struct Shown {
    picture: Picture,
    _points: Vec<u8>,
}

// SAFETY: its pointers lead into what it keeps itself, and nobody writes there.
unsafe impl Send for Shown {}
// SAFETY: as above.
unsafe impl Sync for Shown {}

static SOURCES: Mutex<BTreeMap<String, Arc<Shown>>> = Mutex::new(BTreeMap::new());

/// How many receivers there are.
static RECEIVERS: AtomicUsize = AtomicUsize::new(0);

/// Where every thread comes by that asks for a picture or ends a receiver.
struct Gate {
    is_closed: bool,
    /// So many may pass although it is closed.
    passes: usize,
    came: usize,
    held: usize,
}

static GATE: Mutex<Gate> = Mutex::new(Gate {
    is_closed: false,
    passes: 0,
    came: 0,
    held: 0,
});
static LET_GO: Condvar = Condvar::new();

fn gate() -> MutexGuard<'static, Gate> {
    GATE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn sources() -> MutexGuard<'static, BTreeMap<String, Arc<Shown>>> {
    SOURCES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// # Safety
/// It is a text that ends with a zero.
unsafe fn text(of: *const c_char) -> String {
    // SAFETY: as the caller promises.
    let text = unsafe { CStr::from_ptr(of) };
    text.to_string_lossy().into_owned()
}

/// From now on the source `name` shows this picture, which is copied; without one it is gone.
///
/// # Safety
/// `name` ends with a zero. The picture is whole, with `stride` bytes for each row, and behind them
/// half as many for each row when its points are UYVA, and as many again when they are P216.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn stand_in_show(name: *const c_char, picture: *const Picture) {
    // SAFETY: as the caller promises.
    let name = unsafe { text(name) };
    // SAFETY: as the caller promises.
    let Some(picture) = (unsafe { picture.as_ref() }) else {
        sources().remove(&name);
        return;
    };
    let plane = picture.stride as usize * picture.height as usize;
    let all = match &picture.points {
        b"UYVA" => plane + plane / 2,
        b"P216" => plane * 2,
        _ => plane,
    };
    // SAFETY: as the caller promises.
    let points = unsafe { from_raw_parts(picture.data, all) }.to_vec();
    let picture = Picture {
        data: points.as_ptr(),
        metadata: null(),
        ..*picture
    };
    let shown = Shown {
        picture,
        _points: points,
    };
    sources().insert(name, Arc::new(shown));
}

/// Nobody gets a picture, and no receiver ends, until they are let go again.
#[unsafe(no_mangle)]
pub extern "C" fn stand_in_hold(held: bool) {
    gate().is_closed = held;
    LET_GO.notify_all();
}

/// One of those that are held goes on, or the next one that would be.
#[unsafe(no_mangle)]
pub extern "C" fn stand_in_let_one_go() {
    gate().passes += 1;
    LET_GO.notify_all();
}

/// How often somebody has asked for a picture or ended a receiver, those that are held too.
#[unsafe(no_mangle)]
pub extern "C" fn stand_in_calls() -> usize {
    gate().came
}

/// How many receivers have been made and not ended.
#[unsafe(no_mangle)]
pub extern "C" fn stand_in_receivers() -> usize {
    RECEIVERS.load(Ordering::SeqCst)
}

/// How many of them are held now.
#[unsafe(no_mangle)]
pub extern "C" fn stand_in_held() -> usize {
    gate().held
}

fn wait_until_let_go() {
    let mut gate = gate();
    gate.came += 1;
    gate.held += 1;
    // A test that has failed lets nobody go.
    let long = Duration::from_secs(20);
    let is_held = |gate: &mut Gate| gate.is_closed && gate.passes == 0;
    let (mut gate, _) = LET_GO
        .wait_timeout_while(gate, long, is_held)
        .unwrap_or_else(PoisonError::into_inner);
    gate.held -= 1;
    if gate.is_closed {
        gate.passes = gate.passes.saturating_sub(1);
    }
}

/// `NDIlib_source_t`
#[repr(C)]
pub struct Found {
    name: *const c_char,
    address: *const c_char,
}

#[derive(Default)]
struct Finder {
    names: Vec<CString>,
    found: Vec<Found>,
}

#[unsafe(no_mangle)]
pub extern "C" fn NDIlib_find_create_v2(_settings: *const c_void) -> *mut c_void {
    Box::into_raw(Box::new(Finder::default())).cast()
}

/// # Safety
/// As in NDI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn NDIlib_find_destroy(finder: *mut c_void) {
    // SAFETY: it comes from `NDIlib_find_create_v2`, and nobody uses it after this.
    drop(unsafe { Box::from_raw(finder.cast::<Finder>()) });
}

#[unsafe(no_mangle)]
pub extern "C" fn NDIlib_find_wait_for_sources(_finder: *mut c_void, _wait_ms: u32) -> bool {
    false
}

/// Each source is there twice, as one that was made again is for a while.
///
/// # Safety
/// As in NDI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn NDIlib_find_get_current_sources(
    finder: *mut c_void,
    count: *mut u32,
) -> *const Found {
    // SAFETY: it comes from `NDIlib_find_create_v2`, and NDI is asked by one at a time.
    let finder = unsafe { &mut *finder.cast::<Finder>() };
    let names = sources();
    let twice = names.keys().rev().chain(names.keys());
    let twice = twice.map(|name| CString::new(name.as_str()).unwrap_or_default());
    finder.names = twice.collect();
    let found = finder.names.iter().enumerate().map(|(at, name)| Found {
        name: name.as_ptr(),
        address: [c"10.0.0.1:5961", c"10.0.0.1:5962"][at % 2].as_ptr(),
    });
    finder.found = found.collect();
    // SAFETY: the caller gives a place for it.
    unsafe { *count = finder.found.len() as u32 };
    finder.found.as_ptr()
}

/// `NDIlib_recv_create_v3_t`
#[repr(C)]
pub struct Wanted {
    source: Found,
    form: c_int,
    bandwidth: c_int,
    fields: bool,
    name: *const c_char,
}

struct Receiver(String);

/// The source `NOBODY` cannot be received.
///
/// # Safety
/// As in NDI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn NDIlib_recv_create_v3(wanted: *const Wanted) -> *mut c_void {
    // SAFETY: it is a whole structure, with texts that end with a zero.
    let (wanted, name) = unsafe { (&*wanted, text((*wanted).source.name)) };
    let Wanted {
        form,
        bandwidth,
        fields,
        ..
    } = wanted;
    told(format!(
        "{name} is received: form {form}, bandwidth {bandwidth}, fields {fields}"
    ));
    match &*name {
        "NOBODY" => null_mut(),
        _ => {
            RECEIVERS.fetch_add(1, Ordering::SeqCst);
            Box::into_raw(Box::new(Receiver(name))).cast()
        }
    }
}

/// # Safety
/// As in NDI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn NDIlib_recv_destroy(receiver: *mut c_void) {
    wait_until_let_go();
    // SAFETY: it comes from `NDIlib_recv_create_v3`, and nobody uses it after this.
    let receiver = unsafe { Box::from_raw(receiver.cast::<Receiver>()) };
    told(format!("the receiver of {} ends", receiver.0));
    RECEIVERS.fetch_sub(1, Ordering::SeqCst);
}

/// # Safety
/// As in NDI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn NDIlib_recv_get_no_connections(receiver: *mut c_void) -> c_int {
    // SAFETY: it comes from `NDIlib_recv_create_v3`.
    let receiver = unsafe { &*receiver.cast::<Receiver>() };
    sources().contains_key(&receiver.0).into()
}

struct Timed {
    name: String,
    last: Mutex<Option<Arc<Shown>>>,
    /// Until they are given back.
    lent: Mutex<Vec<Arc<Shown>>>,
}

impl Timed {
    fn lent(&self) -> MutexGuard<'_, Vec<Arc<Shown>>> {
        self.lent.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// There is none for the source `UNTIMED`.
///
/// # Safety
/// As in NDI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn NDIlib_framesync_create(receiver: *mut c_void) -> *mut c_void {
    // SAFETY: it comes from `NDIlib_recv_create_v3`.
    let receiver = unsafe { &*receiver.cast::<Receiver>() };
    if receiver.0 == "UNTIMED" {
        return null_mut();
    }
    let sync = Timed {
        name: receiver.0.clone(),
        last: Mutex::default(),
        lent: Mutex::default(),
    };
    Box::into_raw(Box::new(sync)).cast()
}

/// # Safety
/// As in NDI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn NDIlib_framesync_destroy(sync: *mut c_void) {
    // SAFETY: it comes from `NDIlib_framesync_create`, and nobody uses it after this.
    let sync = unsafe { Box::from_raw(sync.cast::<Timed>()) };
    told(format!("the FrameSync of {} ends", sync.name));
}

/// The picture that the source shows now, or its last one when it is gone. Before the first one
/// everything is 0.
///
/// # Safety
/// As in NDI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn NDIlib_framesync_capture_video(
    sync: *mut c_void,
    to: *mut Picture,
    kind: c_int,
) {
    wait_until_let_go();
    // SAFETY: it comes from `NDIlib_framesync_create`.
    let sync = unsafe { &*sync.cast::<Timed>() };
    let mut last = sync.last.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(now) = sources().get(&sync.name) {
        *last = Some(now.clone());
    }
    // Whole pictures are wanted here, never single fields.
    let shown = last.as_ref().filter(|_| kind == 1);
    let picture = shown.map_or(Picture::default(), |shown| shown.picture);
    sync.lent().extend(shown.cloned());
    // SAFETY: the caller gives a place for it.
    unsafe { to.write(picture) };
}

/// # Safety
/// As in NDI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn NDIlib_framesync_free_video(sync: *mut c_void, picture: *mut Picture) {
    // SAFETY: both come from `NDIlib_framesync_capture_video`.
    let (sync, picture) = unsafe { (&*sync.cast::<Timed>(), &*picture) };
    let mut lent = sync.lent();
    if let Some(at) = lent.iter().position(|of| of.picture.data == picture.data) {
        lent.swap_remove(at);
    }
}
