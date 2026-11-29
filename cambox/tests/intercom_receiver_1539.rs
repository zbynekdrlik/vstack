//! Issue 1539: pins how `src/intercom.rs` uses the VBAN receiver and the packets-stopped watch.
//! Their behaviour is unit-tested in `src/intercom/receiver.rs` (real UDP sockets) and
//! `src/receive_watch.rs`; the loop that joins them cannot run without the headset card.
//!
//! Every check reads the code WITHOUT its comments, so a call that is commented out fails it.

/// `source` without its `//` and `/* */` comments. Text inside `"..."` stays. It does not know raw
/// strings or a `'"'` literal; `the_stripper_can_read_the_sources_1539` checks there are none.
fn strip_comments(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut rest = source;
    while let Some(c) = rest.chars().next() {
        if rest.starts_with("//") {
            rest = &rest[rest.find('\n').unwrap_or(rest.len())..];
        } else if rest.starts_with("/*") {
            let mut depth = 0usize;
            loop {
                if rest.starts_with("/*") {
                    depth += 1;
                    rest = &rest[2..];
                } else if rest.starts_with("*/") {
                    depth -= 1;
                    rest = &rest[2..];
                } else {
                    let c = rest.chars().next().expect("an unclosed block comment");
                    rest = &rest[c.len_utf8()..];
                }
                if depth == 0 {
                    break;
                }
            }
        } else if c == '"' {
            let mut escaped = false;
            let end = rest[1..]
                .find(|c| {
                    let closes = c == '"' && !escaped;
                    escaped = c == '\\' && !escaped;
                    closes
                })
                .expect("an unclosed string")
                + 2;
            out.push_str(&rest[..end]);
            rest = &rest[end..];
        } else {
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}

const SOURCE: &str = include_str!("../src/intercom.rs");
const RECEIVER: &str = include_str!("../src/intercom/receiver.rs");

/// The code of `src/intercom.rs` without its comments and its unit tests.
fn code() -> String {
    code_of(SOURCE)
}

/// `source` without its comments and its unit tests.
fn code_of(source: &str) -> String {
    let code = strip_comments(source);
    let tests = only(&code, "#[cfg(test)]\nmod tests {");
    code[..tests].to_string()
}

/// `text` without any whitespace.
fn flat(text: &str) -> String {
    text.split_whitespace().collect()
}

/// The bind of the VBAN port, whose error ends the run.
const BIND: &str =
    "let receive_socket = VbanSocket::bind(SocketAddr::from(([0, 0, 0, 0], VBAN_PORT)))?;\n";

/// Where `text` holds `needle`, which must be there exactly once.
fn only(text: &str, needle: &str) -> usize {
    assert_eq!(text.matches(needle).count(), 1, "wanted once: {needle}");
    text.find(needle).unwrap()
}

/// The text from the only `start` to the first `end` after it.
fn between<'a>(text: &'a str, start: &str, end: &str) -> &'a str {
    let from = &text[only(text, start)..];
    &from[..from
        .find(end)
        .unwrap_or_else(|| panic!("no end anchor: {end}"))]
}

/// One intercom run: from its signature to the end of the file's code.
fn one_run(code: &str) -> &str {
    &code[only(code, "fn run_intercom_inner(")..]
}

#[test]
fn the_stripper_removes_comments_and_keeps_strings_1539() {
    assert_eq!(
        strip_comments(
            "a(); // b();\n// c();\nd(\"// \\\" /* e */\"); /* f();\n/* g(); */ */ h();"
        ),
        "a(); \n\nd(\"// \\\" /* e */\");  h();"
    );
}

#[test]
fn the_stripper_can_read_the_sources_1539() {
    for unsupported in [" r\"", "(r\"", "r#\"", "'\"'", "'\\\"'"] {
        assert!(!SOURCE.contains(unsupported), "{unsupported}");
        assert!(!RECEIVER.contains(unsupported), "{unsupported}");
    }
}

#[test]
fn one_run_owns_its_receiver_and_returns_its_errors_1539() {
    let code = code();
    let run = one_run(&code);
    let start = between(run, "let mut receiver = receive_socket.start(", ";");
    assert!(start.ends_with(")?"), "a start error ends the run: {start}");
    only(run, BIND);

    // The whole start of a pass, so the check cannot sit inside a condition.
    let pass = between(
        run,
        "while running.load(Ordering::Relaxed) {\n",
        "let io_cap = capture.io_i16()?;",
    );
    assert_eq!(
        flat(pass),
        "whilerunning.load(Ordering::Relaxed){\
         letis_muted=muted.load(Ordering::Relaxed);\
         receiver.check()?;",
        "checked on every pass"
    );
    assert!(
        !code.contains("thread::spawn"),
        "no detached thread in the intercom loop"
    );
}

/// What the limit does is tested in `src/intercom/receiver.rs`. But a limit that is too big only
/// matters when packets arrive faster than `start` reads them, which no test can force on every
/// machine. So this pins the exact limit that `start` passes.
#[test]
fn the_start_discards_up_to_the_declared_limit_1539() {
    let code = flat(&code_of(RECEIVER));
    only(&code, "constMAX_DISCARDED_PACKETS:usize=4096;");
    only(
        &code,
        "letSelf{socket,port}=self;\
         letdiscarded=discard_queued(&socket,MAX_DISCARDED_PACKETS).map_err(",
    );
    // The declaration and the one call: nothing else can shadow or change the limit.
    assert_eq!(code.matches("MAX_DISCARDED_PACKETS").count(), 2);
    assert_eq!(code.matches("discard_queued(").count(), 2);
    only(
        &code,
        "fndiscard_queued(socket:&UdpSocket,limit:usize)->std::io::Result<usize>{",
    );
    only(&code, "for_in0..limit{matchsocket.recv_from(");
}

/// cam5's headset card shares a USB controller with the video grabber, so a taken port must never
/// open, close or re-open the card, however often the run is retried.
#[test]
fn a_taken_port_never_touches_the_headset_card_1539() {
    let code = code();
    let run = one_run(&code);
    let body = &run[only(run, ") -> Result<()> {\n") + ") -> Result<()> {\n".len()..];
    let bind = only(body, BIND);
    for open in [
        "match open_alsa_capture() {",
        "match open_alsa_playback() {",
    ] {
        assert!(bind < only(body, open), "bound before: {open}");
    }
    assert_eq!(body[..bind].trim(), "", "the bind is the first statement");

    let retry_loop = between(&code, "pub fn run_intercom(", "fn run_intercom_inner(");
    for alsa in ["open_alsa", "PCM"] {
        assert!(!retry_loop.contains(alsa), "no card outside a run: {alsa}");
    }
}

/// A target name that does not resolve ends the run and is retried every 2 s, so it must not touch
/// the headset card either.
#[test]
fn a_failed_sender_never_touches_the_headset_card_1539() {
    let code = code();
    let run = one_run(&code);
    let connect = "vban_socket = connect_vban_sender(&config.target_host, &config.stream_name)?;\n";
    let connected = only(run, connect);
    for open in [
        "match open_alsa_capture() {",
        "match open_alsa_playback() {",
    ] {
        assert!(connected < only(run, open), "connected before: {open}");
    }
    let between_both = run[only(run, BIND) + BIND.len()..connected].trim();
    assert!(
        ["let", "let mut"].contains(&between_both),
        "right after the bind, not: {between_both}"
    );

    // The lookup and the connect themselves, and their errors.
    let setup = between(&code, "fn connect_vban_sender(", "\n}\n");
    assert!(!setup.contains("alsa") && !setup.contains("PCM"), "{setup}");
    only(setup, "socket.connect(&target_addr)?;\n");
}

/// A run can wait for a missing card for hours. The target is looked up again after such a wait,
/// and that must not be able to end the run, which would close the card it just opened.
#[test]
fn the_sender_is_renewed_after_a_wait_for_the_card_1539() {
    let code = code();
    let run = one_run(&code);
    let opened = only(run, "let mut playback = loop {\n");
    let renewal = between(run, "if waited_for_card {\n", "}\n");
    let renewed = only(run, "if waited_for_card {\n");
    let started = only(run, "let mut receiver = receive_socket.start(");
    assert!(opened < renewed && renewed < started);
    assert_eq!(
        flat(renewal),
        "ifwaited_for_card{vban_socket=\
         renew_vban_sender(vban_socket,&config.target_host,&config.stream_name);"
    );

    only(run, "let mut waited_for_card = false;\n");
    for card in ["let capture = loop {\n", "let mut playback = loop {\n"] {
        let wait = between(run, card, "std::thread::sleep(");
        only(wait, "waited_for_card = true;\n");
    }
}

#[test]
fn the_watch_outlives_a_run_and_sees_every_status_window_1539() {
    let code = code();
    let run = one_run(&code);
    let retry_loop = between(&code, "pub fn run_intercom(", "fn run_intercom_inner(");
    let created = only(retry_loop, "let mut receive_watch = ReceiveWatch::new();\n");
    let looped = only(retry_loop, "while running.load(Ordering::Relaxed) {\n");
    assert!(created < looped, "one watch for all runs");
    only(&code, "ReceiveWatch::new()");

    // Before the capture watchdog, which can end the run in the same window.
    let observed = only(run, "receive_watch.observe(received - last_received)");
    let status_line = only(run, "\"Intercom: recv {:.1} pkt/s");
    let watchdog = only(run, "\"Capture stalled!");
    assert!(status_line < observed && observed < watchdog);

    let logged = between(&run[status_line..], "log_receive_event(", ";");
    only(logged, "receive_watch.observe(received - last_received)");

    // After every return of a run, with that run's own count.
    let each_run = &retry_loop[looped..];
    let steps = [
        "let frames_received = Arc::new(AtomicU64::new(0));\n",
        "let result = run_intercom_inner(",
        "Arc::clone(&frames_received),\n",
        "let run_total = frames_received.load(Ordering::Relaxed);\n",
        "log_receive_event(receive_watch.end_run(run_total), &config.stream_name);\n",
        "match result {\n",
    ]
    .map(|step| only(each_run, step));
    assert!(steps.is_sorted(), "in this order: {steps:?}");

    let stopped = between(&code, "Some(ReceiveEvent::Stopped) =>", "),");
    assert!(stopped.contains("tracing::warn!("));
    let returned = between(&code, "Some(ReceiveEvent::Returned) =>", "),");
    assert!(returned.contains("tracing::info!("));
}

#[test]
fn the_status_line_is_unchanged_1539() {
    let code = code();
    let report = between(
        one_run(&code),
        "if last_report.elapsed() >= report_interval {",
        "report_consumed = 0;",
    );
    let line = &report[only(report, "tracing::info!(")..];
    only(
        line,
        "\"Intercom: recv {:.1} pkt/s, send {:.1} pkt/s, capture {:.0} samp/s, playback {} samp/s, playback_reopens {}, playback_refused {}\"",
    );
}
