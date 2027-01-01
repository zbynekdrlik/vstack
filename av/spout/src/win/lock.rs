//! Finds out who has a lock of Spout, and gives back those that this thread has without knowing it.
//! Why is said in [`crate::lock`].

use super::failed;
use crate::lock::{owed, step, Holder, Step};
use crate::SpoutError;
use spout_names::{lock_of, LIST};
use std::ffi::c_void;
use std::sync::mpsc::{channel, Receiver};
use std::thread::JoinHandle;
use tracing::warn;
use windows::core::{Owned, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThreadId, OpenMutexW, OpenProcess, QueryFullProcessImageNameW,
    ReleaseMutex, SetEvent, WaitForMultipleObjects, INFINITE, MUTEX_MODIFY_STATE,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, SYNCHRONIZATION_SYNCHRONIZE,
};

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    /// `what` is 0 for a [`Count`] and 1 for an [`Owner`].
    fn NtQueryMutant(
        lock: HANDLE,
        what: i32,
        answer: *mut c_void,
        size: u32,
        written: *mut u32,
    ) -> i32;
}

/// `MUTANT_BASIC_INFORMATION`: the count, then whether this thread has it, then whether it was left
/// behind.
type Count = (i32, [u8; 4]);

/// `MUTANT_OWNER_INFORMATION`: the program and its thread, zeros when nobody has it.
type Owner = [usize; 2];

/// The lock with this name, if there is one.
fn find(name: &str) -> Option<Owned<HANDLE>> {
    let access = SYNCHRONIZATION_SYNCHRONIZE | MUTEX_MODIFY_STATE;
    // SAFETY: the name lives as long as the call, and what is opened is only here.
    unsafe {
        let lock = OpenMutexW(access, false, &HSTRING::from(name));
        lock.ok().map(|lock| Owned::new(lock))
    }
}

fn count(lock: HANDLE) -> Option<Count> {
    #[repr(C)]
    #[derive(Default)]
    struct Basic(i32, [u8; 4]);
    let mut basic = Basic::default();
    let (to, size) = ((&raw mut basic).cast(), size_of::<Basic>() as u32);
    // SAFETY: an open lock, and room for the answer.
    let status = unsafe { NtQueryMutant(lock, 0, to, size, std::ptr::null_mut()) };
    (status >= 0).then_some((basic.0, basic.1))
}

fn owner(lock: HANDLE) -> Option<Owner> {
    let mut owner = Owner::default();
    let (to, size) = ((&raw mut owner).cast(), size_of::<Owner>() as u32);
    // SAFETY: an open lock, and room for the answer.
    let status = unsafe { NtQueryMutant(lock, 1, to, size, std::ptr::null_mut()) };
    (status >= 0).then_some(owner)
}

/// Gives this lock back if the thread has it, as often as it does.
pub(super) fn give_back(name: &str) {
    let Some(lock) = find(name) else { return };
    let Some((count, [is_ours, ..])) = count(*lock) else {
        return;
    };
    let times = owed(count, is_ours != 0);
    for _ in 0..times {
        // SAFETY: this thread has it.
        if let Err(e) = unsafe { ReleaseMutex(*lock) } {
            warn!(lock = name, error = %e, "a lock of Spout is not given back");
            return;
        }
    }
    if times > 0 {
        warn!(
            lock = name,
            "a program died with this lock of Spout, it is given back"
        );
    }
}

pub(super) fn give_back_all(names: impl Iterator<Item = String>) {
    names.for_each(|name| give_back(&name));
}

/// Who has this lock, if it is another thread than this one.
pub(super) fn holder(name: &str) -> Option<Holder> {
    let [process, thread] = owner(*find(name)?)?.map(|id| id as u32);
    // SAFETY: a plain question.
    let us = unsafe { GetCurrentThreadId() };
    let is_other = thread != 0 && thread != us;
    is_other.then(|| Holder::new(process, path(process).as_deref()))
}

/// The program that has the list of all senders. One that has it for longer than a moment got it
/// from a dead program, and no sender can be listed until it ends.
pub fn holder_of_the_list() -> Option<Holder> {
    holder(&lock_of(LIST))
}

/// The path of a program, if it may be read.
fn path(process: u32) -> Option<String> {
    // SAFETY: the program is open as long as it is asked, and `length` is that of the room for the
    // answer.
    unsafe {
        let program = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process).ok()?;
        let program = Owned::new(program);
        let mut path = [0; 1024];
        let mut length = path.len() as u32;
        let to = PWSTR(path.as_mut_ptr());
        QueryFullProcessImageNameW(*program, PROCESS_NAME_WIN32, to, &mut length).ok()?;
        Some(String::from_utf16_lossy(&path[..length as usize]))
    }
}

/// How a [`Sentinel`] ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    /// It got the list and gave it back. `died`: the program that had it is dead.
    GivenBack {
        died: bool,
    },
    /// It was told to stop before that.
    Stopped,
    Failed(String),
}

/// Waits for the list of all senders while another program keeps it, and gives it back as soon as
/// that one ends. Without it the next receiver would get the list from the dead program and keep it.
pub struct Sentinel {
    stop: Owned<HANDLE>,
    ended: Receiver<End>,
    thread: Option<JoinHandle<()>>,
}

impl Sentinel {
    pub fn start() -> Result<Sentinel, SpoutError> {
        Sentinel::at(&lock_of(LIST))
    }

    /// At another lock than that of the list, for tests.
    pub(super) fn at(name: &str) -> Result<Sentinel, SpoutError> {
        // SAFETY: a plain call, and what it makes is only here.
        let stop = unsafe {
            let stop = CreateEventW(None, true, false, PCWSTR::null());
            Owned::new(stop.map_err(failed("CreateEventW"))?)
        };
        let (name, event) = (name.to_owned(), stop.0 as usize);
        let (tell, ended) = channel();
        let work = move || {
            // Nobody listens any more when the sentinel was dropped.
            let _ = tell.send(wait(&name, HANDLE(event as *mut c_void)));
        };
        let thread = std::thread::Builder::new().name("spout-sentinel".into());
        let call = "the thread of the sentinel";
        let thread = thread
            .spawn(work)
            .map_err(|_| SpoutError::Nothing { call })?;
        Ok(Sentinel {
            stop,
            ended,
            thread: Some(thread),
        })
    }

    /// How it ended, told once; `None` while it waits.
    pub fn ended(&self) -> Option<End> {
        self.ended.try_recv().ok()
    }

    /// Ends the wait.
    pub fn stop(&mut self) {
        // SAFETY: the event is open.
        let _ = unsafe { SetEvent(*self.stop) };
        if let Some(thread) = self.thread.take() {
            // A panic there was already told.
            let _ = thread.join();
        }
    }
}

impl Drop for Sentinel {
    fn drop(&mut self) {
        self.stop();
    }
}

/// `stop` is open until this has ended.
fn wait(name: &str, stop: HANDLE) -> End {
    let Some(lock) = find(name) else {
        return End::Failed(format!("there is no lock {name}"));
    };
    // SAFETY: both are open.
    let wait = unsafe { WaitForMultipleObjects(&[stop, *lock], false, INFINITE) };
    match step(wait.0) {
        Step::Stop => End::Stopped,
        Step::Fail => End::Failed(format!("the wait ended with {:#x}", wait.0)),
        // SAFETY: the wait gave this thread the lock.
        Step::GiveBack { died } => match unsafe { ReleaseMutex(*lock) } {
            Ok(()) => End::GivenBack { died },
            Err(e) => End::Failed(format!("the lock is not given back: {e}")),
        },
    }
}
