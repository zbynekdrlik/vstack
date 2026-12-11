//! The page's usage log (vstack#66, fleet rule airuleset#1450): ONE capture-phase listener on
//! `document` for each of click / change / submit, so every control is covered, a new one too,
//! with no per-control code. An event on an element inside a control
//! (`usage::CONTROL_SELECTOR`) is recorded as (the page's path, the control's name
//! (`usage::control_name`: its `data-testid`, else its `name`, else `<tag>`), the kind, the
//! browser's now). The events wait in a buffer and go to `POST /api/ui-usage` every 10 s when there
//! are any, at once at 200, and by `navigator.sendBeacon` when the page is hidden (a tab closed or
//! switched away). Nothing is installed in an automated session (`navigator.webdriver`, which
//! every Playwright run sets) or in a browser with the `vd_no_usage` localStorage key. A send that
//! fails is dropped: the log is statistics. The rules are `vdisplay_config::usage`'s, tested there.

use std::cell::RefCell;

use vdisplay_config::usage::{
    self, control_name, UsageBatch, UsageBuffer, UsageEvent, UsageKind, CONTROL_SELECTOR,
};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::JsCast;

thread_local! {
    /// The events not sent yet.
    static BUFFER: RefCell<UsageBuffer> = RefCell::new(UsageBuffer::default());
}

/// Install the log (once, before the page mounts; it lives for the page's life).
pub fn install() {
    let Some(window) = web_sys::window() else {
        return;
    };
    let no_usage = window
        .local_storage()
        .ok()
        .flatten()
        .and_then(|s| s.get_item(usage::NO_USAGE_KEY).ok().flatten());
    // `navigator.webdriver` read by name (web-sys marks it unstable)
    let webdriver = js_sys::Reflect::get(&window.navigator(), &"webdriver".into())
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if usage::excluded(webdriver, no_usage.as_deref()) {
        return;
    }
    let Some(document) = window.document() else {
        return;
    };
    for kind in UsageKind::ALL {
        let listener =
            Closure::<dyn FnMut(web_sys::Event)>::new(move |ev: web_sys::Event| record(kind, &ev));
        // Capture phase: recorded before the control's own handler runs.
        let _ = document.add_event_listener_with_callback_and_bool(
            kind.as_str(),
            listener.as_ref().unchecked_ref(),
            true,
        );
        listener.forget();
    }
    let on_visibility = Closure::<dyn FnMut(web_sys::Event)>::new(move |_: web_sys::Event| {
        let hidden = web_sys::window()
            .and_then(|w| w.document())
            .is_some_and(|d| d.visibility_state() == web_sys::VisibilityState::Hidden);
        if hidden {
            send_beacon();
        }
    });
    let _ = document.add_event_listener_with_callback(
        "visibilitychange",
        on_visibility.as_ref().unchecked_ref(),
    );
    on_visibility.forget();
    gloo_timers::callback::Interval::new(usage::FLUSH_EVERY_MS, || {
        if let Some(batch) = BUFFER.with(|b| b.borrow_mut().take()) {
            post(batch);
        }
    })
    .forget();
}

/// Record `ev` if it happened on (or inside) a control.
fn record(kind: UsageKind, ev: &web_sys::Event) {
    let Some(target) = ev
        .target()
        .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
    else {
        return;
    };
    let Ok(Some(control)) = target.closest(CONTROL_SELECTOR) else {
        return;
    };
    let name = control_name(
        control.get_attribute("data-testid").as_deref(),
        control.get_attribute("name").as_deref(),
        &control.tag_name(),
    );
    let page = web_sys::window()
        .and_then(|w| w.location().pathname().ok())
        .unwrap_or_else(|| "/".into());
    let event = UsageEvent::new(js_sys::Date::now() as i64, &page, &name, kind);
    if let Some(full) = BUFFER.with(|b| b.borrow_mut().push(event)) {
        post(full);
    }
}

/// Send `batch` (a failure is dropped: statistics).
fn post(batch: UsageBatch) {
    leptos::task::spawn_local(async move {
        if let Ok(req) = gloo_net::http::Request::post(usage::INGEST_PATH).json(&batch) {
            let _ = req.send().await;
        }
    });
}

/// Send what is buffered by beacon: it survives the page being closed.
fn send_beacon() {
    let Some(batch) = BUFFER.with(|b| b.borrow_mut().take()) else {
        return;
    };
    let Ok(text) = serde_json::to_string(&batch) else {
        return;
    };
    if let Some(w) = web_sys::window() {
        let _ = w
            .navigator()
            .send_beacon_with_opt_str(usage::INGEST_PATH, Some(&text));
    }
}
