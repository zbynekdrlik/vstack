//! The CPU cores the service runs on (vstack#51, cam1 finding 10.12.2026: vdisplay's threads on
//! the core of the grabber's xhci IRQ cost camera-box's capture ~3 % of its frames). The config's
//! `cpus` (a box setting dcontroller sets) is applied live with `sched_setaffinity` to every
//! thread of the process (`/proc/self/task`), the NDI library's own included. A new thread inherits
//! its creator's set, and a pass every [`REAPPLY`] catches one made while a walk ran. `None` =
//! the cores the process was started with (its unit's `CPUAffinity`), read once at start.
//!
//! The decisions ([`Affinity`]: which set, when to log, what a refusal keeps) run over the
//! [`Tasks`] trait and are tested on a fake; [`Proc`] is the syscalls.

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;
use vdisplay_config::cpus::list_text;
use vdisplay_config::Config;

/// How often the set is applied again, for a thread made while the last walk ran.
pub const REAPPLY: Duration = Duration::from_secs(5);

/// The process's threads and their CPU sets.
pub trait Tasks: Send + Sync {
    /// Every thread of the process (its tids).
    fn tids(&self) -> io::Result<Vec<i32>>;
    /// Put thread `tid` on `cpus`.
    fn set(&self, tid: i32, cpus: &[u32]) -> io::Result<()>;
    /// The cores the process (its main thread) runs on now, ascending.
    fn get(&self) -> io::Result<Vec<u32>>;
}

/// The set a pass applies: the config's, else the one the process was started with; `None`
/// when neither is known (nothing to apply).
pub fn target(config: Option<&[u32]>, start: Option<&[u32]>) -> Option<Vec<u32>> {
    config.or(start).map(<[u32]>::to_vec)
}

/// Put every thread on `cpus`; the number of threads moved. A thread that ended meanwhile
/// (ESRCH) is skipped; any other refusal stops the walk. Linux has no per-process affinity
/// call: a tid that ended between the listing and its call could in theory be reused by
/// another process (pid_max is 4M on the boxes; accepted).
pub fn set_all(tasks: &dyn Tasks, cpus: &[u32]) -> Result<usize, String> {
    let tids = tasks
        .tids()
        .map_err(|e| format!("listing the threads: {e}"))?;
    let mut moved = 0;
    for tid in tids {
        match tasks.set(tid, cpus) {
            Ok(()) => moved += 1,
            Err(e) if e.raw_os_error() == Some(libc::ESRCH) => {}
            Err(e) => return Err(format!("thread {tid}: {e}")),
        }
    }
    Ok(moved)
}

/// What a pass left: the set in force and why the config's was refused.
#[derive(Debug, Default)]
struct State {
    applied: Option<Vec<u32>>,
    /// The config's set the kernel refused (its error in `error`): not tried again until the
    /// config names another, so a partly refused walk never moves threads back and forth.
    refused: Option<Vec<u32>>,
    error: Option<String>,
}

/// A line a pass logs: [`Affinity::pass`] decides, [`Affinity::apply`] writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Log {
    Info(String),
    Warn(String),
}

/// The process's CPU set, kept on the config's `cpus`.
pub struct Affinity {
    tasks: Arc<dyn Tasks>,
    /// The cores the process was started with (`None` = unreadable).
    start: Option<Vec<u32>>,
    state: Mutex<State>,
}

impl Affinity {
    /// Read the start set once (the unit's `CPUAffinity`), before any thread of the service.
    pub fn new(tasks: Arc<dyn Tasks>) -> Self {
        let start = match tasks.get() {
            Ok(s) => {
                tracing::info!("cpus: started on {}", list_text(Some(&s)));
                Some(s)
            }
            Err(e) => {
                tracing::warn!(
                    "cpus: the start set is unreadable ({e}); null cpus applies nothing"
                );
                None
            }
        };
        Self {
            state: Mutex::new(State {
                applied: start.clone(),
                refused: None,
                error: None,
            }),
            tasks,
            start,
        }
    }

    /// Put every thread on the config's `cpus` (`None` = the start set) and log what changed.
    pub fn apply(&self, cpus: Option<&[u32]>) {
        for line in self.pass(cpus) {
            match line {
                Log::Info(m) => tracing::info!("{m}"),
                Log::Warn(m) => tracing::warn!("{m}"),
            }
        }
    }

    /// One pass: every thread on the config's set, and the lines to log. A change logs old ->
    /// new, a pass that changes nothing logs nothing. A refused set (e.g. only offline cores)
    /// puts every thread back on the set in force, becomes the status's `cpus_error` and is
    /// logged once; until the config names another set, a pass keeps every thread on the set in
    /// force instead of trying the refused one again. A set that then applies clears the error.
    pub fn pass(&self, cpus: Option<&[u32]>) -> Vec<Log> {
        let Some(want) = target(cpus, self.start.as_deref()) else {
            return vec![];
        };
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.refused.as_deref() == Some(&want[..]) {
            // a thread made since the last pass inherits its creator's set: keep it on ours
            if let Some(prev) = st.applied.clone() {
                let _ = set_all(&*self.tasks, &prev);
            }
            return vec![];
        }
        let mut out = Vec::new();
        match set_all(&*self.tasks, &want) {
            Ok(moved) => {
                if st.applied.as_deref() != Some(&want[..]) {
                    out.push(Log::Info(format!(
                        "cpus: {} -> {} ({moved} threads)",
                        text(st.applied.as_deref()),
                        list_text(Some(&want))
                    )));
                    st.applied = Some(want);
                }
                st.refused = None;
                if let Some(e) = st.error.take() {
                    out.push(Log::Info(format!(
                        "cpus: applied; the earlier refusal is over ({e})"
                    )));
                }
            }
            Err(e) => {
                let mut error = format!(
                    "cpus {} refused ({e}), staying on {}",
                    list_text(Some(&want)),
                    text(st.applied.as_deref())
                );
                // the walk may have moved some threads before the refusal: all back
                if let Some(prev) = st.applied.as_deref() {
                    if let Err(back) = set_all(&*self.tasks, prev) {
                        error.push_str(&format!("; putting the threads back failed: {back}"));
                    }
                }
                out.push(Log::Warn(error.clone()));
                st.refused = Some(want);
                st.error = Some(error);
            }
        }
        out
    }

    /// The status's `cpus` (the cores the process runs on now) and `cpus_error`.
    pub fn status(&self) -> (Option<Vec<u32>>, Option<String>) {
        let error = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .error
            .clone();
        (self.tasks.get().ok(), error)
    }

    /// Apply each config the API applies, and again every [`REAPPLY`], until the config's
    /// sender is gone.
    pub async fn follow(self: Arc<Self>, mut rx: watch::Receiver<Config>) {
        let mut tick = tokio::time::interval(REAPPLY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                changed = rx.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    let cpus = rx.borrow_and_update().cpus.clone();
                    self.apply(cpus.as_deref());
                }
                _ = tick.tick() => {
                    let cpus = rx.borrow().cpus.clone();
                    self.apply(cpus.as_deref());
                }
            }
        }
    }
}

/// A set as the log names it.
fn text(cpus: Option<&[u32]>) -> String {
    match cpus {
        Some(c) => list_text(Some(c)),
        None => "an unknown set".to_string(),
    }
}

/// The process's own threads, through `/proc/self/task` and the affinity syscalls.
pub struct Proc;

impl Tasks for Proc {
    fn tids(&self) -> io::Result<Vec<i32>> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir("/proc/self/task")? {
            if let Some(tid) = entry?.file_name().to_str().and_then(|n| n.parse().ok()) {
                out.push(tid);
            }
        }
        Ok(out)
    }

    fn set(&self, tid: i32, cpus: &[u32]) -> io::Result<()> {
        // SAFETY: an all-zero cpu_set_t is a valid empty set.
        let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
        for &c in cpus {
            if c as usize >= libc::CPU_SETSIZE as usize {
                return Err(io::Error::from_raw_os_error(libc::EINVAL));
            }
            // SAFETY: c is inside the set (checked above)
            unsafe { libc::CPU_SET(c as usize, &mut set) };
        }
        // SAFETY: `set` is a live cpu_set_t of the size passed.
        let rc = unsafe { libc::sched_setaffinity(tid, std::mem::size_of_val(&set), &set) };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    fn get(&self) -> io::Result<Vec<u32>> {
        // SAFETY: an all-zero cpu_set_t is a valid empty set.
        let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
        // SAFETY: `set` is a live cpu_set_t of the size passed; the pid is the main thread's.
        let rc = unsafe {
            libc::sched_getaffinity(libc::getpid(), std::mem::size_of_val(&set), &mut set)
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((0..libc::CPU_SETSIZE as usize)
            // SAFETY: c runs inside the set's size
            .filter(|&c| unsafe { libc::CPU_ISSET(c, &set) })
            .map(|c| c as u32)
            .collect())
    }
}

#[cfg(test)]
#[path = "cpus_tests.rs"]
mod tests;
