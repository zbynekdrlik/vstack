//! Issue 1539: pins how `src/intercom.rs` uses the VBAN receiver and the packets-stopped watch.
//! Their behaviour is unit-tested in `src/intercom/receiver.rs` (real UDP sockets) and
//! `src/receive_watch.rs`; the loop that joins them cannot run without the headset card.

const INTERCOM: &str = include_str!("../src/intercom.rs");

/// The text from the only `start` to the first `end` after it.
fn between<'a>(text: &'a str, start: &str, end: &str) -> &'a str {
    assert_eq!(text.matches(start).count(), 1, "anchor: {start}");
    let from = &text[text.find(start).unwrap()..];
    &from[..from
        .find(end)
        .unwrap_or_else(|| panic!("no end anchor: {end}"))]
}

/// One intercom run, from its signature to the unit tests.
fn one_run() -> &'static str {
    between(INTERCOM, "fn run_intercom_inner(", "#[cfg(test)]")
}

#[test]
fn one_run_owns_its_receiver_and_returns_its_errors_1539() {
    let start = between(one_run(), "let mut receiver = VbanReceiver::start(", ";");
    assert!(start.ends_with(")?"), "a start error ends the run: {start}");
    assert!(start.contains("SocketAddr::from(([0, 0, 0, 0], VBAN_PORT))"));

    let main_loop = between(
        one_run(),
        "let is_muted = muted.load(Ordering::Relaxed);",
        "// === CAPTURE ===",
    );
    assert!(main_loop.contains("receiver.check()?;"));
    assert!(
        !INTERCOM.contains("thread::spawn"),
        "no detached thread in the intercom loop"
    );
}

#[test]
fn the_watch_outlives_a_run_and_sees_every_status_window_1539() {
    let retry_loop = between(INTERCOM, "pub fn run_intercom(", "fn run_intercom_inner(");
    let created = retry_loop.find("ReceiveWatch::new()").expect("created");
    let looped = retry_loop.find("while running.load").expect("retry loop");
    assert!(created < looped, "one watch for all runs");
    assert!(!one_run().contains("ReceiveWatch::new()"));

    // Before the capture watchdog, which can end the run in the same window.
    let observed = one_run()
        .find("receive_watch.observe(received - last_received)")
        .expect("fed per status window");
    let status_line = one_run().find("\"Intercom: recv {:.1} pkt/s").unwrap();
    let watchdog = one_run().find("Capture stalled!").unwrap();
    assert!(status_line < observed && observed < watchdog);

    let stopped = between(one_run(), "Some(ReceiveEvent::Stopped) =>", "),");
    assert!(stopped.contains("tracing::warn!("));
    let returned = between(one_run(), "Some(ReceiveEvent::Returned) =>", "),");
    assert!(returned.contains("tracing::info!("));
}

#[test]
fn the_status_line_is_unchanged_1539() {
    assert!(INTERCOM.contains(
        "\"Intercom: recv {:.1} pkt/s, send {:.1} pkt/s, capture {:.0} samp/s, playback {} samp/s, playback_reopens {}, playback_refused {}\""
    ));
}
