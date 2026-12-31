//! Chromium without a window, through CEF, that draws and plays web pages (vstack#198). `web-source` has
//! the rules, this crate does what they say. It comes from vswitcher's `vs-pages` and is made for
//! vswitcher and streamer.
//!
//! It needs a process of its own, so that a page that hangs or crashes touches nothing else, and there
//! the first thread:
//!
//! ```no_run
//! use std::process::ExitCode;
//! use web_chromium::{Setup, Wishes};
//! # struct Shown;
//! # impl web_source::Wall for Shown {
//! #     fn show(&mut self, _: &str, _: &str, _: &web_source::Shot, _: i64) -> anyhow::Result<()> { Ok(()) }
//! #     fn keep_only(&mut self, _: &dyn Fn(&str) -> bool) {}
//! # }
//!
//! fn main() -> ExitCode {
//!     // Chromium starts this program again for its other processes.
//!     if let Some(code) = web_chromium::helper() {
//!         return code;
//!     }
//!     let setup = Setup {
//!         store: "/var/cache/pages".into(),
//!         files: None,
//!         on_processor: true,
//!         size: web_source::Size { width: 1920, height: 1080 },
//!     };
//!     let wishes = Wishes::default();
//!     let page = web_source::Wanted { address: "http://pages/pre".into(), zoom: 100, reloads: 0 };
//!     // At any time, also from another thread.
//!     wishes.set([("pre".into(), page)].into());
//!     let ear = |name: &str, at_ns: i64, frames: &[[f32; 2]]| {};
//!     let Err(why) = web_chromium::run(&setup, &wishes, Shown, Some(Box::new(ear)));
//!     eprintln!("{why:#}");
//!     // Without a word to the libraries: what they still do ends with the process.
//!     std::process::exit(1)
//! }
//! ```
//!
//! [`run`] never comes back but with an error that only a new start can help against, so systemd has to
//! start the program again. It tells systemd that it is ready and that it is alive (`Type=notify`,
//! `WatchdogSec=`).
//!
//! **The session bus is out of reach** in this process (vstack#218), also for the application and for every
//! program that it starts. Over that bus Chromium asks systemd for a scope of its own and takes the program
//! there, out of its service, with its log and its limits. At each start Chromium writes some 20 lines with
//! `ERROR:dbus/`, `Failed to connect to the bus` and `Failed to call method: org.freedesktop.DBus.NameHasOwner`,
//! which mean nothing.
//!
//! **Building** downloads Chromium into `CEF_PATH`, when that is set, else into the build folder. Its
//! files have to lie beside the program, which finds them with `cargo::rustc-link-arg-bins=-Wl,-rpath,$ORIGIN`
//! in its own `build.rs`: `libcef.so` (stripped, else five times as large), `icudtl.dat`,
//! `v8_context_snapshot.bin`, all `.pak`, `locales/en-US.pak`, and `libvk_swiftshader.so`,
//! `libvulkan.so.1` and `vk_swiftshader_icd.json` for a computer without a card.
//!
//! **This Chromium plays no H.264 and no AAC**, so no `mp4`: it comes without the codecs that need a
//! licence. `webm`, Opus, Vorbis and `mp3` play.
//!
//! Everything here runs on Chromium's main thread, but for the clock, the sound, the look for the servers of
//! the pages and the wait for the end.

#![cfg(target_os = "linux")]
#![deny(clippy::undocumented_unsafe_blocks)]

mod handlers;

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, ensure, Context};
use cef::args::Args;
use cef::*;
use rig_core::slots::{Grid, Ticks};
use rustix::time::{clock_gettime, ClockId};
use sd_notify::NotifyState;
use signal_hook::consts::{SIGINT, SIGTERM};
use signal_hook::iterator::Signals;
use signal_hook::low_level::emulate_default_handler;
use tracing::{info, warn};
use web_source::{server, Order, Pages, Shot, Stuck, Tab, Trial, Wall, Wanted};

/// Pictures per second.
const RATE: NonZeroU32 = NonZeroU32::new(30).unwrap();
/// Every so many slots a tab has to answer something. Chromium says it when it does not.
const ASK: u64 = 60;
/// When no picture of a page can be passed on for so long, a new start is the only thing left.
const STUCK: Duration = Duration::from_secs(3);

/// Chromium gives its pictures on NVIDIA's card only in this way (Chromium 158, driver 595, measured on
/// strih-snv on 22.12.2026).
const ON_CARD: &[&str] = &[
    "ozone-platform=x11",
    "use-angle=vulkan",
    "enable-features=VulkanFromANGLE,DefaultANGLEVulkan",
];
const ON_PROCESSOR: &[&str] = &["ozone-platform=headless", "disable-gpu"];
const ALWAYS: &[&str] = &[
    // Nobody scrolls a picture that is on air.
    "hide-scrollbars",
    // Nobody can click a video to start it.
    "autoplay-policy=no-user-gesture-required",
    // It does not ask a keyring that nobody unlocks.
    "password-store=basic",
    // Its own talks with Google.
    "disable-background-networking",
    "disable-component-update",
    // Vulkan is used through ANGLE. The keys for playing and stopping belong to the desktop.
    "disable-features=Vulkan,HardwareMediaKeyHandling",
];

/// When nobody listens. Else Chromium gives the sound to us and plays nothing itself.
const SILENT: &[&str] = &["mute-audio"];

pub struct Setup {
    /// The directory for what the pages store.
    pub store: PathBuf,
    /// The directory with the files of Chromium. Without it, it is the one of the program.
    pub files: Option<PathBuf>,
    /// Chromium draws on the processor. Otherwise it does so only after a start in which the card failed.
    /// On the card it needs an X server too (`DISPLAY`).
    pub on_processor: bool,
    pub size: web_source::Size,
}

/// Which pages the application wants, by their names. All clones are the same.
#[derive(Clone, Default)]
pub struct Wishes(Arc<Mutex<Option<BTreeMap<String, Wanted>>>>);

impl Wishes {
    /// All pages that are wanted from now on. One that is not here is closed.
    pub fn set(&self, pages: BTreeMap<String, Wanted>) {
        *held(&self.0) = Some(pages);
    }
}

/// Hears a page: its name, when the first of the samples belongs to be heard, and the samples of the left
/// and the right side, 48 000 a second, 10 ms at once.
///
/// - The time is on the clock of the slots, as `grid_ns` of a picture. The sound is there some 20 ms after
///   its time. What a page draws together with a sound has the same time within one picture (33 ms).
/// - Both clocks are read for each call, so the times are 10 ms apart but for some 50 µs. Put the samples one
///   after another, and use the time to begin and to notice that something is missing.
/// - A page is heard as long as it is shown, also while it is silent. When its tab changes (it is loaded
///   again, or another address is wanted), the sound of the new one follows with a hole or a step in time.
///   One that is not shown yet is not heard. A last call can come just after [`Wall::keep_only`].
/// - A page that may run no script (`Content-Security-Policy: sandbox`) is not heard while it is silent, and
///   what it plays after that lacks its beginning.
/// - It comes on a thread for sound of Chromium, which has to go on: only take the samples there.
pub type Ear = Box<dyn FnMut(&str, i64, &[[f32; 2]]) + Send>;

/// What the handlers of all tabs and the clock share. No lock is held while Chromium is called: it may call
/// back at once.
struct Shared {
    pages: Mutex<Pages>,
    browsers: Mutex<BTreeMap<Tab, Browser>>,
    wall: Mutex<Box<dyn Wall>>,
    ear: Option<Mutex<Ear>>,
    stuck: Mutex<Stuck>,
    wishes: Wishes,
    /// Why the program has to end.
    trouble: Mutex<Option<anyhow::Error>>,
    /// The last slot was not served yet.
    busy: AtomicBool,
    slots: AtomicU64,
    grid: Grid,
    size: web_source::Size,
    /// `None` when Chromium draws on the processor.
    card: Option<Trial>,
}

/// Chromium starts this program again for its other processes. In one of them this does its work and gives how
/// it ended. It has to be called before anything else, while the process has one thread: it changes the
/// environment.
pub fn helper() -> Option<ExitCode> {
    // No kind of address that the library of the bus knows, so that nothing is asked for on it. Without an
    // address it would look for the bus in its usual place.
    std::env::set_var("DBUS_SESSION_BUS_ADDRESS", "disabled:");
    // The version of the interface has to be said first.
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);
    let args = Args::new();
    let mut app = handlers::Switches::new(Vec::new());
    let code = execute_process(
        Some(args.as_main_args()),
        Some(&mut app),
        std::ptr::null_mut(),
    );
    (code >= 0).then(|| ExitCode::from(code as u8))
}

/// Draws the pages that are wanted until something goes wrong for good, and plays them when there is an ear.
/// It needs the first thread of the process.
///
/// It takes SIGINT and SIGTERM over: the process ends at once, as without a handler. What an application
/// has to do at its end it cannot do in this process.
pub fn run(
    setup: &Setup,
    wishes: &Wishes,
    wall: impl Wall,
    ear: Option<Ear>,
) -> anyhow::Result<Infallible> {
    std::fs::create_dir_all(&setup.store)
        .with_context(|| format!("no place for {}", setup.store.display()))?;
    let display = std::env::var("DISPLAY").unwrap_or_default();
    let trial = Trial::new(&setup.store, &socket(&display));
    let failed = !setup.on_processor && trial.failed_last_time();
    if failed {
        warn!("the card was of no use the last time, so until the next start the processor draws");
    }
    let on_card = !setup.on_processor && !failed;
    // Without an X server it ends here, and the next start still has to know what the trial says.
    start_chromium(setup, on_card, ear.is_some())?;
    if failed {
        trial.forget();
    }
    let card = on_card.then_some(trial);
    let shared = Arc::new(Shared {
        pages: Mutex::default(),
        browsers: Mutex::default(),
        wall: Mutex::new(Box::new(wall)),
        ear: ear.map(Mutex::new),
        stuck: Mutex::default(),
        wishes: wishes.clone(),
        trouble: Mutex::default(),
        busy: AtomicBool::new(false),
        slots: AtomicU64::new(0),
        grid: Grid::new(RATE),
        size: setup.size,
        card,
    });
    let clock = Arc::clone(&shared);
    thread::Builder::new()
        .name("clock".into())
        .spawn(move || clock.keep_time())?;
    let servers = Arc::clone(&shared);
    thread::Builder::new()
        .name("servers".into())
        .spawn(move || servers.try_servers())?;
    let stop = Arc::clone(&shared);
    let signals = Signals::new([SIGINT, SIGTERM])?;
    thread::Builder::new()
        .name("stop".into())
        .spawn(move || stop.wait_for_the_end(signals))?;
    let _ = sd_notify::notify(&[NotifyState::Ready]);
    run_message_loop();
    let why = held(&shared.trouble).take();
    Err(why.unwrap_or_else(|| anyhow!("Chromium has ended")))
}

/// Where the X server listens that has this display, `:0` or `:0.0`. Nowhere when it is on another computer.
fn socket(display: &str) -> PathBuf {
    let number = display
        .strip_prefix(':')
        .and_then(|it| it.split('.').next());
    number.map_or_else(PathBuf::new, |it| format!("/tmp/.X11-unix/X{it}").into())
}

/// What Chromium is started with.
fn switches(on_card: bool, is_heard: bool) -> Vec<String> {
    let way = if on_card { ON_CARD } else { ON_PROCESSOR };
    let sound = if is_heard { &[] } else { SILENT };
    let all = way.iter().chain(sound).chain(ALWAYS);
    all.map(|it| (*it).into()).collect()
}

fn start_chromium(setup: &Setup, on_card: bool, is_heard: bool) -> anyhow::Result<()> {
    let files = match &setup.files {
        Some(files) => files.clone(),
        None => {
            let own = std::env::current_exe()?;
            own.parent().context("a program without a place")?.into()
        }
    };
    let text = |path: PathBuf| {
        let path = path.to_str().context("the path is not UTF-8")?;
        anyhow::Ok(CefString::from(path))
    };
    let settings = Settings {
        windowless_rendering_enabled: 1,
        // Its own sandbox needs a program with the rights of root, and Ubuntu forbids the other way. The
        // pages are our own.
        no_sandbox: 1,
        // The end of the program is the end of the pages: `wait_for_the_end`.
        disable_signal_handlers: 1,
        log_severity: LogSeverity::ERROR,
        log_file: text(setup.store.join("chromium.log"))?,
        resources_dir_path: text(files.clone())?,
        locales_dir_path: text(files.join("locales"))?,
        root_cache_path: text(setup.store.clone())?,
        cache_path: text(setup.store.clone())?,
        ..Default::default()
    };
    let args = Args::new();
    let mut app = handlers::Switches::new(switches(on_card, is_heard));
    let started = initialize(
        Some(args.as_main_args()),
        Some(&settings),
        Some(&mut app),
        std::ptr::null_mut(),
    );
    ensure!(started == 1, "Chromium does not start");
    info!("Chromium is here");
    Ok(())
}

impl Shared {
    /// Asks Chromium's main thread for the work of each slot.
    fn keep_time(self: Arc<Self>) {
        let mut ticks = Ticks::new(self.grid);
        loop {
            ticks.wait();
            // A slot for which it has no time is left out.
            if !self.busy.swap(true, Ordering::Relaxed) {
                post_task(
                    ThreadId::UI,
                    Some(&mut handlers::Step::new(Arc::clone(&self))),
                );
            }
        }
    }

    /// Tries again and again whether the servers of the pages are there. One that takes its time holds up only
    /// the next round.
    fn try_servers(&self) {
        loop {
            thread::sleep(server::TURN);
            let shown = held(&self.pages).shown();
            thread::scope(|scope| {
                for (name, address) in &shown {
                    scope.spawn(move || {
                        let is_there = server::is_there(address);
                        held(&self.pages).tried(name, address, is_there);
                    });
                }
            });
        }
    }

    /// The program ends as if nobody listened, only without a doubt about the card.
    fn wait_for_the_end(&self, mut signals: Signals) {
        for signal in signals.forever() {
            if let Some(card) = &self.card {
                card.stopped();
            }
            let _ = emulate_default_handler(signal);
        }
    }

    fn step(self: &Arc<Self>) {
        self.busy.store(false, Ordering::Relaxed);
        let _ = sd_notify::notify(&[NotifyState::Watchdog]);
        let slot = self.slots.fetch_add(1, Ordering::Relaxed);
        for order in self.orders() {
            match order {
                Order::Open {
                    tab,
                    address,
                    zoom,
                    anew,
                } => {
                    if anew {
                        self.open_new(tab, address, zoom);
                    } else {
                        self.open(tab, &address, zoom);
                    }
                }
                Order::DrawAgain(tab) => {
                    if let Some(host) = self.host(tab) {
                        host.invalidate(PaintElementType::VIEW);
                    }
                }
            }
        }
        let browsers = held(&self.browsers).clone();
        for (tab, browser) in browsers {
            let Some(host) = browser.host() else { continue };
            if !held(&self.pages).has(tab) {
                held(&self.browsers).remove(&tab);
                host.close_browser(1);
                continue;
            }
            host.send_external_begin_frame();
            if slot.is_multiple_of(ASK) {
                // The mouse has left the page: it changes nothing, but the page has to answer.
                let outside = MouseEvent {
                    x: -1,
                    y: -1,
                    modifiers: 0,
                };
                host.send_mouse_move_event(Some(&outside), 1);
            }
        }
    }

    fn orders(&self) -> Vec<Order> {
        let wanted = held(&self.wishes.0).take();
        let mut pages = held(&self.pages);
        if let Some(wanted) = wanted {
            pages.follow(wanted);
            drop(pages);
            // The application may take its time there, and the sound needs the pages.
            held(&self.wall).keep_only(&|name| held(&self.pages).is_wanted(name));
            pages = held(&self.pages);
        }
        let are_too_silent = pages.are_too_silent();
        let orders = pages.step(Instant::now());
        drop(pages);
        if are_too_silent {
            self.card_failed();
            self.end(anyhow!("Chromium draws nothing any more"));
        }
        orders
    }

    /// Opens a page as it is now, and not as it was when its server was asked the last time. A header for that
    /// would do harm: with it Chromium first asks every other server from which the page takes something, and
    /// many say no.
    fn open_new(self: &Arc<Self>, tab: Tab, address: String, zoom: u32) {
        let mut then = handlers::Emptied::new(Arc::clone(self), tab, address, zoom);
        match request_context_get_global_context() {
            Some(context) => context.clear_http_cache(Some(&mut then)),
            None => self.end(anyhow!("Chromium has no place for what it loads")),
        }
    }

    fn open(self: &Arc<Self>, tab: Tab, address: &str, zoom: u32) {
        if !held(&self.pages).has(tab) {
            return;
        }
        if let Some(card) = &self.card {
            card.begin();
        }
        let window = WindowInfo {
            windowless_rendering_enabled: 1,
            shared_texture_enabled: i32::from(self.card.is_some()),
            // It draws when it is told to, so that every picture belongs to a slot.
            external_begin_frame_enabled: 1,
            ..Default::default()
        };
        let settings = BrowserSettings {
            // Only a limit, and the slots do not come exactly.
            windowless_frame_rate: 60,
            // Where the page has nothing, it is transparent.
            background_color: 0,
            ..Default::default()
        };
        let mut client = handlers::client(self, tab, zoom);
        let made = browser_host_create_browser(
            Some(&window),
            Some(&mut client),
            Some(&address.into()),
            Some(&settings),
            None,
            None,
        );
        if made != 1 {
            self.end(anyhow!("Chromium opens no tab"));
        }
    }

    fn host(&self, tab: Tab) -> Option<BrowserHost> {
        let browser = held(&self.browsers).get(&tab).cloned();
        browser?.host()
    }

    fn failed(&self, tab: Tab, why: &str) {
        held(&self.pages).failed(tab, why, Instant::now());
    }

    fn show(&self, tab: Tab, picture: &Shot) {
        let Some((name, address)) = held(&self.pages).drawn(tab, Instant::now()) else {
            return;
        };
        let (is, wanted) = (picture.size(), self.size);
        if is.width < wanted.width || is.height < wanted.height {
            return self.failed(tab, &format!("it draws only {is}"));
        }
        let grid_ns = self.grid.start_ns(self.grid.slot_at(Ticks::now()));
        let shown = held(&self.wall).show(&name, &address, picture, grid_ns);
        match shown {
            Ok(()) => {
                held(&self.stuck).works(&name);
                if let Some(card) = &self.card {
                    card.works(Instant::now());
                }
            }
            Err(why) => self.not_shown(&name, why),
        }
    }

    /// A tab plays: `frames` are due at this time of the computer's clock that never goes back.
    fn hear(&self, tab: Tab, due: Duration, frames: &[[f32; 2]]) {
        let Some(ear) = &self.ear else { return };
        let Some(name) = held(&self.pages).heard(tab).map(str::to_owned) else {
            return;
        };
        let at_ns = on_the_grid(due, since_the_start(), Ticks::now());
        held(ear)(&name, at_ns, frames);
    }

    /// The card may be too busy for one picture, and the next one is there soon.
    fn not_shown(&self, name: &str, why: anyhow::Error) {
        let time = held(&self.stuck).fails(name, Instant::now());
        match time {
            None => warn!("{name}: a picture cannot be passed on: {why:#}"),
            Some(time) if time >= STUCK => {
                self.card_failed();
                self.end(why.context(format!("no picture of {name} can be passed on")));
            }
            Some(_) => {}
        }
    }

    fn card_failed(&self) {
        if let Some(card) = &self.card {
            card.fail();
        }
    }

    /// Ends the program. Whoever started it starts it again.
    fn end(&self, why: anyhow::Error) {
        warn!("it has to end: {why:#}");
        held(&self.trouble).get_or_insert(why);
        quit_message_loop();
    }
}

/// The clock of the computer that never goes back (`CLOCK_MONOTONIC`).
fn since_the_start() -> Duration {
    let now = clock_gettime(ClockId::Monotonic);
    Duration::new(now.tv_sec as u64, now.tv_nsec as u32)
}

/// A time of the clock that never goes back, on the clock of the slots. Both are read now.
/// That of the slots counts in 100 ns ([`Ticks::now`]).
fn on_the_grid(at: Duration, now: Duration, now_on_grid: u64) -> i64 {
    now_on_grid as i64 * 100 + at.as_nanos() as i64 - now.as_nanos() as i64
}

/// Takes a lock whose content is whole at any moment, also when somebody panicked with it.
fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chromium_is_silent_when_nobody_listens() {
        let is_silent = |is_heard| {
            let given = switches(false, is_heard);
            assert!(given.contains(&"hide-scrollbars".into()), "{given:?}");
            given.contains(&"mute-audio".into())
        };
        assert_eq!([true, false].map(is_silent), [false, true]);
    }

    #[test]
    fn a_display_has_its_socket() {
        let sockets = [":0", ":12.1"].map(socket);
        assert_eq!(
            sockets,
            ["/tmp/.X11-unix/X0", "/tmp/.X11-unix/X12"].map(PathBuf::from)
        );
        for elsewhere in ["", "10.0.0.2:0", "localhost:10.0"] {
            assert_eq!(socket(elsewhere), PathBuf::new(), "{elsewhere}");
        }
    }

    #[test]
    fn a_time_before_now_is_as_much_before_now_on_the_grid() {
        let now = Duration::from_millis(5_000);
        let at = |ms| on_the_grid(Duration::from_millis(ms), now, 18_000_000_000_000_000);
        assert_eq!(at(4_980), 1_799_999_999_980_000_000);
        assert_eq!(at(5_001), 1_800_000_000_001_000_000);
    }
}
