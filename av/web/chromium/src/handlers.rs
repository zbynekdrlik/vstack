//! What Chromium tells us and asks us.
//!
//! The pictures and the sound come as pointers and descriptors, so `unsafe` is allowed here.

use std::os::fd::BorrowedFd;
use std::slice;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cef::rc::Rc;
use cef::*;
use tracing::{debug, warn};
use web_source::{CardPicture, Shot, Tab, View};

use super::{held, Shared};

/// The sound that is asked for: samples of a side in a second, and at once.
const SAMPLES: i32 = 48_000;
const PACKET: i32 = 480;
const SIDES: i32 = 2;

/// Chromium gives the sound of a page only once it has noticed that it plays, and stops after 2 s of
/// silence. So each sound after a silence came without its first 30 to 80 ms, and a short one not at all
/// (29.12.2026). This value, too low to be heard (-66 dB), is added to the sound of each page, so that it
/// always plays, and taken away again here. For Chromium all below -72 dB is silence.
const HUM: f32 = 0.0005;

wrap_app! {
    pub(super) struct Switches {
        switches: Vec<String>,
    }

    impl App {
        fn on_before_command_line_processing(
            &self,
            _process: Option<&CefStringUtf16>,
            line: Option<&mut CommandLine>,
        ) {
            let Some(line) = line else { return };
            for switch in &self.switches {
                match switch.split_once('=') {
                    Some((name, value)) => {
                        line.append_switch_with_value(Some(&name.into()), Some(&value.into()));
                    }
                    None => line.append_switch(Some(&switch.as_str().into())),
                }
            }
        }
    }
}

wrap_task! {
    pub(super) struct Step {
        shared: Arc<Shared>,
    }

    impl Task {
        fn execute(&self) {
            self.shared.step();
        }
    }
}

pub(super) fn client(shared: &Arc<Shared>, tab: Tab, zoom: u32) -> Client {
    let shared = || Arc::clone(shared);
    let view = View::new(shared().size, zoom);
    let sound = Sound::new(shared(), tab, Arc::default());
    TabClient::new(
        Drawn::new(shared(), tab, view),
        shared().ear.is_some().then_some(sound),
        Loading::new(shared(), tab),
        Requests::new(shared(), tab),
        Life::new(shared(), tab),
        Downloads::new(),
        Console::new(tab),
    )
}

wrap_client! {
    struct TabClient {
        drawn: RenderHandler,
        sound: Option<AudioHandler>,
        loading: LoadHandler,
        requests: RequestHandler,
        life: LifeSpanHandler,
        downloads: DownloadHandler,
        console: DisplayHandler,
    }

    impl Client {
        fn render_handler(&self) -> Option<RenderHandler> {
            Some(self.drawn.clone())
        }

        fn audio_handler(&self) -> Option<AudioHandler> {
            self.sound.clone()
        }

        fn load_handler(&self) -> Option<LoadHandler> {
            Some(self.loading.clone())
        }

        fn request_handler(&self) -> Option<RequestHandler> {
            Some(self.requests.clone())
        }

        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(self.life.clone())
        }

        fn download_handler(&self) -> Option<DownloadHandler> {
            Some(self.downloads.clone())
        }

        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(self.console.clone())
        }
    }
}

wrap_render_handler! {
    struct Drawn {
        shared: Arc<Shared>,
        tab: Tab,
        view: View,
    }

    impl RenderHandler {
        fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
            if let Some(rect) = rect {
                (rect.width, rect.height) = (self.view.width, self.view.height);
            }
        }

        fn screen_info(&self, _browser: Option<&mut Browser>, info: Option<&mut ScreenInfo>) -> i32 {
            let Some(info) = info else { return 0 };
            info.device_scale_factor = self.view.scale;
            1
        }

        fn on_paint(
            &self,
            _browser: Option<&mut Browser>,
            kind: PaintElementType,
            _changed: Option<&[Rect]>,
            pixels: *const u8,
            width: i32,
            height: i32,
        ) {
            let (Some(size), PaintElementType::VIEW) = (size(width, height), kind) else {
                return;
            };
            if pixels.is_null() {
                return;
            }
            let bytes = size.width as usize * size.height as usize * 4;
            // SAFETY: Chromium says that so many pixels of four bytes are here until this function ends.
            let bgra = unsafe { slice::from_raw_parts(pixels, bytes) };
            self.shared.show(self.tab, &Shot::Memory { size, bgra });
        }

        fn on_accelerated_paint(
            &self,
            _browser: Option<&mut Browser>,
            kind: PaintElementType,
            _changed: Option<&[Rect]>,
            info: Option<&AcceleratedPaintInfo>,
        ) {
            let (Some(info), PaintElementType::VIEW) = (info, kind) else {
                return;
            };
            let Some(picture) = described(info) else {
                return self.shared.failed(self.tab, "its pictures are of an unknown kind");
            };
            self.shared.show(self.tab, &Shot::Card(picture));
        }
    }
}

wrap_audio_handler! {
    struct Sound {
        shared: Arc<Shared>,
        tab: Tab,
        // So many sides the stream has that plays now.
        sides: Arc<AtomicI32>,
    }

    impl AudioHandler {
        fn audio_parameters(
            &self,
            _browser: Option<&mut Browser>,
            wanted: Option<&mut AudioParameters>,
        ) -> i32 {
            let Some(wanted) = wanted else { return 0 };
            wanted.channel_layout = ChannelLayout::LAYOUT_STEREO;
            wanted.sample_rate = SAMPLES;
            wanted.frames_per_buffer = PACKET;
            1
        }

        fn on_audio_stream_started(
            &self,
            _browser: Option<&mut Browser>,
            is: Option<&AudioParameters>,
            sides: i32,
        ) {
            let rate = is.map_or(0, |is| is.sample_rate);
            debug!("tab {} plays, {sides} sides at {rate}", self.tab.0);
            let is_right = (sides, rate) == (SIDES, SAMPLES);
            if !is_right {
                warn!("the sound of tab {} has {sides} sides at {rate}, it is left out", self.tab.0);
            }
            self.sides.store(if is_right { sides } else { 0 }, Ordering::Relaxed);
        }

        fn on_audio_stream_packet(
            &self,
            _browser: Option<&mut Browser>,
            sides: *mut *const f32,
            count: i32,
            at_ms: i64,
        ) {
            let (Ok(count), Ok(at_ms)) = (usize::try_from(count), u64::try_from(at_ms)) else {
                return;
            };
            if self.sides.load(Ordering::Relaxed) != SIDES || sides.is_null() {
                return;
            }
            // SAFETY: Chromium said that the stream has two sides, and it gives a pointer for each.
            let [left, right] = unsafe { [*sides, *sides.add(1)] };
            if left.is_null() || right.is_null() {
                return;
            }
            // SAFETY: each side has so many samples until this function ends.
            let [left, right] = [left, right].map(|it| unsafe { slice::from_raw_parts(it, count) });
            let frames: Vec<_> = left.iter().zip(right).map(|(l, r)| [l - HUM, r - HUM]).collect();
            self.shared.hear(self.tab, Duration::from_millis(at_ms), &frames);
        }

        fn on_audio_stream_error(&self, _browser: Option<&mut Browser>, why: Option<&CefString>) {
            let why = why.map(ToString::to_string).unwrap_or_default();
            debug!("the sound of tab {} ended: {why}", self.tab.0);
            // This is also how the sound of a tab ends that is closed. `Pages` does not know that one any more.
            // Any other gets no sound again, because Chromium waits for its silence, and it hums.
            let why = format!("its sound broke ({why})");
            held(&self.shared.pages).mute(self.tab, &why, Instant::now());
        }
    }
}

/// The script that lets a page hum. One to which the browser goes back can still hum from before.
fn hum() -> String {
    format!(
        "(() => {{ const hums = Symbol.for('web-chromium hums'); \
         if (window[hums]) return; window[hums] = true; \
         const all = new AudioContext(); const hum = all.createConstantSource(); \
         hum.offset.value = {HUM}; hum.connect(all.destination); hum.start() }})()"
    )
}

fn size(width: i32, height: i32) -> Option<web_source::Size> {
    let (width, height) = (width.try_into().ok()?, height.try_into().ok()?);
    Some(web_source::Size { width, height })
}

fn described(info: &AcceleratedPaintInfo) -> Option<CardPicture<'_>> {
    let (plane, seen) = (&info.planes[0], &info.extra.visible_rect);
    if info.plane_count != 1 || plane.fd < 0 {
        return None;
    }
    Some(CardPicture {
        // SAFETY: it is open until the function ends that Chromium called with it.
        memory: unsafe { BorrowedFd::borrow_raw(plane.fd) },
        modifier: info.modifier,
        offset: plane.offset,
        stride: plane.stride,
        whole: size(info.extra.coded_size.width, info.extra.coded_size.height)?,
        at: (seen.x.try_into().ok()?, seen.y.try_into().ok()?),
        size: size(seen.width, seen.height)?,
        blue_first: match info.format {
            ColorType::BGRA_8888 => true,
            ColorType::RGBA_8888 => false,
            _ => return None,
        },
    })
}

/// Whether an error of Chromium's `net_error_list.h` came before any answer. All of them are there from -100 to
/// -199.
fn is_of_the_connection(code: Errorcode) -> bool {
    (-199..=-100).contains(&code.get_raw())
}

wrap_load_handler! {
    struct Loading {
        shared: Arc<Shared>,
        tab: Tab,
    }

    impl LoadHandler {
        fn on_load_start(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _kind: TransitionType,
        ) {
            let Some(frame) = frame.filter(|frame| frame.is_main() == 1) else {
                return;
            };
            let host = browser.and_then(|browser| browser.host());
            let page = host.and_then(|host| host.visible_navigation_entry());
            let status = page.map_or(0, |page| page.http_status_code());
            held(&self.shared.pages).answered(self.tab, status, Instant::now());
            if self.shared.ear.is_some() {
                frame.execute_java_script(Some(&hum().as_str().into()), None, 0);
            }
        }

        fn on_load_end(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            status: i32,
        ) {
            if frame.is_some_and(|frame| frame.is_main() == 1) {
                let mut pages = held(&self.shared.pages);
                pages.answered(self.tab, status, Instant::now());
                pages.loaded(self.tab, Instant::now());
            }
        }

        fn on_load_error(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            code: Errorcode,
            text: Option<&CefString>,
            _address: Option<&CefString>,
        ) {
            // Aborted is a page that goes to another one before it is loaded.
            if code == Errorcode::ABORTED || frame.is_none_or(|frame| frame.is_main() == 0) {
                return;
            }
            let why = text.map(ToString::to_string).unwrap_or_default();
            let why = format!("it cannot be loaded, {why}");
            if is_of_the_connection(code) {
                held(&self.shared.pages).unreachable(self.tab, &why, Instant::now());
            } else {
                self.shared.failed(self.tab, &why);
            }
        }
    }
}

wrap_request_handler! {
    struct Requests {
        shared: Arc<Shared>,
        tab: Tab,
    }

    impl RequestHandler {
        fn on_before_browse(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            _gesture: i32,
            _is_redirect: i32,
        ) -> i32 {
            if frame.is_some_and(|frame| frame.is_main() == 1) {
                held(&self.shared.pages).goes(self.tab);
            }
            0
        }

        fn on_render_process_unresponsive(
            &self,
            _browser: Option<&mut Browser>,
            callback: Option<&mut UnresponsiveProcessCallback>,
        ) -> i32 {
            if let Some(callback) = callback {
                callback.terminate();
            }
            self.shared.failed(self.tab, "it hangs");
            1
        }

        fn on_render_process_terminated(
            &self,
            _browser: Option<&mut Browser>,
            _status: TerminationStatus,
            code: i32,
            text: Option<&CefString>,
        ) {
            let text = text.map(ToString::to_string).unwrap_or_default();
            self.shared.failed(self.tab, &format!("its process ended with {code} {text}"));
        }
    }
}

wrap_completion_callback! {
    pub(super) struct Emptied {
        shared: Arc<Shared>,
        tab: Tab,
        address: String,
        zoom: u32,
    }

    impl CompletionCallback {
        fn on_complete(&self) {
            self.shared.open(self.tab, &self.address, self.zoom);
        }
    }
}

wrap_life_span_handler! {
    struct Life {
        shared: Arc<Shared>,
        tab: Tab,
    }

    impl LifeSpanHandler {
        fn on_after_created(&self, browser: Option<&mut Browser>) {
            if let Some(browser) = browser {
                held(&self.shared.browsers).insert(self.tab, browser.clone());
            }
        }

        fn on_before_popup(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _popup: i32,
            _address: Option<&CefString>,
            _name: Option<&CefString>,
            _where: WindowOpenDisposition,
            _gesture: i32,
            _features: Option<&PopupFeatures>,
            _window: Option<&mut WindowInfo>,
            _client: Option<&mut Option<Client>>,
            _settings: Option<&mut BrowserSettings>,
            _extra: Option<&mut Option<DictionaryValue>>,
            _no_javascript: Option<&mut i32>,
        ) -> i32 {
            // Nobody would see it.
            1
        }
    }
}

wrap_download_handler! {
    struct Downloads {}

    impl DownloadHandler {
        fn can_download(
            &self,
            _browser: Option<&mut Browser>,
            _address: Option<&CefString>,
            _method: Option<&CefString>,
        ) -> i32 {
            0
        }
    }
}

wrap_display_handler! {
    struct Console {
        tab: Tab,
    }

    impl DisplayHandler {
        fn on_console_message(
            &self,
            _browser: Option<&mut Browser>,
            _level: LogSeverity,
            text: Option<&CefString>,
            _source: Option<&CefString>,
            line: i32,
        ) -> i32 {
            let text = text.map(ToString::to_string).unwrap_or_default();
            debug!("tab {} says in line {line}: {text}", self.tab.0);
            1
        }
    }
}
