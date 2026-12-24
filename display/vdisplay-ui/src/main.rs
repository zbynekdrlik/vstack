//! vdisplay's page (vstack#51): the version, health and problems, the live counters of each
//! screen (vstack#67: one per HDMI output), and the config form, one screen at a time: the box's
//! own settings page, the fallback when dcontroller has a problem (owner 7.12.2026). It saves
//! with If-Match, so a change dcontroller made meanwhile is never overwritten. All logic is
//! vdisplay-config's (`form`), tested there; this file only binds it to the page and the
//! service's API.

use futures::StreamExt;
use gloo_net::http::Request;
use gloo_net::websocket::{futures::WebSocket, Message};
use leptos::prelude::*;
use leptos::task::spawn_local;
use vdisplay_config::form::{
    first_screen, formats, new_screen, picks, rate, saved, screen_keys, without_screen, Form, Saved,
};
use vdisplay_config::{Config, Health, ScreenStatus, Sources, Status};

/// How long the page waits before it connects to the status again.
const RECONNECT: std::time::Duration = std::time::Duration::from_secs(1);

mod usage;

fn main() {
    console_error_panic_hook::set_once();
    usage::install();
    mount_to_body(App);
}

/// The service's websocket URL, from the page's own address.
fn ws_url() -> String {
    let loc = web_sys::window().expect("a window").location();
    let scheme = if loc.protocol().unwrap_or_default() == "https:" {
        "wss"
    } else {
        "ws"
    };
    format!("{scheme}://{}/api/ws", loc.host().unwrap_or_default())
}

#[component]
fn App() -> impl IntoView {
    let status = RwSignal::new(None::<Status>);
    let base = RwSignal::new(Config::default());
    let form = RwSignal::new(Form::default());
    // the screen the form edits, by its key in `base` (a new one is not in it until saved)
    let editing = RwSignal::new(String::new());
    let message = RwSignal::new(String::new());
    let failed = RwSignal::new(false);
    // the revision the form was read at (the config's ETag), sent back as If-Match
    let etag = RwSignal::new(None::<String>);
    let sources = RwSignal::new(Sources::default());
    let sources_read = RwSignal::new(false);
    // one save at a time: a second one would carry the first one's old revision (a false 412)
    let saving = RwSignal::new(false);

    // the saved config fills the form (at the start, and after another editor's change)
    let load = move || {
        spawn_local(async move {
            match Request::get("/api/config").send().await {
                Ok(r) => {
                    let tag = r.headers().get("etag");
                    match r.json::<Config>().await {
                        Ok(c) => {
                            // the screen edited stays, unless it is gone
                            let key = editing.get_untracked();
                            let key = if c.screens.contains_key(&key) {
                                key
                            } else {
                                first_screen(&c)
                            };
                            form.set(Form::from_config(&c, &key));
                            editing.set(key);
                            base.set(c);
                            etag.set(tag);
                        }
                        Err(e) => message.set(format!("reading the config: {e}")),
                    }
                }
                Err(e) => message.set(format!("reading the config: {e}")),
            }
        })
    };
    load();
    // what the box can show and play from, as suggestions for the fields
    spawn_local(async move {
        if let Ok(r) = Request::get("/api/sources").send().await {
            if let Ok(s) = r.json::<Sources>().await {
                sources.set(s);
            }
        }
        sources_read.set(true);
    });
    // the live status, once a second. A closed socket (the service restarted) clears it, so the
    // page never shows a stale verdict, and the page connects again.
    spawn_local(async move {
        loop {
            if let Ok(mut ws) = WebSocket::open(&ws_url()) {
                while let Some(Ok(Message::Text(text))) = ws.next().await {
                    if let Ok(s) = serde_json::from_str::<Status>(&text) {
                        status.set(Some(s));
                    }
                }
            }
            status.set(None);
            gloo_timers::future::sleep(RECONNECT).await;
        }
    });

    // send a whole config; once applied the form edits `then`
    let put = move |cfg: Config, then: String| {
        failed.set(false);
        message.set("Saving…".into());
        saving.set(true);
        spawn_local(async move {
            let body = serde_json::to_string(&cfg).expect("a config serializes");
            let mut req = Request::put("/api/config").header("content-type", "application/json");
            if let Some(tag) = etag.get_untracked() {
                req = req.header("if-match", &tag);
            }
            let reply = match req.body(body) {
                Ok(req) => req.send().await,
                Err(e) => Err(e),
            };
            match reply {
                Ok(r) => {
                    let (code, tag) = (r.status(), r.headers().get("etag"));
                    let text = r.text().await.unwrap_or_default();
                    match saved(code, &text) {
                        Saved::Applied => {
                            let key = if cfg.screens.contains_key(&then) {
                                then
                            } else {
                                first_screen(&cfg)
                            };
                            form.set(Form::from_config(&cfg, &key));
                            editing.set(key);
                            base.set(cfg);
                            etag.set(tag);
                            failed.set(false);
                            message.set("Saved and applied.".into());
                        }
                        Saved::Stale(m) => {
                            failed.set(true);
                            message.set(m);
                            load();
                        }
                        Saved::Refused(m) => {
                            failed.set(true);
                            message.set(m);
                        }
                    }
                }
                Err(e) => {
                    failed.set(true);
                    message.set(format!("not saved: {e}"));
                }
            }
            saving.set(false);
        });
    };
    let save = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        if saving.get_untracked() {
            return;
        }
        let f = form.get_untracked();
        match f.to_config(&base.get_untracked(), &editing.get_untracked()) {
            Ok(c) => put(c, f.screen.trim().to_string()),
            Err(e) => {
                failed.set(true);
                message.set(e);
            }
        }
    };
    let remove = move |_| {
        if saving.get_untracked() {
            return;
        }
        match without_screen(&base.get_untracked(), &editing.get_untracked()) {
            Ok(c) => put(c, String::new()),
            Err(e) => {
                failed.set(true);
                message.set(e);
            }
        }
    };
    // a new screen on the first connector no screen has: saved with the form
    let add = move |_| match sources.with_untracked(|s| new_screen(&base.get_untracked(), s)) {
        Some(key) => {
            form.set(Form::from_config(&base.get_untracked(), &key));
            editing.set(key);
            failed.set(false);
            message.set(String::new());
        }
        None => {
            failed.set(true);
            message.set("every connector the box lists has its screen".into());
        }
    };
    let pick = move |ev: leptos::ev::Event| {
        let key = event_target_value(&ev);
        form.set(Form::from_config(&base.get_untracked(), &key));
        editing.set(key);
        message.set(String::new());
    };

    // one text field bound to one form field
    let field = move |label: &'static str,
                      name: &'static str,
                      get: fn(&Form) -> String,
                      set: fn(&mut Form, String)| {
        view! {
            <label>
                <span class="muted">{label}</span>
                <input
                    name=name
                    prop:value=move || form.with(get)
                    on:input=move |ev| form.update(|f| set(f, event_target_value(&ev)))
                />
            </label>
        }
    };
    // the suggestions for the form as it reads now
    let offered = Memo::new(move |_| form.with(|f| sources.with(|s| picks(s, &f.card, &f.screen))));
    // a text field with the box's own values offered as suggestions (any text still goes)
    let picked = move |label: &'static str,
                       name: &'static str,
                       get: fn(&Form) -> String,
                       set: fn(&mut Form, String),
                       options: fn(&vdisplay_config::form::Picks) -> Vec<String>| {
        let list = format!("{name}-options");
        view! {
            <label>
                <span class="muted">{label}</span>
                <input
                    name=name
                    list=list.clone()
                    prop:value=move || form.with(get)
                    on:input=move |ev| form.update(|f| set(f, event_target_value(&ev)))
                />
                <datalist id=list>
                    {move || offered.with(options).into_iter().map(|v| view! { <option value=v></option> }).collect_view()}
                </datalist>
            </label>
        }
    };

    let figure = move |label: &'static str, value: fn(&Status) -> String| {
        view! {
            <div class="figure">
                <span class="muted">{label}</span>
                <b>{move || status.with(|s| s.as_ref().map(value).unwrap_or_else(|| "-".into()))}</b>
            </div>
        }
    };
    // one screen's live state, drawn from each status
    let screen_view = |key: String, s: ScreenStatus| {
        let num = |label: &'static str, v: String| {
            view! {
                <div class="figure">
                    <span class="muted">{label}</span>
                    <b>{v}</b>
                </div>
            }
        };
        let opt = |v: Option<f64>| v.map(rate).unwrap_or_else(|| "-".into());
        let (class, text) = match s.health {
            Health::Ok => ("health ok", "ok"),
            Health::Warn => ("health warn", "warn"),
            Health::Bad => ("health bad", "bad"),
        };
        let ndi = if !s.enabled {
            view! { <span class="muted ndi">"dark (disabled)"</span> }.into_any()
        } else if s.ndi_connected {
            view! { <span class="ok ndi">"NDI connected"</span> }.into_any()
        } else {
            view! { <span class="bad ndi">"NDI not connected"</span> }.into_any()
        };
        let (id, title) = (format!("screen-{key}"), key.clone());
        view! {
            <section class="screen" id=id data-screen=key>
                <h2>{title} " " <span class=class>{text}</span> " " {ndi}</h2>
                <ul class="problems">
                    {s.problems.iter().map(|p| view! { <li>{p.clone()}</li> }).collect_view()}
                </ul>
                <p class="muted source">
                    {s.ndi_source_name.as_ref().map(|n| format!("Source: {n}")).unwrap_or_default()}
                </p>
                <p class="muted output">
                    {s.output.as_ref().map(|o| format!("Output: {o}")).unwrap_or_default()}
                </p>
                <p class="muted formats">{formats(&s)}</p>
                <div class="grid">
                    {num("Presented fps", rate(s.rates.video_presented_fps))}
                    {num("Received fps", rate(s.rates.video_received_fps))}
                    {num("Dropped / s", rate(s.rates.video_dropped_ps))}
                    {num("Audio frames / s", rate(s.rates.audio_frames_ps))}
                    {num("Underruns / s", rate(s.rates.audio_underruns_ps))}
                    {num("A/V offset ms", rate(s.av_offset_ms))}
                    {num("Sound delay ms", opt(s.sound_delay_ms))}
                    {num("Sound rate ppm", format!("{:+.1}", s.sound_rate_ppm))}
                    {num("Picture delay ms", opt(s.picture_delay_ms))}
                    {num("Picture waits ms", rate(s.picture_hold_ms))}
                    {num("Limiter dB", rate(s.limiter_reduction_db))}
                    {num("Draw µs (median)", opt(s.rates.draw_median_us))}
                    {num("Draw µs (p99)", opt(s.rates.draw_p99_us))}
                </div>
            </section>
        }
    };

    view! {
        <header>
            <h1>"vdisplay"</h1>
            <span class="muted" id="version">
                {move || status.with(|s| s.as_ref().map(|s| format!("v{}", s.version)).unwrap_or_default())}
            </span>
        </header>
        {move || status.with(|s| s.as_ref().and_then(|s| s.config_error.clone())).map(|e| view! {
            <section class="bad">"The config file " {e}</section>
        })}
        <section>
            <h2>
                "Health "
                <span id="health" class=move || status.with(|s| match s.as_ref().map(|s| s.health) {
                    Some(Health::Ok) => "ok",
                    Some(Health::Bad) => "bad",
                    Some(Health::Warn) => "warn",
                    None => "muted",
                })>
                    {move || status.with(|s| match s.as_ref().map(|s| s.health) {
                        Some(Health::Ok) => "ok",
                        Some(Health::Warn) => "warn",
                        Some(Health::Bad) => "bad",
                        None => "-",
                    })}
                </span>
            </h2>
            <ul id="problems">
                {move || status.with(|s| s.as_ref().map(|s| s.problems.clone()).unwrap_or_default())
                    .into_iter().map(|p| view! { <li>{p}</li> }).collect_view()}
            </ul>
            <p class="muted" id="receivers">
                {move || status.with(|s| s.as_ref().map(|s| s.receivers.iter().map(|r| format!(
                    "{} ({} stream{}) → {}",
                    r.connected.clone().or(r.source.clone()).unwrap_or_else(|| "the fleet default".into()),
                    r.bandwidth.name(),
                    // two receivers of one source differ in it
                    match r.library { vdisplay_config::VideoLibrary::Sdk => "", vdisplay_config::VideoLibrary::Nstack => ", nstack" },
                    r.screens.join(", ")
                )).collect::<Vec<_>>().join(" · ")).unwrap_or_default())}
            </p>
            <div class="grid">
                {figure("CPU %", |s| rate(s.cpu_pct))}
                {figure("Page faults / s", |s| rate(s.minor_faults_ps))}
                <div class="figure">
                    <span class="muted">"CPU cores"</span>
                    <b id="cpus">{move || status.with(|s| s.as_ref().and_then(|s| s.cpus.as_deref()).map(|c| vdisplay_config::cpus::list_text(Some(c))).unwrap_or_else(|| "-".into()))}</b>
                </div>
            </div>
        </section>
        {move || status.with(|s| s.as_ref().map(|s| s.screens.clone()).unwrap_or_default())
            .into_iter().map(|(k, s)| screen_view(k, s)).collect_view()}
        <section>
            <h2>"Config"</h2>
            <form data-testid="config" on:submit=save data-sources=move || if sources_read.get() { "read" } else { "reading" }>
                {field("CPU cores, the whole service (0-1 or 0,2; blank = all)", "cpus", |f| f.cpus.clone(), |f, v| f.cpus = v)}
                <label>
                    <span class="muted">"Screen"</span>
                    <select name="editing" prop:value=move || editing.get() on:change=pick>
                        {move || base.with(|b| screen_keys(b, &editing.get())).into_iter()
                            .map(|k| { let label = k.clone(); view! { <option value=k>{label}</option> } }).collect_view()}
                    </select>
                </label>
                <div class="buttons">
                    <button type="button" name="add" on:click=add prop:disabled=move || saving.get()>"Add screen"</button>
                    <button type="button" name="remove" on:click=remove prop:disabled=move || saving.get()>"Remove screen"</button>
                </div>
                {picked("Connector (auto = the first free one)", "screen", |f| f.screen.clone(), |f, v| f.screen = v, |p| p.connectors.clone())}
                <label class="check">
                    <input
                        type="checkbox"
                        name="enabled"
                        prop:checked=move || form.with(|f| f.enabled)
                        on:change=move |ev| form.update(|f| f.enabled = event_target_checked(&ev))
                    />
                    <span>"On (unchecked = the port stays dark)"</span>
                </label>
                {picked("NDI source (blank = fleet default)", "ndi_source", |f| f.ndi_source.clone(), |f, v| f.ndi_source = v, |p| p.ndi.clone())}
                <label>
                    <span class="muted">"NDI stream"</span>
                    <select
                        name="bandwidth"
                        prop:value=move || form.with(|f| f.bandwidth.clone())
                        on:change=move |ev| form.update(|f| f.bandwidth = event_target_value(&ev))
                    >
                        <option value="full">"Full picture"</option>
                        <option value="preview">"Preview (low-bandwidth proxy)"</option>
                    </select>
                </label>
                <label>
                    <span class="muted">"NDI library"</span>
                    <select
                        name="library"
                        prop:value=move || form.with(|f| f.library.clone())
                        on:change=move |ev| form.update(|f| f.library = event_target_value(&ev))
                    >
                        <option value="sdk">"NDI's own"</option>
                        <option value="nstack">"nstack (ours)"</option>
                    </select>
                </label>
                <label>
                    <span class="muted">"Sound source"</span>
                    <select
                        name="audio_source"
                        prop:value=move || form.with(|f| f.audio_source.clone())
                        on:change=move |ev| form.update(|f| f.audio_source = event_target_value(&ev))
                    >
                        <option value="ndi">"NDI (the same source)"</option>
                        <option value="off">"Off"</option>
                    </select>
                </label>
                <label>
                    <span class="muted">"Sound and picture"</span>
                    <select
                        name="sync"
                        prop:value=move || form.with(|f| f.sync.clone())
                        on:change=move |ev| form.update(|f| f.sync = event_target_value(&ev))
                    >
                        <option value="lowest_latency">"Lowest sound latency (never padded)"</option>
                        <option value="lip_sync">"Lip sync (the sound waits for the picture)"</option>
                    </select>
                </label>
                {picked("ALSA device", "pcm", |f| f.pcm.clone(), |f, v| f.pcm = v, |p| p.pcms.clone())}
                {field("Sound latency ms", "latency_ms", |f| f.latency_ms.clone(), |f, v| f.latency_ms = v)}
                {field("Gain dB", "gain_db", |f| f.gain_db.clone(), |f, v| f.gain_db = v)}
                {field("Limiter ceiling dBFS (blank = off)", "limiter_ceiling_dbfs", |f| f.limiter_ceiling_dbfs.clone(), |f, v| f.limiter_ceiling_dbfs = v)}
                {picked("DRM card", "card", |f| f.card.clone(), |f, v| f.card = v, |p| p.cards.clone())}
                {picked("Mode (auto or WxH@Hz)", "mode", |f| f.mode.clone(), |f, v| f.mode = v, |p| p.modes.clone())}
                <button type="submit" name="save" prop:disabled=move || saving.get()>"Save"</button>
                <div id="message" class="message" class:bad=move || failed.get() class:ok=move || !failed.get()>
                    {move || message.get()}
                </div>
            </form>
        </section>
    }
}
