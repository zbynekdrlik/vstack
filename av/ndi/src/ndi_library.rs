//! Which file the C functions come from (vstack#154): NDI's own SDK, or nstack, our library with the
//! same functions. Both are opened at run time, so nothing here needs either to be built.

use super::NdiLib;
use anyhow::{Context, Result};
use libloading::Library;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::path::{Path, PathBuf};
use std::ptr;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum NdiLibrary {
    #[default]
    Sdk,
    /// Ours. It tells what happens to a stream and why, which goes to the log.
    Nstack,
}

impl NdiLibrary {
    pub fn name(self) -> &'static str {
        match self {
            Self::Sdk => "the NDI SDK",
            Self::Nstack => "nstack",
        }
    }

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
    /// NDI's own SDK.
    pub(super) fn load() -> Result<Self> {
        Self::open(NdiLibrary::Sdk)
    }

    pub(super) fn open(which: NdiLibrary) -> Result<Self> {
        let mut last = None;
        for path in which.paths(|v| std::env::var(v).ok()) {
            tracing::debug!("trying {} at {path:?}", which.name());
            // SAFETY: both are made to be opened by programs; nothing of theirs is used after they
            // are closed.
            match unsafe { Library::new(&path) } {
                Ok(library) => {
                    if which == NdiLibrary::Nstack {
                        tell_us(&library);
                    }
                    return Self::init_from_library(library)
                        .with_context(|| format!("{path:?} is not {}", which.name()));
                }
                Err(e) => last = Some(e),
            }
        }
        let why = last.map_or_else(String::new, |e| format!(": {e}"));
        anyhow::bail!("{} was not found{why}", which.name())
    }
}

/// nstack's `nstack_log`: from then on it calls the given function with what happens.
type NstackLog = unsafe extern "C" fn(
    Option<unsafe extern "C" fn(*mut c_void, c_int, *const c_char)>,
    *mut c_void,
);

fn tell_us(library: &Library) {
    // SAFETY: the type is that of nstack's function, and `log` can be called at any time.
    unsafe {
        if let Ok(nstack_log) = library.get::<NstackLog>(b"nstack_log") {
            nstack_log(Some(log), ptr::null_mut());
        }
    }
}

/// What nstack tells: 0 when all is as it should be, else something is wrong.
unsafe extern "C" fn log(_user: *mut c_void, wrong: c_int, what: *const c_char) {
    // SAFETY: nstack gives a text that ends with a zero and lives through the call.
    let what = unsafe { CStr::from_ptr(what) }.to_string_lossy();
    match wrong {
        0 => tracing::info!("nstack: {what}"),
        _ => tracing::warn!("nstack: {what}"),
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

    #[test]
    fn a_library_that_is_not_there_is_named() {
        // no test machine has it where the system looks
        let Err(e) = NdiLib::open(NdiLibrary::Nstack) else {
            panic!("it is there");
        };
        let e = e.to_string();
        assert!(e.starts_with("nstack was not found: libnstack.so"), "{e}");
    }
}
