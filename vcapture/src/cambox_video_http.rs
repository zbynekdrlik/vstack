//! Issue 1540 slice 2 -- the HTTP endpoint of the cambox video counters
//! (`GET :8896/video.json`, [`crate::cambox_video_stats`]).
//!
//! A plain std `TcpListener` on its own thread: the endpoint is one GET every 5-10 s and a
//! rare PUT from dcontroller, so no HTTP framework or async runtime enters the appliance process. One
//! connection is served at a time, so each one has ONE deadline of [`CONNECTION_DEADLINE`] for its
//! whole request and the drain after the answer (a client trickling a byte at a time cannot hold
//! the server past it), and at most [`MAX_REQUEST_BYTES`] of request line + headers. A body is read
//! only for a PUT, at most [`MAX_BODY_BYTES`]. GET (or HEAD) of [`crate::cambox_video_stats::PATH`] = 200 `application/json`;
//! another path = 404; another method = 405; an oversize, timed-out or unparsable request = 400.
//! The thread runs at SCHED_OTHER; the capture path never waits on it: it reads atomics, and a new
//! config reaches the JPEG XS link through a slot the capture only tries ([`crate::jxs_switch`]).
//!
//! It listens on every interface without authentication: the rig LAN is the only network a
//! cambox is on. A client can change two things: the config (`PUT /api/config`, vstack#126,
//! [`crate::config_api`]) and the camera's on/off (`PUT /api/state`, vstack#134,
//! [`crate::capture_power`]), each change logged with its caller.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

/// The longest request line + headers a request may send.
pub const MAX_REQUEST_BYTES: usize = 4096;

/// How long one connection may take: its request, the answer and the drain after it.
pub const CONNECTION_DEADLINE: Duration = Duration::from_secs(2);

/// The longest body a PUT may send.
pub const MAX_BODY_BYTES: usize = 16 * 1024;

/// The answer to one request: status code, reason, body (empty body = none, else JSON).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub reason: &'static str,
    pub body: String,
    /// The `ETag` header.
    pub etag: Option<String>,
}

impl Response {
    pub fn json(status: u16, reason: &'static str, body: String) -> Self {
        Self {
            status,
            reason,
            body,
            etag: None,
        }
    }

    /// The contract's refusal: `{"error": "<text>"}`.
    pub fn error(status: u16, reason: &'static str, text: &str) -> Self {
        Self::json(
            status,
            reason,
            serde_json::json!({ "error": text }).to_string(),
        )
    }
}

/// One parsed request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub method: String,
    /// The target without its query.
    pub path: String,
    /// `If-Match`, repeated lines as one comma list (RFC 9110 5.3).
    pub if_match: Option<String>,
    /// A PUT's body, else empty.
    pub body: String,
    /// The caller for the log: its address and, quoted, its `User-Agent`.
    pub who: String,
}

/// A header's values in `head`, joined by commas; `None` = not sent.
fn header(head: &str, name: &str) -> Option<String> {
    let values: Vec<&str> = head
        .lines()
        .skip(1)
        .filter_map(|l| l.split_once(':'))
        .filter(|(k, _)| k.trim().eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim())
        .collect();
    (!values.is_empty()).then(|| values.join(", "))
}

/// The answer to a request head (`GET /video.json HTTP/1.1 ...`); `render` builds the JSON body
/// only for a matching GET/HEAD. `None` head = an oversize or unreadable request.
pub fn respond(head: Option<&str>, render: impl FnOnce() -> String) -> (Response, bool) {
    route(head, |path| {
        (path == crate::cambox_video_stats::PATH).then(render)
    })
}

/// The answer to a request head, `render` building the body for a path it serves (`None` = 404).
pub fn route(head: Option<&str>, render: impl FnOnce(&str) -> Option<String>) -> (Response, bool) {
    let bad = || Response {
        status: 400,
        reason: "Bad Request",
        ..Response::default()
    };
    let Some(head) = head else {
        return (bad(), false);
    };
    let mut parts = head.lines().next().unwrap_or("").split_whitespace();
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
        return (bad(), false);
    };
    let path = target.split('?').next().unwrap_or(target);
    let head_only = method == "HEAD";
    if method != "GET" && !head_only {
        return (
            Response {
                status: 405,
                reason: "Method Not Allowed",
                body: String::new(),
                etag: None,
            },
            false,
        );
    }
    let Some(body) = render(path) else {
        return (
            Response {
                status: 404,
                reason: "Not Found",
                body: String::new(),
                etag: None,
            },
            false,
        );
    };
    (
        Response {
            status: 200,
            reason: "OK",
            body,
            etag: None,
        },
        head_only,
    )
}

/// One read that ends by `deadline`: `None` once the deadline has passed, the read failed or
/// timed out, or the peer closed.
fn read_by(stream: &mut TcpStream, buf: &mut [u8], deadline: Instant) -> Option<usize> {
    let left = deadline.checked_duration_since(Instant::now())?;
    if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
        return None;
    }
    match stream.read(buf) {
        Ok(0) | Err(_) => None,
        Ok(n) => Some(n),
    }
}

/// Where the head ends: just past its blank line (CRLF or bare LF).
fn head_end(buf: &[u8]) -> Option<usize> {
    let after = |sep: &[u8]| {
        buf.windows(sep.len())
            .position(|w| w == sep)
            .map(|i| i + sep.len())
    };
    match (after(b"\r\n\r\n"), after(b"\n\n")) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// Read the request head (up to the blank line, CRLF or bare LF) by `deadline`, with the bytes
/// that came after it; `None` when it grows past [`MAX_REQUEST_BYTES`], misses the deadline, or
/// the client closes before the blank line.
fn read_head(stream: &mut TcpStream, deadline: Instant) -> Option<(String, Vec<u8>)> {
    let mut buf = Vec::with_capacity(512);
    let mut chunk = [0u8; 512];
    loop {
        if buf.len() > MAX_REQUEST_BYTES {
            return None;
        }
        if let Some(end) = head_end(&buf) {
            let rest = buf.split_off(end);
            return String::from_utf8(buf).ok().map(|head| (head, rest));
        }
        let n = read_by(stream, &mut chunk, deadline)?;
        buf.extend_from_slice(&chunk[..n]);
    }
}

/// Read a PUT's body by `deadline`, its first bytes `body` already read with the head; the answer
/// when it cannot be taken.
fn read_body(
    stream: &mut TcpStream,
    head: &str,
    mut body: Vec<u8>,
    deadline: Instant,
) -> Result<String, Response> {
    let bad = |text: &str| Response::error(400, "Bad Request", text);
    let Some(length) = header(head, "content-length") else {
        return Err(Response::error(
            411,
            "Length Required",
            "a PUT needs a Content-Length",
        ));
    };
    let Ok(length) = length.parse::<usize>() else {
        return Err(bad("Content-Length is not a number"));
    };
    if length > MAX_BODY_BYTES {
        return Err(Response::error(
            413,
            "Content Too Large",
            &format!("the body is over {MAX_BODY_BYTES} bytes"),
        ));
    }
    let mut chunk = [0u8; 512];
    while body.len() < length {
        let Some(n) = read_by(stream, &mut chunk, deadline) else {
            return Err(bad("the body ended before its Content-Length"));
        };
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(length);
    String::from_utf8(body).map_err(|_| bad("the body is not UTF-8"))
}

/// The caller as the log names it. The client writes its own name: quoted, escaped and cut, so it
/// never passes for another field of the line.
fn caller(stream: &TcpStream, head: &str) -> String {
    let addr = stream
        .peer_addr()
        .map_or_else(|_| "unknown peer".to_string(), |a| a.to_string());
    match header(head, "user-agent") {
        Some(agent) => format!("{addr} {:?}", agent.chars().take(80).collect::<String>()),
        None => addr,
    }
}

/// What a request the read-only documents do not cover is answered with (`None` = theirs).
type Answer<'a> = &'a dyn Fn(&Request) -> Option<Response>;

/// The request of `head` as [`Answer`] takes it, a PUT's body read from `stream`.
fn request(
    stream: &mut TcpStream,
    head: &str,
    rest: Vec<u8>,
    deadline: Instant,
) -> Option<Result<Request, Response>> {
    let mut parts = head.lines().next()?.split_whitespace();
    let (method, target) = (parts.next()?, parts.next()?);
    let body = match method {
        "PUT" => match read_body(stream, head, rest, deadline) {
            Ok(b) => b,
            Err(r) => return Some(Err(r)),
        },
        _ => String::new(),
    };
    Some(Ok(Request {
        method: method.to_string(),
        path: target.split('?').next().unwrap_or(target).to_string(),
        if_match: header(head, "if-match"),
        body,
        who: caller(stream, head),
    }))
}

fn serve_one(
    mut stream: TcpStream,
    render: &dyn Fn(&str) -> Option<String>,
    answer: Answer,
) -> std::io::Result<()> {
    let deadline = Instant::now() + CONNECTION_DEADLINE;
    stream.set_write_timeout(Some(CONNECTION_DEADLINE))?;
    let read = read_head(&mut stream, deadline);
    let own = match &read {
        Some((head, rest)) => match request(&mut stream, head, rest.clone(), deadline) {
            Some(Ok(req)) => answer(&req).map(|r| (r, req.method == "HEAD")),
            Some(Err(r)) => Some((r, false)),
            None => None,
        },
        None => None,
    };
    let (r, head_only) =
        own.unwrap_or_else(|| route(read.as_ref().map(|(head, _)| head.as_str()), render));
    let content_type = if r.body.is_empty() {
        "text/plain"
    } else {
        "application/json"
    };
    let etag = r
        .etag
        .as_ref()
        .map_or_else(String::new, |t| format!("ETag: {t}\r\n"));
    let mut out = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n{etag}Cache-Control: no-store\r\nConnection: close\r\n\r\n",
        r.status,
        r.reason,
        r.body.len()
    );
    if !head_only {
        out.push_str(&r.body);
    }
    stream.write_all(out.as_bytes())?;
    stream.flush()?;
    // Close politely: a client still sending (an oversize request) would otherwise get a TCP
    // reset instead of the answer. The drain ends with the connection's deadline.
    stream.shutdown(std::net::Shutdown::Write)?;
    let mut sink = [0u8; 1024];
    while read_by(&mut stream, &mut sink, deadline).is_some() {}
    Ok(())
}

/// Serve `listener` forever, one connection at a time, `render` building each 200 body. A failed
/// accept or a broken client is logged at debug level and the loop goes on.
pub fn serve(listener: TcpListener, render: impl Fn() -> String) {
    serve_routes(listener, move |path| {
        (path == crate::cambox_video_stats::PATH).then(&render)
    })
}

/// Serve `listener` forever, `render` building the 200 body of each path it serves.
pub fn serve_routes(listener: TcpListener, render: impl Fn(&str) -> Option<String>) {
    serve_api(listener, render, |_| None)
}

/// [`serve_routes`], a request first shown to `answer` (`None` = not its own).
pub fn serve_api(
    listener: TcpListener,
    render: impl Fn(&str) -> Option<String>,
    answer: impl Fn(&Request) -> Option<Response>,
) {
    for conn in listener.incoming() {
        match conn {
            Ok(stream) => {
                if let Err(e) = serve_one(stream, &render, &answer) {
                    tracing::debug!("video stats http: a client failed: {e} (issue 1540)");
                }
            }
            Err(e) => tracing::debug!("video stats http: accept failed: {e} (issue 1540)"),
        }
    }
}

/// Start the endpoint for this node: the port from [`crate::cambox_video_stats::PORT_ENV`]
/// (`0` = off, a bad value = one WARN and the default), each document rendered from a fresh
/// snapshot of `counters` with `read_at` = now, the JPEG XS target `config` runs on and `power`'s state.
#[cfg(target_os = "linux")]
pub fn start_from_env(
    meta: crate::cambox_video_stats::NodeMeta,
    counters: std::sync::Arc<crate::cambox_video_stats::CamboxVideoCounters>,
    config: std::sync::Arc<crate::config_api::ConfigApi>,
    power: std::sync::Arc<crate::capture_power::PowerApi>,
) -> bool {
    use crate::cambox_video_stats as stats;
    let env = std::env::var(stats::PORT_ENV).ok();
    let port = match stats::port_from_env(env.as_deref()) {
        Ok(Some(p)) => p,
        Ok(None) => {
            tracing::info!("video stats http: off ({}=0) (issue 1540)", stats::PORT_ENV);
            return false;
        }
        Err(msg) => {
            tracing::warn!("video stats http: {msg}");
            stats::DEFAULT_PORT
        }
    };
    let (config_api, power_api) = (config.clone(), power.clone());
    let render = std::sync::Arc::new(move |path: &str| {
        let running = config.running();
        let meta = stats::NodeMeta {
            jxs_target: running.config.jxs.target(),
            jxs_target_name: running.config.jxs.machine(),
            ..meta.clone()
        };
        let (state, state_error) = power.now();
        let counted = stats::CounterSnapshot {
            ndi_off: !config.ndi_output(),
            ndi_library: config.ndi_library().now(),
            monitor_library: config.monitor_library().receives(),
            ..counters.snapshot()
        };
        crate::cambox_status::render_route(
            path,
            &meta,
            &counted,
            stats::now_unix_ms(),
            std::path::Path::new(rig_service::MACHINE_FILE),
            Some((running.source(), running.error.as_deref())),
            (state, state_error.as_deref()),
        )
    });
    let read_back = render.clone();
    spawn_api(
        port,
        move |path| render(path),
        move |req| {
            let status = || read_back(crate::cambox_status::PATH).unwrap_or_default();
            config_api.answer(req).or_else(|| {
                let answer = power_api.answer(req, status)?;
                let off = power_api.now().0 == rig_service::PowerState::Off;
                if answer.status == 202 && off {
                    config_api.switched_off();
                }
                Some(answer)
            })
        },
    )
}

/// Bind `0.0.0.0:port` and serve it on a `video-stats-http` thread. A bind or spawn failure is
/// one WARN: the appliance keeps running without the endpoint.
pub fn spawn(port: u16, render: impl Fn() -> String + Send + 'static) -> bool {
    spawn_routes(port, move |path| {
        (path == crate::cambox_video_stats::PATH).then(&render)
    })
}

/// Bind `0.0.0.0:port` and serve every path `render` answers (vstack#91: `/video.json` and
/// `/api/status`) on a `video-stats-http` thread. A bind or spawn failure is one WARN.
pub fn spawn_routes(port: u16, render: impl Fn(&str) -> Option<String> + Send + 'static) -> bool {
    spawn_api(port, render, |_| None)
}

/// [`spawn_routes`] with [`serve_api`]'s `answer`.
pub fn spawn_api(
    port: u16,
    render: impl Fn(&str) -> Option<String> + Send + 'static,
    answer: impl Fn(&Request) -> Option<Response> + Send + 'static,
) -> bool {
    let listener = match TcpListener::bind(("0.0.0.0", port)) {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!(
                "video stats http: cannot listen on :{port}: {e} -- no {} endpoint (issue 1540)",
                crate::cambox_video_stats::PATH
            );
            return false;
        }
    };
    match std::thread::Builder::new()
        .name("video-stats-http".into())
        .spawn(move || serve_api(listener, render, answer))
    {
        Ok(_) => {
            tracing::info!(
                "video stats http: serving GET :{port}{} and {} (issue 1540, vstack#91)",
                crate::cambox_video_stats::PATH,
                crate::cambox_status::PATH
            );
            true
        }
        Err(e) => {
            tracing::warn!("video stats http: thread spawn failed: {e} (issue 1540)");
            false
        }
    }
}
