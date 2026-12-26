//! vstack#126 -- `GET`/`PUT /api/config` and `GET /api/schema` on the `:8896` server: the config is
//! saved, then applied to the running JPEG XS link ([`crate::jxs_switch`]).
//!
//! The file lies on the one partition a camera keeps across a reboot (its root is read-only).
//! Without a file the box runs on its environment, the systemd drop-in camera-box writes.

use crate::cambox_video_http::{Request, Response};
use crate::cambox_video_stats::CamboxVideoCounters;
use crate::camera_config::JxsTarget;
use crate::camera_config::{schema, CameraConfig};
use crate::jxs_switch::{JxsFeed, JxsSwitch};
use crate::ndi_library_choice::NdiLibraryChoice;
use crate::ndi_output::{Change, NdiOutput};
use crate::preview_tap::PreviewSwitch;
use crate::start_mark::{End, StartMark};
use av_ndi::library::NdiLibrary;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

pub const PATH: &str = "/api/config";
pub const SCHEMA_PATH: &str = "/api/schema";
/// Where the config is saved, unless [`FILE_ENV`] names another file.
pub const DEFAULT_FILE: &str = "/var/lib/private/vcapture/config.json";
pub const FILE_ENV: &str = "CAMERA_BOX_SETTINGS_FILE";

/// The config a box runs on and where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Running {
    pub config: CameraConfig,
    /// Saved over the API; `false` = the box's own environment.
    pub saved: bool,
    /// Why the saved file or the environment's target was refused, what of the file was left out, or
    /// why the saved config will not outlive a reboot.
    pub error: Option<String>,
}

impl Running {
    /// The saved config at `file`, else the box's own (`from_box`). A file that is refused or
    /// cannot be read leaves the box on its own values, the reason beside them.
    pub fn load(file: &Path, from_box: (CameraConfig, Option<String>)) -> Self {
        let (config, refused) = from_box;
        // both reasons: with a broken file and a broken drop-in, mending one is not enough
        let own = |file_error: Option<String>| Self {
            config: config.clone(),
            saved: false,
            error: match (file_error, &refused) {
                (Some(f), Some(r)) => Some(format!("{f}; {r}")),
                (f, r) => f.or_else(|| r.clone()),
            },
        };
        match std::fs::read_to_string(file) {
            Ok(text) => match CameraConfig::from_file(&text) {
                Ok((config, left_out)) => {
                    let version = env!("CARGO_PKG_VERSION");
                    let wrong = rig_service::used_without("vcapture", version, &left_out)
                        .map(|w| format!("{}: {w}", file.display()));
                    let error: Vec<_> = wrong.into_iter().chain(lost_at_reboot(file)).collect();
                    Self {
                        config,
                        saved: true,
                        error: (!error.is_empty()).then(|| error.join("; ")),
                    }
                }
                Err(e) => own(Some(format!("{}: {e}", file.display()))),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => own(None),
            Err(e) => own(Some(format!("{}: {e}", file.display()))),
        }
    }

    /// The status' word for where the config came from.
    pub fn source(&self) -> &'static str {
        if self.saved {
            "saved"
        } else {
            "drop-in"
        }
    }
}

/// Write `text` to `file`: a temp file beside it, flushed, renamed over it, its directory flushed,
/// so a power cut leaves the old config or the new one.
pub fn save(file: &Path, text: &str) -> std::io::Result<()> {
    let dir = file.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = file.with_extension("tmp");
    let written = std::fs::File::create(&tmp)
        .and_then(|mut f| {
            f.write_all(text.as_bytes())?;
            f.sync_all()
        })
        .and_then(|()| std::fs::rename(&tmp, file));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    // the config is already replaced: a directory that cannot be flushed is no failed save
    if let Err(e) = std::fs::File::open(dir).and_then(|d| d.sync_all()) {
        tracing::warn!(
            "api: {} saved, its directory not flushed: {e}",
            file.display()
        );
    }
    Ok(())
}

/// A camera without its persistent partition keeps the services' state in memory (camera-box's
/// `cambox-state.service`): the reason to warn, `None` = `file` lies on a disk.
pub fn lost_at_reboot(file: &Path) -> Option<String> {
    let path = std::ffi::CString::new(file.as_os_str().as_encoded_bytes()).ok()?;
    // SAFETY: a zeroed statfs is a valid one, and both pointers live through the call
    let (ok, fs) = unsafe {
        let mut fs: libc::statfs = std::mem::zeroed();
        (libc::statfs(path.as_ptr(), &mut fs) == 0, fs)
    };
    (ok && fs.f_type == libc::TMPFS_MAGIC).then(|| {
        format!(
            "{} is kept in memory only, the next reboot forgets it",
            file.display()
        )
    })
}

pub struct ConfigApi {
    running: Mutex<Running>,
    file: PathBuf,
    /// The running link's switch, `None` while the camera is off (vstack#134).
    switch: Mutex<Option<JxsSwitch>>,
    counters: Arc<CamboxVideoCounters>,
    ndi_output: AtomicBool,
    /// Whether the camera's NDI can be sent with nstack, and why not (vstack#154).
    ndi_library: NdiLibraryChoice,
    /// Its own, so that a receiver that fails says nothing about the sender.
    monitor_library: Arc<NdiLibraryChoice>,
    /// What the operator's monitor shows (vstack#179).
    preview: Arc<PreviewSwitch>,
}

impl ConfigApi {
    pub fn new(
        running: Running,
        file: PathBuf,
        switch: Option<JxsSwitch>,
        counters: Arc<CamboxVideoCounters>,
    ) -> Self {
        let nstack = |end, mark| {
            let mark = StartMark::new(end, file.with_file_name(mark));
            NdiLibraryChoice::only_nstack(Arc::new(mark))
        };
        Self {
            ndi_output: AtomicBool::new(running.config.ndi.output),
            ndi_library: nstack(End::Sender, "ndi-library-starts"),
            monitor_library: Arc::new(nstack(End::Monitor, "ndi-monitor-library-starts")),
            running: Mutex::new(running),
            file,
            switch: Mutex::new(switch),
            counters,
            preview: PreviewSwitch::new(),
        }
    }

    /// The config's picture after a start is the start picture of `preview`, now and after each PUT.
    pub fn with_preview(mut self, preview: Arc<PreviewSwitch>) -> Self {
        preview.set_start(self.running().config.monitor.start);
        self.preview = preview;
        self
    }

    fn lock(&self) -> MutexGuard<'_, Running> {
        self.running.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn running(&self) -> Running {
        self.lock().clone()
    }

    /// Whether the config wants the camera's NDI output (vstack#173), followed by the thread that sends
    /// it. Never waits.
    pub fn ndi_output(&self) -> bool {
        self.ndi_output.load(Ordering::Relaxed)
    }

    /// Between two frames, by that thread: the output goes on or off as the config wants it. The receivers
    /// lose the source or find it again. The capture and JPEG XS go on beside the `ndi-send` thread; the
    /// burn thread of a test has them wait for as long as a sender takes to open or to end. The sender,
    /// while there is one; [`Self::ndi_library`] tells the log why there is none.
    pub fn follow_ndi_output<'a, S, E>(
        &self,
        output: &'a mut NdiOutput<S>,
        open: impl FnOnce() -> Result<S, E>,
    ) -> Option<&'a mut S> {
        match output.follow(self.ndi_output(), std::time::Instant::now(), open) {
            Some(Change::On) => tracing::info!("NDI output: on (vstack#173)"),
            Some(Change::Off) => {
                self.ndi_library.stopped();
                tracing::info!("NDI output: off, the source is gone from the network (vstack#173)");
            }
            Some(Change::Failed(_)) | None => {}
        }
        output.sender()
    }

    /// What NDI sent in a window that the burn thread did not count: nothing without a sender, `None` =
    /// all that was emitted.
    pub fn ndi_sent_uncounted(&self) -> Option<u64> {
        self.ndi_library.now().0.is_none().then_some(0)
    }

    /// Opens the library for the thread that sends the camera's NDI.
    pub fn ndi_library(&self) -> &NdiLibraryChoice {
        &self.ndi_library
    }

    /// The same for the threads that receive for the operator's monitor.
    pub fn monitor_library(&self) -> &Arc<NdiLibraryChoice> {
        &self.monitor_library
    }

    fn switch(&self) -> MutexGuard<'_, Option<JxsSwitch>> {
        self.switch.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The capture side starts: `start` the link of the config the API holds and follow its
    /// changes from now on. A config set while the link started (a name lookup) is applied too.
    pub fn attach(
        &self,
        start: impl FnOnce(&JxsTarget) -> std::io::Result<(JxsSwitch, JxsFeed)>,
    ) -> std::io::Result<JxsFeed> {
        let first = self.running().config.jxs;
        let (switch, feed) = start(&first)?;
        let running = self.lock();
        if !running.config.jxs.same_link(&first) {
            switch.change(&running.config.jxs, || {
                self.counters.note_jxs_link_changed()
            });
        }
        *self.switch() = Some(switch);
        Ok(feed)
    }

    /// The capture side ended and its [`JxsFeed`] with it: a config is only saved until the next
    /// [`Self::attach`]. The thread that ends once the link is all gone.
    pub fn detach(&self) -> Option<std::thread::JoinHandle<()>> {
        self.ndi_library.stopped();
        self.monitor_library.stopped();
        let switch = self.switch().take();
        switch.map(JxsSwitch::close)
    }

    /// Somebody switched the camera off: its next on also tries a library that ended the program. Not a
    /// run that ends for another reason ([`Self::detach`]): each such trial may cost the picture.
    pub fn switched_off(&self) {
        self.ndi_library.want(NdiLibrary::Nstack);
        self.monitor_library.want(NdiLibrary::Nstack);
    }

    /// The answer to a request this API serves, `None` = not its path or method.
    pub fn answer(&self, req: &Request) -> Option<Response> {
        match (req.method.as_str(), req.path.as_str()) {
            ("GET" | "HEAD", PATH) => Some(config_answer(&self.lock().config)),
            ("GET" | "HEAD", SCHEMA_PATH) => Some(Response::json(200, "OK", schema().to_string())),
            ("PUT", PATH) => Some(self.put(req)),
            _ => None,
        }
    }

    /// Replace the whole config: checked, saved, then applied. A refused or unsaved one changes
    /// nothing. A write that names another revision (`If-Match`) is 412.
    fn put(&self, req: &Request) -> Response {
        let refuse = |status, reason, e: String| {
            tracing::warn!("api: config from {} refused: {e}", req.who);
            Response::error(status, reason, &e)
        };
        let new = match CameraConfig::from_json(&req.body) {
            Ok(c) => c,
            Err(e) => return refuse(400, "Bad Request", e),
        };
        let mut running = self.lock();
        let now = running.config.etag();
        if let Some(want) = &req.if_match {
            if !rig_service::if_match_allows(want, &now) {
                return refuse(
                    412,
                    "Precondition Failed",
                    format!("config changed since it was read (If-Match {want}, now {now})"),
                );
            }
        }
        if let Err(e) = save(&self.file, &new.to_file()) {
            return refuse(
                500,
                "Internal Server Error",
                format!("config not saved to {}: {e}", self.file.display()),
            );
        }
        let relink = !running.config.jxs.same_link(&new.jxs);
        let switch = self.switch();
        // the contract's §5: every change with its caller, before and after
        tracing::info!(
            "api: config set by {}, saved to {}, {}: before {:?} {:?} {:?} after {:?} {:?} {:?}",
            req.who,
            self.file.display(),
            match (switch.is_some(), relink) {
                (false, _) => "applied when the camera is switched on",
                (true, true) => "the JPEG XS link restarts",
                (true, false) => "the JPEG XS link runs on",
            },
            running.config.jxs,
            running.config.ndi,
            running.config.monitor,
            new.jxs,
            new.ndi,
            new.monitor
        );
        if !new.ndi.output {
            // on again, it also tries a library that ended the program
            self.ndi_library.want(NdiLibrary::Nstack);
        }
        self.ndi_output.store(new.ndi.output, Ordering::Relaxed);
        self.preview.set_start(new.monitor.start);
        if let Some(switch) = switch.as_ref().filter(|_| relink) {
            switch.change(&new.jxs, || self.counters.note_jxs_link_changed());
        }
        *running = Running {
            config: new,
            saved: true,
            error: lost_at_reboot(&self.file),
        };
        config_answer(&running.config)
    }
}

fn config_answer(c: &CameraConfig) -> Response {
    Response {
        etag: Some(c.etag()),
        ..Response::json(200, "OK", c.to_json())
    }
}
