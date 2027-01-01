//! With `ndi-stand-in` in the place of NDI, whose sources show what the test says.

mod line;
#[cfg(feature = "card")]
mod live;

use ndi_in::grafton_ndi::Ndi;
use std::env::consts::{DLL_PREFIX, DLL_SUFFIX};
use std::ffi::{CString, c_char, c_int};
use std::io::Write;
use std::path::PathBuf;
use std::ptr::null;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// `NDIlib_video_frame_v2_t`, as the stand-in takes it.
#[repr(C)]
struct Raw {
    width: c_int,
    height: c_int,
    points: [u8; 4],
    rate: [c_int; 2],
    aspect: f32,
    kind: c_int,
    timecode: i64,
    data: *const u8,
    stride: c_int,
    metadata: *const c_char,
    timestamp: i64,
}

/// A whole picture.
const WHOLE: c_int = 1;
/// The even rows of one.
const FIELD: c_int = 2;

/// What a source shows.
#[derive(Clone)]
struct Shown {
    size: [usize; 2],
    points: [u8; 4],
    /// Bytes from one row to the next.
    stride: usize,
    data: Vec<u8>,
    kind: c_int,
    timecode: i64,
}

impl Shown {
    fn new(points: &[u8; 4], size: [usize; 2], stride: usize, data: &[u8]) -> Shown {
        Shown {
            size,
            points: *points,
            stride,
            data: data.into(),
            kind: WHOLE,
            timecode: 0,
        }
    }

    /// Every point of the same colour.
    fn plain(size: [usize; 2], rgba: [u8; 4]) -> Shown {
        Shown::new(b"RGBA", size, size[0] * 4, &rgba.repeat(size[0] * size[1]))
    }
}

/// The library, which one test at a time has for itself.
struct Ground {
    ndi: Ndi,
    library: libloading::Library,
    _alone: MutexGuard<'static, ()>,
}

impl Ground {
    fn new() -> Ground {
        static ALONE: Mutex<()> = Mutex::new(());
        let alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
        let (ndi, _) = ndi_in::start(Some(&stand_in())).unwrap();
        // SAFETY: it is loaded already, so nothing of it runs again.
        #[expect(unsafe_code)]
        let library = unsafe { libloading::Library::new(stand_in()) }.unwrap();
        Ground {
            ndi,
            library,
            _alone: alone,
        }
    }

    /// From now on `name` shows this, and without it the source is gone.
    fn show(&self, name: &str, shown: Option<&Shown>) {
        let name = CString::new(name).unwrap();
        let raw = shown.map(|shown| {
            let halves = match &shown.points {
                b"UYVA" => 3,
                b"P216" => 4,
                _ => 2,
            };
            let all = shown.stride * shown.size[1] * halves / 2;
            assert_eq!(shown.data.len(), all, "the picture is whole");
            Raw {
                width: shown.size[0] as c_int,
                height: shown.size[1] as c_int,
                points: shown.points,
                rate: [50, 1],
                aspect: 0.0,
                kind: shown.kind,
                timecode: shown.timecode,
                data: shown.data.as_ptr(),
                stride: shown.stride as c_int,
                metadata: null(),
                timestamp: 0,
            }
        });
        let raw = raw.as_ref().map_or(null(), |raw| raw as *const Raw);
        // SAFETY: the function has this type, and the picture is whole.
        #[expect(unsafe_code)]
        unsafe {
            type Show = unsafe extern "C" fn(*const c_char, *const Raw);
            let show = self.library.get::<Show>(b"stand_in_show\0").unwrap();
            show(name.as_ptr(), raw);
        }
    }

    /// Nobody gets a picture, and no receiver ends, until they are let go.
    #[cfg(feature = "card")]
    fn hold(&self, held: bool) {
        // SAFETY: the function has this type.
        #[expect(unsafe_code)]
        unsafe {
            type Hold = unsafe extern "C" fn(bool);
            self.library.get::<Hold>(b"stand_in_hold\0").unwrap()(held);
        }
    }

    /// One of those that are held.
    #[cfg(feature = "card")]
    fn let_one_go(&self) {
        // SAFETY: the function has this type.
        #[expect(unsafe_code)]
        unsafe {
            type Go = unsafe extern "C" fn();
            self.library.get::<Go>(b"stand_in_let_one_go\0").unwrap()();
        }
    }

    /// How often somebody has asked for a picture or ended a receiver, those that are held too.
    #[cfg(feature = "card")]
    fn calls(&self) -> usize {
        self.count(b"stand_in_calls\0")
    }

    /// How many of them are held now.
    #[cfg(feature = "card")]
    fn held(&self) -> usize {
        self.count(b"stand_in_held\0")
    }

    /// How many receivers have been made and not ended.
    #[cfg(feature = "card")]
    fn receivers(&self) -> usize {
        self.count(b"stand_in_receivers\0")
    }

    #[cfg(feature = "card")]
    fn count(&self, of: &[u8]) -> usize {
        // SAFETY: the functions that are asked for all have this type.
        #[expect(unsafe_code)]
        unsafe {
            type Count = unsafe extern "C" fn() -> usize;
            self.library.get::<Count>(of).unwrap()()
        }
    }
}

impl Drop for Ground {
    fn drop(&mut self) {
        #[cfg(feature = "card")]
        self.hold(false);
    }
}

fn stand_in() -> PathBuf {
    let name = format!("{DLL_PREFIX}ndi_stand_in{DLL_SUFFIX}");
    std::env::current_exe().unwrap().with_file_name(name)
}

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, text: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().write(text)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// What `of` gives, and the lines that the library told meanwhile on this thread.
fn told<T>(of: impl FnOnce() -> T) -> (T, Vec<String>) {
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .without_time()
        .with_target(false)
        .with_level(false)
        .with_writer(move || writer.clone());
    let got = tracing::subscriber::with_default(subscriber.finish(), of);
    let lines = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    (got, lines.lines().map(str::to_string).collect())
}
