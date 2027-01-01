//! What our own library, nstack, tells about its streams: which build it is, who comes and goes,
//! what was lost and why (wall-songs#28). The closed one has no such function and tells nothing.

#![allow(unsafe_code)] // one function of the library, and the one that it calls

use libloading::Library;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::path::Path;
use std::sync::Once;
use tracing::{info, warn};

type Tell = unsafe extern "C" fn(user: *mut c_void, wrong: c_int, what: *const c_char);
type Listen = unsafe extern "C" fn(tell: Option<Tell>, user: *mut c_void);

/// Has the notes of the loaded `library` in our log from now on.
pub fn hear(library: &Path) {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let _ = listen(library);
    });
}

/// `false` when the library has nothing to tell.
fn listen(library: &Path) -> bool {
    // SAFETY: it is loaded already, so nothing of it runs again.
    let Ok(library) = (unsafe { Library::new(library) }) else {
        return false;
    };
    // SAFETY: the function has this type in every version of nstack.
    let Ok(listen) = (unsafe { library.get::<Listen>(b"nstack_log\0") }) else {
        return false;
    };
    // SAFETY: `note` needs no `user` and can be called on every thread until the program ends.
    unsafe { listen(Some(note), std::ptr::null_mut()) };
    // It calls `note` for as long as this program runs.
    std::mem::forget(library);
    true
}

unsafe extern "C" fn note(_: *mut c_void, wrong: c_int, what: *const c_char) {
    if what.is_null() {
        return;
    }
    // SAFETY: the library gives a text that ends with a zero and stays until this returns.
    let what = unsafe { CStr::from_ptr(what) }.to_string_lossy();
    match wrong {
        0 => info!(target: "nstack", "{what}"),
        _ => warn!(target: "nstack", "{what}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env::consts::{DLL_PREFIX, DLL_SUFFIX};
    use std::io::Write;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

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

    fn logged(what: impl FnOnce()) -> String {
        let log = Log::default();
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_writer(move || writer.clone());
        tracing::subscriber::with_default(subscriber.finish(), what);
        String::from_utf8(log.0.lock().unwrap().clone()).unwrap()
    }

    /// `examples/stand_in.rs`, which is built with the tests.
    fn stand_in() -> PathBuf {
        let name = format!("examples/{DLL_PREFIX}stand_in{DLL_SUFFIX}");
        let tests = std::env::current_exe().unwrap();
        let mut built = tests.ancestors().map(|folder| folder.join(&name));
        built.find(|library| library.exists()).expect(&name)
    }

    #[test]
    fn what_the_library_tells_is_in_our_log() {
        let library = stand_in();
        let told = " INFO nstack: stand-in 1.0\n WARN nstack: TXT: a listener is gone\n";
        let streams = || (0..2).for_each(|_| hear(&library));
        assert_eq!(logged(streams), told, "once, however many streams");
        assert_eq!(logged(|| assert!(listen(&library))), told);
    }

    #[test]
    fn a_library_with_nothing_to_tell_is_no_trouble() {
        let own = std::env::current_exe().unwrap();
        for library in [own.as_path(), Path::new("/no/such/library")] {
            assert_eq!(logged(|| assert!(!listen(library))), "");
        }
    }
}
