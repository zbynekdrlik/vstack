//! The screens of the process (vstack#67): one per HDMI output in the config, each a whole
//! vdisplay (its own picture, sound and counters), and one NDI receiver per distinct source,
//! stream and library, shared by every screen that shows it. `Screens::apply` brings the running ones to a
//! config: screens start, stop or take their new settings, receivers start and stop, and each
//! receiver's screens are set live (the others play on). Which threads run is a [`Launch`]: the
//! service's starts the real ones, the tests count them.

use crate::api::measured_ms;
use crate::config::{
    Config, HealthWindow, Rates, ReceiverStatus, ScreenConfig, ScreenStatus, VideoBandwidth,
    VideoLibrary, VideoSettings,
};
use crate::counters::Counters;
use crate::libraries::{chosen_anew, Libraries};
use crate::pipeline::{Shared, Sink, Sinks};
use crate::present::Mailbox;
use crate::wall::{Seat, Wall};
use av_ndi::library::NdiLibrary;
use av_ndi::library_choice::NdiLibraryChoice;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::sync::watch;
use vdisplay_config::rig::PowerState;

/// One running screen.
pub struct Screen {
    pub key: String,
    pub config: watch::Sender<ScreenConfig>,
    /// What its receiver feeds: config, delay line, mailbox, sound queue, counters.
    pub sink: Arc<Sink>,
    pub rates: Arc<Mutex<Rates>>,
    pub window: Arc<Mutex<Option<HealthWindow>>>,
    /// Cleared when the screen stops: its threads end, its output's lease goes.
    pub running: Arc<AtomicBool>,
}

/// The box's wall: every screen has its seat, its config says whether it takes it.
static WALL: std::sync::LazyLock<Arc<Wall>> = std::sync::LazyLock::new(Arc::default);

impl Screen {
    pub fn new(key: &str, cfg: ScreenConfig) -> Arc<Self> {
        let (tx, rx) = watch::channel(cfg);
        let seat = Seat {
            wall: WALL.clone(),
            key: key.into(),
            config: rx.clone(),
        };
        Arc::new(Self {
            key: key.to_string(),
            config: tx,
            sink: Arc::new(Sink {
                key: key.to_string(),
                owner: Default::default(),
                config: rx,
                shared: Arc::new(Shared::seated(seat)),
                arrivals: Arc::new(Mailbox::default()),
                queue: Arc::default(),
                counters: Arc::new(Counters::default()),
            }),
            rates: Arc::default(),
            window: Arc::default(),
            running: Arc::new(AtomicBool::new(true)),
        })
    }

    pub fn counters(&self) -> &Counters {
        &self.sink.counters
    }

    /// Its state as the status shows it (health not yet judged).
    pub fn status(&self) -> ScreenStatus {
        let c = self.counters();
        // one read: connected and the source's name always agree
        let source = c.source();
        let receive = c.receive();
        // one reading: the rates and the window are of the same tick (run_rates' lock order)
        let (rates, window) = {
            let r = self.rates.lock().unwrap_or_else(|e| e.into_inner());
            let w = self.window.lock().unwrap_or_else(|e| e.into_inner());
            (*r, *w)
        };
        ScreenStatus {
            health: Default::default(),
            problems: vec![],
            enabled: true,
            output: c.output(),
            ndi_connected: source.is_some(),
            ndi_source_name: source,
            ndi_color: receive.map(|r| r.0.to_string()),
            ndi_frame: c.ndi_frame(),
            ndi_bandwidth: receive.map(|r| r.1),
            output_format: c.output_format().map(str::to_string),
            totals: c.totals(),
            rates,
            av_offset_ms: c.av_offset_us.load(Ordering::Relaxed) as f64 / 1000.0,
            sound_delay_ms: measured_ms(&c.sound_delay_us),
            sound_rate_ppm: c.sound_rate_mppm.load(Ordering::Relaxed) as f64 / 1000.0,
            picture_delay_ms: measured_ms(&c.picture_delay_us),
            picture_hold_ms: c.picture_hold_us.load(Ordering::Relaxed) as f64 / 1000.0,
            limiter_reduction_db: c.limiter_reduction_mdb.load(Ordering::Relaxed) as f64 / 1000.0,
            wall_problem: self.sink.shared.wall().and_then(|(seat, _)| seat.problem()),
            returning: c.returning(Instant::now()),
            window,
        }
    }
}

/// What a receiver takes: the source (`None` = the fleet default) and the stream, and with which
/// library.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Feed {
    pub source: Option<String>,
    pub bandwidth: VideoBandwidth,
    pub library: VideoLibrary,
}

impl Feed {
    pub fn of(c: &ScreenConfig) -> Self {
        Self {
            source: c.video.ndi_source.clone(),
            bandwidth: c.video.bandwidth,
            library: c.video.library,
        }
    }

    pub fn video(&self) -> VideoSettings {
        VideoSettings {
            ndi_source: self.source.clone(),
            bandwidth: self.bandwidth,
            library: self.library,
            // the wall and the way back are the screen's own matter
            wall_reserve_ms: None,
            return_wait_s: None,
        }
    }
}

/// The receivers a config needs: each distinct source, stream and library of its enabled screens,
/// with the screens it feeds (in key order).
pub fn feeds(cfg: &Config) -> BTreeMap<Feed, Vec<String>> {
    let mut out: BTreeMap<Feed, Vec<String>> = BTreeMap::new();
    for (k, s) in cfg.enabled() {
        out.entry(Feed::of(s)).or_default().push(k.clone());
    }
    out
}

/// What [`Screens::apply`] does to the running screens.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// Enabled in the config, not running.
    pub start: Vec<String>,
    /// Running, but gone from the config or disabled.
    pub stop: Vec<String>,
    /// Running with other settings than the config's.
    pub update: Vec<String>,
}

/// The plan from the `running` screens (by key, their settings) to `want`'s enabled ones.
pub fn plan(running: &BTreeMap<String, ScreenConfig>, want: &Config) -> Plan {
    let enabled: BTreeMap<&String, &ScreenConfig> = want.enabled().collect();
    let mut p = Plan::default();
    for (k, c) in running {
        match enabled.get(k) {
            None => p.stop.push(k.clone()),
            Some(w) if *w != c => p.update.push(k.clone()),
            Some(_) => {}
        }
    }
    for k in enabled.keys() {
        if !running.contains_key(*k) {
            p.start.push((*k).clone());
        }
    }
    p
}

/// One running receiver.
pub struct Feeder {
    /// Its own number: the screens it fed are cleared only by it ([`crate::pipeline::leave`]).
    pub id: u64,
    pub feed: Feed,
    pub sinks: Arc<Sinks>,
    /// The source connected now.
    pub connected: Arc<Mutex<Option<String>>>,
    pub running: Arc<AtomicBool>,
    /// The keys of the screens it feeds.
    pub screens: Mutex<Vec<String>>,
    /// What it receives with, and why not with what its screens want.
    pub library: Arc<NdiLibraryChoice>,
}

static FEEDER_IDS: AtomicU64 = AtomicU64::new(1);

impl Feeder {
    fn new(feed: Feed, libraries: &Libraries) -> Arc<Self> {
        Arc::new(Self {
            id: FEEDER_IDS.fetch_add(1, Ordering::Relaxed),
            library: Arc::new(libraries.receiver(feed.library)),
            feed,
            sinks: Arc::default(),
            connected: Arc::default(),
            running: Arc::new(AtomicBool::new(true)),
            screens: Mutex::default(),
        })
    }
}

/// What runs a screen's and a receiver's threads.
pub trait Launch: Send + Sync {
    fn screen(&self, s: &Arc<Screen>);
    fn feed(&self, f: &Arc<Feeder>);
}

#[derive(Default)]
struct State {
    screens: BTreeMap<String, (ScreenConfig, Arc<Screen>)>,
    feeders: BTreeMap<Feed, Arc<Feeder>>,
    /// The service's own on/off (vstack#75): off runs no screen and no receiver.
    power: PowerState,
    /// The last config applied (`None` before the first): what turning on brings back.
    last: Option<Config>,
}

/// What runs under `power`: the config itself, or with every screen dark when off (vstack#75:
/// off holds no output, no sound device, no receiver).
pub fn effective(cfg: &Config, power: PowerState) -> Config {
    let mut out = cfg.clone();
    if power == PowerState::Off {
        for s in out.screens.values_mut() {
            s.enabled = false;
        }
    }
    out
}

/// The process's screens and receivers.
#[derive(Clone)]
pub struct Screens {
    state: Arc<Mutex<State>>,
    launch: Arc<dyn Launch>,
    libraries: Libraries,
}

impl Screens {
    pub fn new(launch: Arc<dyn Launch>, libraries: Libraries) -> Self {
        Self {
            state: Arc::default(),
            launch,
            libraries,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Bring the running screens and receivers to `cfg` (all dark while off).
    pub fn apply(&self, cfg: &Config) {
        self.apply_latest(|| cfg.clone());
    }

    /// Apply the config `read` gives, read under the screens' lock (vstack#75 review): the API's
    /// state change and `follow` both read the watch here, so the later of the two applies the
    /// newer config and an older one read before can never overwrite it.
    pub fn apply_latest(&self, read: impl FnOnce() -> Config) {
        let mut st = self.lock();
        let cfg = read();
        let run = effective(&cfg, st.power);
        if st.last.as_ref().is_some_and(|old| chosen_anew(old, &cfg)) {
            self.libraries.try_again();
            let with = |f: &&Arc<Feeder>| f.feed.library == VideoLibrary::Nstack;
            for f in st.feeders.values().filter(with) {
                f.library.want(NdiLibrary::Nstack);
            }
        }
        st.last = Some(cfg);
        self.reconcile(&mut st, &run);
    }

    /// Turn the service's function on or off (vstack#75): the last config is brought back, or
    /// every screen and receiver stops. Before any config was applied it is only remembered.
    pub fn set_power(&self, power: PowerState) {
        let mut st = self.lock();
        st.power = power;
        if power == PowerState::Off {
            self.libraries.stopped();
        }
        if let Some(cfg) = st.last.clone() {
            let run = effective(&cfg, power);
            self.reconcile(&mut st, &run);
        }
    }

    /// The service's own on/off now.
    pub fn power(&self) -> PowerState {
        self.lock().power
    }

    fn reconcile(&self, st: &mut State, cfg: &Config) {
        let running: BTreeMap<String, ScreenConfig> = st
            .screens
            .iter()
            .map(|(k, (c, _))| (k.clone(), c.clone()))
            .collect();
        let p = plan(&running, cfg);
        for k in &p.stop {
            if let Some((_, s)) = st.screens.remove(k) {
                s.running.store(false, Ordering::Relaxed);
                tracing::info!("screens: {k} stopped");
            }
        }
        for k in &p.update {
            let c = cfg.screens[k].clone();
            if let Some((old, s)) = st.screens.get_mut(k) {
                s.config.send_replace(c.clone());
                *old = c;
                tracing::info!("screens: {k} takes its new settings");
            }
        }
        for k in &p.start {
            let c = cfg.screens[k].clone();
            let s = Screen::new(k, c.clone());
            self.launch.screen(&s);
            st.screens.insert(k.clone(), (c, s));
            tracing::info!("screens: {k} started");
        }
        let want = feeds(cfg);
        let gone: Vec<Feed> = st
            .feeders
            .keys()
            .filter(|f| !want.contains_key(*f))
            .cloned()
            .collect();
        for f in gone {
            if let Some(fd) = st.feeders.remove(&f) {
                fd.sinks.set(vec![]);
                fd.screens.lock().unwrap_or_else(|e| e.into_inner()).clear();
                fd.running.store(false, Ordering::Relaxed);
                tracing::info!("screens: the receiver of {} stopped", name(&f));
            }
        }
        for (f, keys) in want {
            let fd = match st.feeders.get(&f) {
                Some(fd) => fd.clone(),
                None => {
                    let fd = Feeder::new(f.clone(), &self.libraries);
                    st.feeders.insert(f.clone(), fd.clone());
                    self.launch.feed(&fd);
                    tracing::info!("screens: a receiver of {} started", name(&f));
                    fd
                }
            };
            let sinks: Vec<Arc<Sink>> = keys
                .iter()
                .filter_map(|k| st.screens.get(k).map(|(_, s)| s.sink.clone()))
                .collect();
            // the supervisor alone knows which receiver feeds which screen (vstack#67 review):
            // a screen moved away and back before its receiver looked stays that one's
            for s in &sinks {
                crate::pipeline::assign(s, fd.id);
            }
            let mut held = fd.screens.lock().unwrap_or_else(|e| e.into_inner());
            if *held != keys {
                tracing::info!("screens: {} feeds {}", name(&f), keys.join(", "));
                fd.sinks.set(sinks);
                *held = keys;
            }
        }
    }

    /// The running screen `key`.
    pub fn screen(&self, key: &str) -> Option<Arc<Screen>> {
        self.lock().screens.get(key).map(|(_, s)| s.clone())
    }

    /// The running screens, in key order.
    pub fn running(&self) -> Vec<Arc<Screen>> {
        self.lock()
            .screens
            .values()
            .map(|(_, s)| s.clone())
            .collect()
    }

    /// The receivers, in source order.
    pub fn receivers(&self) -> Vec<ReceiverStatus> {
        self.lock()
            .feeders
            .values()
            .map(|f| ReceiverStatus {
                source: f.feed.source.clone(),
                bandwidth: f.feed.bandwidth,
                library: f.feed.library,
                library_problem: f.library.problem(),
                connected: f
                    .connected
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone(),
                screens: f.screens.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            })
            .collect()
    }

    /// Stop every screen and receiver (the process is stopping).
    pub fn stop_all(&self) {
        let st = self.lock();
        for (_, s) in st.screens.values() {
            s.running.store(false, Ordering::Relaxed);
        }
        for f in st.feeders.values() {
            f.running.store(false, Ordering::Relaxed);
        }
    }

    /// Apply every config `rx` sees, until its sender is gone.
    pub async fn follow(self, mut rx: watch::Receiver<Config>) {
        while rx.changed().await.is_ok() {
            self.apply_latest(|| rx.borrow_and_update().clone());
        }
    }
}

/// A receiver's source as the log names it.
fn name(f: &Feed) -> String {
    format!(
        "{} ({} stream, {})",
        f.source.as_deref().unwrap_or("the fleet default"),
        f.bandwidth.name(),
        f.library.name()
    )
}

/// The service's threads: a screen's picture and sound and its rates, a receiver's input. A
/// thread that panics ends the process, so systemd restarts the unit (Restart=always) instead
/// of a live service showing and playing nothing.
pub struct Threads;

fn spawn(name: &str, span: tracing::Span, f: impl FnOnce() + Send + 'static) {
    let label = name.to_string();
    let started = std::thread::Builder::new()
        .name(name.to_string())
        .spawn(move || {
            let _entered = span.enter();
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_err() {
                tracing::error!("vdisplay: the {label} thread panicked; exiting for a restart");
                // not the fault of a library that starts elsewhere now; this thread's mark stays
                av_ndi::start_mark::take_back();
                std::process::exit(70);
            }
        });
    if let Err(e) = started {
        tracing::error!("vdisplay: starting the {name} thread: {e}; exiting for a restart");
        av_ndi::start_mark::take_back();
        std::process::exit(71);
    }
}

impl Launch for Threads {
    fn screen(&self, s: &Arc<Screen>) {
        let span = tracing::info_span!("screen", key = %s.key);
        let (key, sink, running) = (s.key.clone(), s.sink.clone(), s.running.clone());
        spawn("vdisplay-video", span.clone(), move || {
            crate::pipeline::run_video(
                key,
                sink.config.clone(),
                sink.shared.clone(),
                sink.arrivals.clone(),
                sink.counters.clone(),
                running,
            )
        });
        let (sink, running) = (s.sink.clone(), s.running.clone());
        spawn("vdisplay-audio", span.clone(), move || {
            crate::audio::run_output(
                sink.config.clone(),
                sink.queue.clone(),
                sink.counters.clone(),
                running,
            )
        });
        tokio::spawn(tracing::Instrument::instrument(
            crate::api::run_rates(
                s.sink.counters.clone(),
                s.rates.clone(),
                s.window.clone(),
                s.running.clone(),
            ),
            span,
        ));
    }

    fn feed(&self, f: &Arc<Feeder>) {
        let span = tracing::info_span!("feed", source = %name(&f.feed));
        let (id, video, library, sinks, connected, running) = (
            f.id,
            f.feed.video(),
            f.library.clone(),
            f.sinks.clone(),
            f.connected.clone(),
            f.running.clone(),
        );
        spawn("vdisplay-input", span, move || {
            crate::pipeline::run_feed(id, video, &library, sinks, connected, running)
        });
    }
}

#[cfg(test)]
#[path = "screens_tests.rs"]
mod tests;
