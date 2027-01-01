//! What Spout keeps in shared memory, read as every receiver reads it.

use crate::{Entry, LIST, NamesError, is_missing, listed, lock_of};
use std::ffi::{CStr, CString};
use std::slice::from_raw_parts;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::System::Memory::{
    FILE_MAP_READ, MEM_COMMIT, MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
    OpenFileMappingA, UnmapViewOfFile, VirtualQuery,
};
use windows::Win32::System::Threading::{CreateMutexA, ReleaseMutex, WaitForSingleObject};
use windows::core::{Error, PCSTR};

/// The library waits so long for a lock, too.
const WAIT_MS: u32 = 67;

fn failed(call: &'static str) -> impl Fn(Error) -> NamesError {
    move |e| NamesError::Windows {
        call,
        code: e.code().0 as u32,
    }
}

/// Closed when dropped.
pub struct Handle(pub HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: it is open and only here.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

struct View(MEMORY_MAPPED_VIEW_ADDRESS);

impl Drop for View {
    fn drop(&mut self) {
        // SAFETY: it is mapped and only here.
        let _ = unsafe { UnmapViewOfFile(self.0) };
    }
}

/// The names of all senders on this computer.
pub fn senders() -> Result<Vec<String>, NamesError> {
    let list = memory(&CString::new(LIST).expect("it has no zero"), true)?;
    Ok(list.map(|list| listed(&list)).unwrap_or_default())
}

/// What Spout says about the sender `name`; `None` when there is none.
pub fn entry(name: &CStr) -> Result<Option<Entry>, NamesError> {
    read(name, true)
}

/// Like [`entry`], for who asks before every picture: it waits for no lock. When the sender writes at
/// that moment, half of it can be old.
pub fn glance(name: &CStr) -> Result<Option<Entry>, NamesError> {
    read(name, false)
}

fn read(name: &CStr, in_turn: bool) -> Result<Option<Entry>, NamesError> {
    let Some(bytes) = memory(name, in_turn)? else {
        return Ok(None);
    };
    let cut = || NamesError::Entry {
        name: name.to_string_lossy().into(),
        why: "it is too short",
    };
    Entry::read(&bytes).map(Some).ok_or_else(cut)
}

/// Whether Spout has an entry for the sender `name`. It waits for no lock.
pub fn has_entry(name: &CStr) -> bool {
    // SAFETY: the name ends with a zero.
    let file = unsafe { OpenFileMappingA(FILE_MAP_READ.0, false, PCSTR(name.as_ptr().cast())) };
    match file.map(Handle) {
        Ok(_) => true,
        // One that may not be read is there, too.
        Err(e) => !is_missing(e.code().0 as u32),
    }
}

/// A copy of the shared memory with this name; `None` when there is none. `in_turn`: nobody writes
/// meanwhile.
fn memory(name: &CStr, in_turn: bool) -> Result<Option<Vec<u8>>, NamesError> {
    let pointer = |name: &CStr| PCSTR(name.as_ptr().cast());
    let spelled = name.to_string_lossy();
    // SAFETY: the names end with a zero. The view is as long as `VirtualQuery` says, it can be read
    // because it is committed, and it stays until the copy is made.
    unsafe {
        let file = match OpenFileMappingA(FILE_MAP_READ.0, false, pointer(name)) {
            Ok(file) => Handle(file),
            Err(e) if is_missing(e.code().0 as u32) => return Ok(None),
            Err(e) => return Err(failed("OpenFileMappingA")(e)),
        };
        let view = View(MapViewOfFile(file.0, FILE_MAP_READ, 0, 0, 0));
        if view.0.Value.is_null() {
            return Err(failed("MapViewOfFile")(Error::from_thread()));
        }
        let mut region = MEMORY_BASIC_INFORMATION::default();
        let size = size_of_val(&region);
        if VirtualQuery(Some(view.0.Value), &mut region, size) == 0 {
            return Err(failed("VirtualQuery")(Error::from_thread()));
        }
        if region.State != MEM_COMMIT {
            let (name, why) = (spelled.into(), "its memory is not there");
            return Err(NamesError::Entry { name, why });
        }
        let copy = || from_raw_parts(view.0.Value.cast::<u8>(), region.RegionSize).to_vec();
        if !in_turn {
            return Ok(Some(copy()));
        }
        let lock = CString::new(lock_of(&spelled)).expect("it has no zero");
        let lock = CreateMutexA(None, false, pointer(&lock)).map_err(failed("CreateMutexA"))?;
        let lock = Handle(lock);
        let wait = WaitForSingleObject(lock.0, WAIT_MS);
        // Whoever had it before died with it, and nobody knows what stands there. It is ours now.
        if wait == WAIT_ABANDONED {
            let _ = ReleaseMutex(lock.0);
        }
        if wait != WAIT_OBJECT_0 {
            let (name, why) = (spelled.into(), "another program holds it");
            return Err(NamesError::Entry { name, why });
        }
        let bytes = copy();
        ReleaseMutex(lock.0).map_err(failed("ReleaseMutex"))?;
        Ok(Some(bytes))
    }
}
