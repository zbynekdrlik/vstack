//! vstack#134 -- the camera switched off and on over the API (dcontroller's rig-service contract
//! §3), so a camera box can serve as a display only.
//!
//! The process stays up and its capture side stops. [`PowerSwitch::follow`] runs the capture side
//! on one thread, one run after the other, each with a `running` flag of its own: off clears the
//! flag, and the side returns once everything it started is gone. Until then another change is
//! refused (409), so two runs never overlap. A box saved as off never starts a run.
//!
//! [`PowerApi`] is `PUT /api/state`: the state is saved beside the saved settings, then applied.

use crate::cambox_video_http::{Request, Response};
use crate::cambox_video_stats::CamboxVideoCounters;
use crate::ndi_send_thread::{join_within, Joined};
use rig_service::{state_from_json, state_json, PowerState};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub const PATH: &str = "/api/state";
/// The state's file, in the directory of the saved settings ([`crate::config_api::DEFAULT_FILE`]).
pub const FILE_NAME: &str = "state.json";
/// How often `idle` runs while off ([`PowerSwitch::follow`]).
pub const IDLE_EVERY: Duration = Duration::from_secs(5);
/// The exit code when a part of the capture side does not end: systemd starts the program anew,
/// and it reads the saved state (77-82 are the watchdogs').
pub const STOP_STUCK_EXIT_CODE: i32 = 83;

#[derive(Debug)]
struct Inner {
    state: PowerState,
    /// The run in progress, also while it stops.
    run: Option<Arc<AtomicBool>>,
    /// Since when that run was told to stop.
    stopping: Option<Instant>,
    /// A run ends to begin anew ([`PowerSwitch::reopen`]); up to the next one's start.
    again: bool,
    closed: bool,
}

impl Inner {
    fn settled(&self) -> bool {
        match (self.state, &self.run) {
            (PowerState::On, Some(run)) => run.load(Ordering::Relaxed),
            (PowerState::Off, None) => true,
            _ => false,
        }
    }

    /// Whether a change can come now. Also while a run ends only to begin anew: an off then just
    /// takes the new beginning away.
    fn takes_change(&self) -> bool {
        self.settled() || self.again
    }

    /// Tell the run in progress to stop; the first time counts.
    fn stop(&mut self) {
        if let Some(run) = &self.run {
            run.store(false, Ordering::Relaxed);
            self.stopping.get_or_insert_with(Instant::now);
        }
    }
}

/// The last change is still being carried out.
#[derive(Debug, PartialEq, Eq)]
pub struct Busy;

/// Why [`PowerSwitch::follow`] came back without an error.
#[derive(Debug, PartialEq, Eq)]
pub enum Ended {
    /// [`PowerSwitch::close`]: the process ends.
    Closed,
    /// The capture side returned although nobody switched it off.
    ByItself,
}

/// The wanted state and the run that follows it.
#[derive(Debug)]
pub struct PowerSwitch {
    inner: Mutex<Inner>,
    changed: Condvar,
}

impl PowerSwitch {
    pub fn new(state: PowerState) -> Self {
        Self {
            inner: Mutex::new(Inner {
                state,
                run: None,
                stopping: None,
                again: false,
                closed: false,
            }),
            changed: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn state(&self) -> PowerState {
        self.lock().state
    }

    /// Whether the last change is carried out: the capture side runs, or is all gone.
    pub fn settled(&self) -> bool {
        self.lock().settled()
    }

    /// Whether [`Self::set`] would take a change now.
    pub fn takes_change(&self) -> bool {
        self.lock().takes_change()
    }

    pub fn closed(&self) -> bool {
        self.lock().closed
    }

    /// Switch to `to`; the state before. Never waits for the capture side.
    pub fn set(&self, to: PowerState) -> Result<PowerState, Busy> {
        let mut i = self.lock();
        if !i.takes_change() {
            return Err(Busy);
        }
        let before = std::mem::replace(&mut i.state, to);
        if to == PowerState::Off {
            i.again = false;
            i.stop();
        }
        self.changed.notify_all();
        Ok(before)
    }

    /// End the run in progress and start the next one, the state stays on. For a run whose device
    /// has to be opened again; nothing happens when it stops already.
    pub fn reopen(&self) {
        let mut i = self.lock();
        if (i.state, i.settled()) == (PowerState::On, true) {
            i.again = true;
            i.stop();
            self.changed.notify_all();
        }
    }

    /// The process ends: stop the run in progress, start no other.
    pub fn close(&self) {
        let mut i = self.lock();
        i.closed = true;
        i.stop();
        self.changed.notify_all();
    }

    /// What is left of `limit` for the stop in progress, counted from the off (all of it for a run
    /// that stops by itself).
    pub fn stop_left(&self, limit: Duration) -> Duration {
        let since = self.lock().stopping;
        since.map_or(limit, |s| limit.saturating_sub(s.elapsed()))
    }

    /// Wait until a stop has taken `limit`, wherever the run hangs (it may not have come to its
    /// joins yet: a device that does not open, a name lookup). `false` = closed, nothing runs.
    pub fn wait_overdue(&self, limit: Duration) -> bool {
        let mut i = self.lock();
        loop {
            i = match i.stopping {
                Some(since) => {
                    let left = limit.saturating_sub(since.elapsed());
                    if left.is_zero() {
                        return true;
                    }
                    self.changed
                        .wait_timeout(i, left)
                        .map_or_else(|e| e.into_inner().0, |(i, _)| i)
                }
                None if i.closed && i.run.is_none() => return false,
                None => self.changed.wait(i).unwrap_or_else(|e| e.into_inner()),
            };
        }
    }

    /// The next run's flag once the state is on, `None` once closed.
    fn next_run(&self, idle: &mut impl FnMut(bool)) -> Option<Arc<AtomicBool>> {
        let mut first = true;
        let mut i = self.lock();
        loop {
            if i.closed {
                return None;
            }
            if i.state == PowerState::On {
                let run = Arc::new(AtomicBool::new(true));
                i.run = Some(run.clone());
                i.again = false;
                return Some(run);
            }
            drop(i);
            idle(std::mem::take(&mut first));
            i = self
                .changed
                .wait_timeout_while(self.lock(), IDLE_EVERY, |i| {
                    i.state == PowerState::Off && !i.closed
                })
                .map_or_else(|e| e.into_inner().0, |(i, _)| i);
        }
    }

    /// Run `side` whenever the state is on, until [`Self::close`]. `side` gets the run's flag and
    /// returns once the flag is cleared and all it started has ended. `idle` runs while off: with
    /// `true` when off begins, then every [`IDLE_EVERY`] with `false`.
    pub fn follow<E>(
        &self,
        mut side: impl FnMut(&Arc<AtomicBool>) -> Result<(), E>,
        mut idle: impl FnMut(bool),
    ) -> Result<Ended, E> {
        while let Some(run) = self.next_run(&mut idle) {
            side(&run)?;
            give_memory_back();
            let mut i = self.lock();
            i.run = None;
            i.stopping = None;
            self.changed.notify_all();
            if i.state == PowerState::On && !i.closed && !i.again {
                return Ok(Ended::ByItself);
            }
        }
        Ok(Ended::Closed)
    }
}

/// Give the kernel what the capture side freed. The allocator keeps it otherwise, a little more
/// with every run (cam4, 22.12.2026: 57 MB after the 2nd off, 303 MB after the 34th).
fn give_memory_back() {
    // SAFETY: takes no pointer; it locks each of the allocator's areas in turn.
    #[cfg(target_env = "gnu")]
    unsafe {
        libc::malloc_trim(0);
    }
}

/// Sleep for `time`, or until `running` is cleared.
pub fn sleep_while(running: &AtomicBool, time: Duration) {
    sleep_as_long_as(|| running.load(Ordering::Relaxed), time);
}

/// Sleep for `time`, or until `wanted` says no.
pub fn sleep_as_long_as(wanted: impl Fn() -> bool, time: Duration) {
    let end = Instant::now() + time;
    while wanted() {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        std::thread::sleep(left.min(Duration::from_millis(100)));
    }
}

/// Join a run's threads, `limit` for all of them; the names of those still running. Each is
/// unparked first: one that waits in `park_timeout` looks at its flag at once.
pub fn join_all(parts: Vec<(&'static str, JoinHandle<()>)>, limit: Duration) -> Vec<&'static str> {
    let end = Instant::now() + limit;
    for (_, part) in &parts {
        part.thread().unpark();
    }
    parts
        .into_iter()
        .filter_map(|(name, part)| {
            match join_within(part, end.saturating_duration_since(Instant::now())) {
                Joined::Done => None,
                Joined::Panicked => {
                    tracing::error!("capture: the {name} thread had panicked (vstack#134)");
                    None
                }
                Joined::StillRunning => Some(name),
            }
        })
        .collect()
}

/// The saved state at `file`: on without one; on, with the reason, when it cannot be read. An off
/// kept in memory only comes with that warning.
pub fn read_state(file: &Path) -> (PowerState, Option<String>) {
    let on = |why: String| (PowerState::On, Some(why));
    match std::fs::read_to_string(file) {
        Ok(text) => match state_from_json(&text) {
            Ok(state) => (state, forgotten(state, file)),
            Err(e) => on(format!("{} refused, running on: {e}", file.display())),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (PowerState::On, None),
        Err(e) => on(format!("{} not read, running on: {e}", file.display())),
    }
}

/// Why an off will not outlive a reboot. An on needs no file.
fn forgotten(state: PowerState, file: &Path) -> Option<String> {
    (state == PowerState::Off)
        .then(|| crate::config_api::lost_at_reboot(file))
        .flatten()
}

/// `PUT /api/state`.
#[derive(Debug)]
pub struct PowerApi {
    switch: Arc<PowerSwitch>,
    file: PathBuf,
    /// What is wrong with the saved state, for the status.
    error: Mutex<Option<String>>,
    /// Held for a whole change.
    change: Mutex<()>,
    /// Told of each on, for the status' start grace.
    counters: Arc<CamboxVideoCounters>,
}

impl PowerApi {
    /// The switch in the state saved at `file` ([`read_state`]).
    pub fn load(file: PathBuf, counters: Arc<CamboxVideoCounters>) -> Self {
        let (state, error) = read_state(&file);
        if let Some(e) = &error {
            tracing::warn!("the camera's on/off: {e} (vstack#134)");
        }
        tracing::info!(
            "the camera is {} ({}) (vstack#134)",
            state.name(),
            file.display()
        );
        Self {
            switch: Arc::new(PowerSwitch::new(state)),
            file,
            error: Mutex::new(error),
            change: Mutex::new(()),
            counters,
        }
    }

    pub fn switch(&self) -> &Arc<PowerSwitch> {
        &self.switch
    }

    /// The state, and what is wrong with the saved one.
    pub fn now(&self) -> (PowerState, Option<String>) {
        let error = self.error.lock().unwrap_or_else(|e| e.into_inner()).clone();
        (self.switch.state(), error)
    }

    /// The answer to a request this API serves, `None` = not its path or method; `status` renders
    /// the status read back after a change.
    pub fn answer(&self, req: &Request, status: impl FnOnce() -> String) -> Option<Response> {
        (req.method == "PUT" && req.path == PATH).then(|| self.put(req, status))
    }

    /// Saved first, so an off survives a restart, then applied. 202: the capture side lets its
    /// devices go within a moment, and another change until then is 409. A state that cannot be
    /// saved is not applied.
    fn put(&self, req: &Request, status: impl FnOnce() -> String) -> Response {
        let refuse = |code, reason, e: &str| {
            tracing::warn!("api: state from {} refused: {e}", req.who);
            Response::error(code, reason, e)
        };
        let busy = || refuse(409, "Conflict", "another change is running; try again");
        let to = match state_from_json(&req.body) {
            Ok(s) => s,
            Err(e) => return refuse(400, "Bad Request", &e),
        };
        let Ok(_one_at_a_time) = self.change.try_lock() else {
            return busy();
        };
        if !self.switch.takes_change() {
            return busy();
        }
        let saved = crate::config_api::save(&self.file, &state_json(to))
            .map_err(|e| format!("state not saved to {}: {e}", self.file.display()));
        *self.error.lock().unwrap_or_else(|e| e.into_inner()) = match &saved {
            Ok(()) => forgotten(to, &self.file),
            Err(e) => Some(e.clone()),
        };
        if let Err(e) = saved {
            return refuse(500, "Internal Server Error", &e);
        }
        if (self.switch.state(), to) == (PowerState::Off, PowerState::On) {
            // before the status below: it would count the grace from the last run's start
            self.counters.note_capture_started();
        }
        let Ok(before) = self.switch.set(to) else {
            return busy();
        };
        // the contract's §5: every change with its caller, before and after
        tracing::info!(
            "api: state set by {}, saved to {}: {} -> {}",
            req.who,
            self.file.display(),
            before.name(),
            to.name()
        );
        Response::json(202, "Accepted", status())
    }
}
