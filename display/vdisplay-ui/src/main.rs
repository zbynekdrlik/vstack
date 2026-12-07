//! vdisplay's page (vstack#51): the version and source state, the live health counters, and the
//! config form. All logic is vdisplay-config's (`form`), tested there; this file only binds it to
//! the page and the service's API.

use futures::StreamExt;
use gloo_net::http::Request;
use gloo_net::websocket::{futures::WebSocket, Message};
use leptos::prelude::*;
use leptos::task::spawn_local;
use vdisplay_config::form::{rate, Form};
use vdisplay_config::{Config, Status};

fn main() {
    console_error_panic_hook::set_once();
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
    let message = RwSignal::new(String::new());
    let failed = RwSignal::new(false);

    // the saved config fills the form once
    spawn_local(async move {
        match Request::get("/api/config").send().await {
            Ok(r) => match r.json::<Config>().await {
                Ok(c) => {
                    form.set(Form::from_config(&c));
                    base.set(c);
                }
                Err(e) => message.set(format!("reading the config: {e}")),
            },
            Err(e) => message.set(format!("reading the config: {e}")),
        }
    });
    // the live status, once a second
    spawn_local(async move {
        let Ok(mut ws) = WebSocket::open(&ws_url()) else {
            return;
        };
        while let Some(Ok(Message::Text(text))) = ws.next().await {
            if let Ok(s) = serde_json::from_str::<Status>(&text) {
                status.set(Some(s));
            }
        }
    });

    let save = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let cfg = match form.get_untracked().to_config(&base.get_untracked()) {
            Ok(c) => c,
            Err(e) => {
                failed.set(true);
                message.set(e);
                return;
            }
        };
        spawn_local(async move {
            let body = serde_json::to_string(&cfg).expect("a config serializes");
            let sent = Request::put("/api/config")
                .header("content-type", "application/json")
                .body(body);
            let reply = match sent {
                Ok(req) => req.send().await,
                Err(e) => Err(e),
            };
            match reply {
                Ok(r) if r.ok() => {
                    base.set(cfg);
                    failed.set(false);
                    message.set("Saved and applied.".into());
                }
                Ok(r) => {
                    let text = r.text().await.unwrap_or_default();
                    let error = serde_json::from_str::<serde_json::Value>(&text)
                        .ok()
                        .and_then(|v| v["error"].as_str().map(str::to_string))
                        .unwrap_or(text);
                    failed.set(true);
                    message.set(error);
                }
                Err(e) => {
                    failed.set(true);
                    message.set(format!("not saved: {e}"));
                }
            }
        });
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

    let figure = move |label: &'static str, value: fn(&Status) -> String| {
        view! {
            <div class="figure">
                <span class="muted">{label}</span>
                <b>{move || status.with(|s| s.as_ref().map(value).unwrap_or_else(|| "-".into()))}</b>
            </div>
        }
    };

    view! {
        <header>
            <h1>"vdisplay"</h1>
            <span class="muted" id="version">
                {move || status.with(|s| s.as_ref().map(|s| format!("v{}", s.version)).unwrap_or_default())}
            </span>
            <span id="ndi">
                {move || match status.with(|s| s.as_ref().map(|s| s.ndi_connected)) {
                    Some(true) => view! { <span class="ok">"NDI connected"</span> }.into_any(),
                    Some(false) => view! { <span class="bad">"NDI not connected"</span> }.into_any(),
                    None => view! { <span class="muted">"connecting"</span> }.into_any(),
                }}
            </span>
        </header>
        {move || status.with(|s| s.as_ref().and_then(|s| s.config_error.clone())).map(|e| view! {
            <section class="bad">"The config file was refused: " {e}</section>
        })}
        <section>
            <h2>"Health"</h2>
            <div class="grid">
                {figure("Presented fps", |s| rate(s.rates.video_presented_fps))}
                {figure("Received fps", |s| rate(s.rates.video_received_fps))}
                {figure("Dropped / s", |s| rate(s.rates.video_dropped_ps))}
                {figure("Audio frames / s", |s| rate(s.rates.audio_frames_ps))}
                {figure("Underruns / s", |s| rate(s.rates.audio_underruns_ps))}
                {figure("A/V offset ms", |s| rate(s.av_offset_ms))}
                {figure("Limiter dB", |s| rate(s.limiter_reduction_db))}
            </div>
        </section>
        <section>
            <h2>"Config"</h2>
            <form on:submit=save>
                {field("NDI source (blank = fleet default)", "ndi_source", |f| f.ndi_source.clone(), |f, v| f.ndi_source = v)}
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
                {field("ALSA device", "pcm", |f| f.pcm.clone(), |f, v| f.pcm = v)}
                {field("Sound latency ms", "latency_ms", |f| f.latency_ms.clone(), |f, v| f.latency_ms = v)}
                {field("Gain dB", "gain_db", |f| f.gain_db.clone(), |f, v| f.gain_db = v)}
                {field("Limiter ceiling dBFS (blank = off)", "limiter_ceiling_dbfs", |f| f.limiter_ceiling_dbfs.clone(), |f, v| f.limiter_ceiling_dbfs = v)}
                {field("DRM card", "card", |f| f.card.clone(), |f, v| f.card = v)}
                {field("Connector", "connector", |f| f.connector.clone(), |f, v| f.connector = v)}
                {field("Mode (auto or WxH@Hz)", "mode", |f| f.mode.clone(), |f, v| f.mode = v)}
                <button type="submit">"Save"</button>
                <div id="message" class="message" class:bad=move || failed.get() class:ok=move || !failed.get()>
                    {move || message.get()}
                </div>
            </form>
        </section>
    }
}
