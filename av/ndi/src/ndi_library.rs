//! Which file the C functions come from (vstack#154): NDI's own SDK, or nstack, our library with the
//! same functions. Both are opened at run time, so nothing here needs either to be built.

use super::NdiLib;
use anyhow::{Context, Result};
use libloading::Library;
use std::collections::BTreeSet;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Mutex;

pub use crate::library::NdiLibrary;

impl NdiLibrary {
    /// Its file, the first that is there counts.
    fn files(self) -> &'static [&'static str] {
        match self {
            Self::Sdk => &["libndi.so.6", "libndi.so.5", "libndi.so"],
            Self::Nstack => &["libnstack.so"],
        }
    }

    /// Where it may lie: what these variables name, then these folders.
    fn places(self) -> (&'static [&'static str], &'static [&'static str]) {
        match self {
            Self::Sdk => (
                &[
                    "NDI_RUNTIME_DIR_V6",
                    "NDI_RUNTIME_DIR_V5",
                    "NDI_RUNTIME_DIR",
                ],
                &["/usr/lib/ndi", "/usr/local/lib/ndi", "/opt/ndi/lib", "."],
            ),
            Self::Nstack => (&["NSTACK_DIR"], &["/usr/lib/nstack"]),
        }
    }

    /// Every path to try, the best first. Without a folder the system looks for it.
    fn paths(self, variable: impl Fn(&str) -> Option<String>) -> Vec<PathBuf> {
        let (variables, folders) = self.places();
        let named = variables.iter().filter_map(|v| variable(v));
        let folders = named.chain(folders.iter().map(|f| f.to_string()));
        let files = |folder: String| self.files().iter().map(move |f| Path::new(&folder).join(f));
        let there = folders.flat_map(files).filter(|p| p.exists());
        there
            .chain(self.files().iter().map(PathBuf::from))
            .collect()
    }
}

impl NdiLib {
    pub(super) fn open(which: NdiLibrary) -> Result<Self> {
        Self::open_from(which, |v| std::env::var(v).ok())
    }

    fn open_from(which: NdiLibrary, variable: impl Fn(&str) -> Option<String>) -> Result<Self> {
        // a file that is there and cannot be opened says more than the names tried after it
        let (mut broken, mut missing) = (None, String::new());
        for path in which.paths(variable) {
            // SAFETY: both are made to be opened by programs, and nothing of theirs is used after they
            // are closed. The threads that nstack still has then find its code: it is linked to stay in
            // memory (`-z nodelete`).
            match unsafe { Library::new(&path) } {
                Ok(library) => {
                    if is_new(&library, &path) {
                        tracing::info!("{} is {}", which.name(), path.display());
                        if which == NdiLibrary::Nstack {
                            tell_us(&library);
                        }
                    }
                    return Self::init_from_library(library)
                        .with_context(|| format!("{path:?} cannot be used as {}", which.name()));
                }
                Err(e) if !is_missing(&path, &e.to_string()) => {
                    let (path, e) = (path.display().to_string(), e.to_string());
                    let why = e.strip_prefix(&format!("{path}: ")).unwrap_or(&e);
                    tracing::debug!("{path}: {why}");
                    broken.get_or_insert(format!("{path}: {why}"));
                }
                Err(e) => missing = e.to_string(),
            }
        }
        match broken {
            Some(why) => anyhow::bail!("{} cannot be opened: {why}", which.name()),
            None => anyhow::bail!("{} was not found: {missing}", which.name()),
        }
    }
}

/// Whether the loader found no such file, by what it says.
fn is_missing(path: &Path, error: &str) -> bool {
    // with another name in front it is something that the file needs
    error.strip_prefix(&*path.to_string_lossy())
        == Some(": cannot open shared object file: No such file or directory")
}

/// nstack's `nstack_log`: from then on it calls the given function with what happens.
type NstackLog = unsafe extern "C" fn(
    Option<unsafe extern "C" fn(*mut c_void, c_int, *const c_char)>,
    *mut c_void,
);

/// Whether this is the first time that a library is opened, which a program does for each search. One that
/// stays in memory has its functions where they were, and another file at the same path has them elsewhere.
fn is_new(library: &Library, path: &Path) -> bool {
    static SEEN: Mutex<BTreeSet<(PathBuf, usize)>> = Mutex::new(BTreeSet::new());
    // SAFETY: only the address is read.
    let at = unsafe { library.get::<*const c_void>(b"NDIlib_initialize") };
    let at = at.map_or(0, |f| *f as usize);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    seen.insert((path.to_path_buf(), at))
}

/// It answers with its version.
fn tell_us(library: &Library) {
    // SAFETY: the type is that of nstack's function, and `log` can be called at any time.
    unsafe {
        if let Ok(nstack_log) = library.get::<NstackLog>(b"nstack_log") {
            nstack_log(Some(log), ptr::null_mut());
        }
    }
}

/// What nstack tells: 0 when all is as it should be, else something is wrong. It has a target of its own,
/// for a program that wants it in its log without what av-ndi says of each search.
unsafe extern "C" fn log(_user: *mut c_void, wrong: c_int, what: *const c_char) {
    // SAFETY: nstack gives a text that ends with a zero and lives through the call.
    let what = unsafe { CStr::from_ptr(what) }.to_string_lossy();
    match wrong {
        0 => tracing::info!(target: "nstack", "{what}"),
        _ => tracing::warn!(target: "nstack", "{what}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_that_a_variable_names_comes_first_and_the_system_last() {
        let folder = std::env::temp_dir().join(format!("av-ndi-library-{}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        for file in ["libnstack.so", "libndi.so.5"] {
            std::fs::write(folder.join(file), "").unwrap();
        }
        let named = |name: &'static str| {
            let folder = folder.to_str().unwrap().to_string();
            move |v: &str| (v == name).then(|| folder.clone())
        };
        let ours = NdiLibrary::Nstack.paths(named("NSTACK_DIR"));
        assert_eq!(ours.first(), Some(&folder.join("libnstack.so")));
        assert_eq!(ours.last(), Some(&PathBuf::from("libnstack.so")));
        let sdk = NdiLibrary::Sdk.paths(named("NDI_RUNTIME_DIR_V5"));
        assert_eq!(sdk.first(), Some(&folder.join("libndi.so.5")));
        assert!(sdk.ends_with(&["libndi.so.6", "libndi.so.5", "libndi.so"].map(PathBuf::from)));
        // one never takes the other's place
        assert!(!NdiLibrary::Nstack
            .paths(named("NDI_RUNTIME_DIR_V6"))
            .contains(&folder.join("libnstack.so")));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// What [`NdiLib`] looks for in either library.
    const FUNCTIONS: [&str; 19] = [
        "NDIlib_initialize",
        "NDIlib_destroy",
        "NDIlib_send_create",
        "NDIlib_send_destroy",
        "NDIlib_send_send_video_v2",
        "NDIlib_send_send_video_async_v2",
        "NDIlib_send_send_audio_v3",
        "NDIlib_send_get_no_connections",
        "NDIlib_find_create_v2",
        "NDIlib_find_destroy",
        "NDIlib_find_wait_for_sources",
        "NDIlib_find_get_current_sources",
        "NDIlib_recv_create_v3",
        "NDIlib_recv_destroy",
        "NDIlib_recv_capture_v3",
        "NDIlib_recv_free_video_v2",
        "NDIlib_recv_free_audio_v3",
        "NDIlib_recv_send_metadata",
        "NDIlib_recv_get_performance",
    ];

    /// A library with the functions of the SDK, which do nothing, and with `nstack_log`, which tells
    /// something at once and counts who asked for it in `asked`.
    fn stand_in(file: &Path) {
        stand_in_with(file, &[]);
    }

    /// [`stand_in`] with `more` functions.
    fn stand_in_with(file: &Path, more: &[String]) {
        let mut code = String::from(
            "int asked = 0;\n\
             void nstack_log(void (*tell)(void*, int, const char*), void* user) {\n\
             asked++; tell(user, 0, \"all is well\"); tell(user, 1, \"all is not\"); }\n",
        );
        for name in FUNCTIONS.into_iter().chain(more.iter().map(String::as_str)) {
            code += &format!("int {name}(void) {{ return 1; }}\n");
        }
        let source = file.with_extension("c");
        std::fs::write(&source, code).unwrap();
        let made = std::process::Command::new("cc")
            .args(["-shared", "-fPIC", "-Wl,-z,nodelete", "-o"])
            .args([file, &source])
            .status();
        assert!(made.expect("cc, which cargo needs too").success());
    }

    #[test]
    fn ours_is_asked_to_tell_what_happens_and_the_sdk_is_not() {
        let folder = std::env::temp_dir().join(format!("av-ndi-stand-in-{}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        for (which, file, want) in [
            (NdiLibrary::Nstack, "libnstack.so", 1),
            (NdiLibrary::Sdk, "libndi.so.6", 0),
        ] {
            stand_in(&folder.join(file));
            let lib = NdiLib::open_from(which, |_| folder.to_str().map(String::from)).unwrap();
            // SAFETY: the stand-in has it, as an int.
            let asked = unsafe { **lib._library.get::<*const c_int>(b"asked").unwrap() };
            assert_eq!(asked, want, "{}", which.name());
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// vstack#205: a library without a frame sync does everything else.
    #[test]
    fn a_library_opens_with_the_frame_sync_functions_and_without() {
        let dir = tempfile::tempdir().unwrap();
        let (with, without) = (dir.path().join("with"), dir.path().join("without"));
        let has = |folder: &Path| {
            let folder = folder.to_str().map(String::from);
            let lib = NdiLib::open_from(NdiLibrary::Nstack, |_| folder.clone()).unwrap();
            lib.framesync.is_some()
        };
        let sync = ["create", "destroy", "capture_video", "free_video"];
        let sync = sync.map(|f| format!("NDIlib_framesync_{f}"));
        for (folder, functions) in [(&with, &sync[..]), (&without, &sync[..3])] {
            std::fs::create_dir(folder).unwrap();
            stand_in_with(&folder.join("libnstack.so"), functions);
        }
        assert!(has(&with));
        assert!(!has(&without));
    }

    /// vstack#166: a program that looks for a source each second had to choose between nstack's notes and
    /// a journal without a line each second.
    #[test]
    fn what_ours_tells_has_a_target_of_its_own_and_its_version_comes_once() {
        let (dir, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        stand_in(&dir.path().join("libnstack.so"));
        stand_in(&other.path().join("libnstack.so"));
        let out = tempfile::NamedTempFile::new().unwrap();
        let to = out.reopen().unwrap();
        let journal = tracing_subscriber::fmt()
            .with_env_filter("nstack=info")
            .with_writer(move || to.try_clone().unwrap())
            .with_ansi(false)
            .without_time()
            .finish();
        tracing::subscriber::with_default(journal, || {
            let open = |dir: &tempfile::TempDir| {
                let folder = dir.path().to_str().map(String::from);
                NdiLib::open_from(NdiLibrary::Nstack, |_| folder.clone()).unwrap()
            };
            // another file is another library, which is asked too
            let _all = (open(&dir), open(&dir), open(&other));
        });
        let said = std::fs::read_to_string(out.path()).unwrap();
        let once = " INFO nstack: all is well\n WARN nstack: all is not\n";
        assert_eq!(said, once.repeat(2));
    }

    /// Review of 2.3.0: a program whose library gives no sender opens it again every 2 s, and each time the
    /// journal had where it lies and that it was loaded.
    #[test]
    fn where_a_library_lies_is_said_once() {
        let dir = tempfile::tempdir().unwrap();
        stand_in(&dir.path().join("libnstack.so"));
        let out = tempfile::NamedTempFile::new().unwrap();
        let to = out.reopen().unwrap();
        let journal = tracing_subscriber::fmt()
            .with_env_filter("av_ndi=info")
            .with_writer(move || to.try_clone().unwrap())
            .finish();
        tracing::subscriber::with_default(journal, || {
            for _ in 0..3 {
                let folder = dir.path().to_str().map(String::from);
                NdiLib::open_from(NdiLibrary::Nstack, |_| folder.clone()).unwrap();
            }
        });
        let said = std::fs::read_to_string(out.path()).unwrap();
        assert_eq!(said.lines().count(), 1, "{said}");
        let file = dir.path().join("libnstack.so");
        assert!(said.contains(&format!("nstack is {}", file.display())));
    }

    /// Review of 1.9.41: a file for another system, or one that needs something this box lacks, was
    /// told to be missing.
    #[test]
    fn a_file_that_cannot_be_opened_is_named_with_the_reason() {
        let folder = std::env::temp_dir().join(format!("av-ndi-broken-{}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        let file = folder.join("libnstack.so");
        std::fs::write(&file, "no library").unwrap();
        let named = |_: &str| folder.to_str().map(String::from);
        let Err(e) = NdiLib::open_from(NdiLibrary::Nstack, named) else {
            panic!("it is no library");
        };
        std::fs::remove_dir_all(&folder).unwrap();
        let e = e.to_string();
        let begin = format!("nstack cannot be opened: {}: ", file.display());
        assert!(e.starts_with(&begin), "{e}");
        assert!(e.contains("file too short"), "{e}");
    }

    /// The loader looks for a bare name in the system's folders, and a file that is there may need one
    /// that is not.
    #[test]
    fn only_a_file_that_is_not_there_is_missing() {
        let name = Path::new("libndi.so.6");
        let missing = "cannot open shared object file: No such file or directory";
        assert!(is_missing(name, &format!("libndi.so.6: {missing}")));
        assert!(!is_missing(name, &format!("libavahi.so.3: {missing}")));
        assert!(!is_missing(name, "/usr/lib/libndi.so.6: file too short"));
    }

    #[test]
    fn a_library_that_is_not_there_is_named() {
        // no test machine has it where the system looks
        let rate = av_capture::capture::FrameRate {
            numerator: 60,
            denominator: 1,
        };
        let nstack = NdiLibrary::Nstack;
        for e in [
            NdiLib::open(nstack).err(),
            super::super::NdiSender::with_library(nstack, "A", rate).err(),
            super::super::NdiFinder::with_library(nstack).err(),
        ] {
            let e = e.expect("it is there").to_string();
            assert!(e.starts_with("nstack was not found: libnstack.so"), "{e}");
        }
    }
}
