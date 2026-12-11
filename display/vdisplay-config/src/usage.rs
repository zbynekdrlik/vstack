//! The page's usage log (vstack#66, fleet rule airuleset#1450: every control of a UI is recorded
//! from the day it ships, and a control is added or removed on that data). Everything here is
//! pure and shared by the two sides:
//!
//! - **The wire.** The page POSTs a batch `{"events": [{ts_ms, page, control, kind}]}`
//!   ([`UsageBatch`]) to [`INGEST_PATH`]. The service reads it only through [`parse_batch`] (a
//!   typed parse, then [`check_batch`], every stamp capped at the service's clock); anything else
//!   is refused whole with [`BATCH_REFUSAL`].
//! - **The page's rules.** Whether this browser records at all ([`excluded`]), which element is a
//!   control ([`CONTROL_SELECTOR`]) and its name ([`control_name`]), an event's bounds
//!   ([`UsageEvent::new`]) and the buffer of events not sent yet ([`UsageBuffer`]).
//! - **The store.** [`UsageLog`] keeps, per (page, control, kind), each UTC day's count and first
//!   and last use, [`RETENTION_DAYS`] back, at most [`MAX_CONTROLS`] controls, and answers
//!   [`SUMMARY_PATH`]`?days=N` ([`parse_days`]) with a [`UsageSummary`]. vdisplay has no live
//!   window (it shows whatever it is given), so the summary has no live-use column.

use serde::{Deserialize, Serialize};

/// Where the page sends its batches (POST).
pub const INGEST_PATH: &str = "/api/ui-usage";

/// The summary (GET, `?days=N`, default [`RETENTION_DAYS`]).
pub const SUMMARY_PATH: &str = "/api/ui-usage/summary";

/// The page every event names: vdisplay has one page, and the service serves it at any path, so
/// the browser's own path would let a stray URL take a control slot.
pub const PAGE: &str = "/";

/// The largest POST body the service reads (a full batch is ~60 KiB).
pub const MAX_BODY_BYTES: usize = 256 * 1024;

/// At most this many events in one batch: the service refuses more, and the page sends a buffer
/// that reaches it at once.
pub const MAX_EVENTS: usize = 200;

/// A page or a control is at most this many characters (not bytes).
pub const MAX_TEXT_CHARS: usize = 120;

/// How long the log is kept, in days: a yearly action still shows.
pub const RETENTION_DAYS: u32 = 400;

/// At most this many (page, control, kind) keys are kept: an event naming a new one beyond it is
/// dropped, so made-up ids cannot grow the file without bound (the page has ~20 controls).
pub const MAX_CONTROLS: usize = 256;

/// The page sends what it recorded this often, when it recorded anything.
pub const FLUSH_EVERY_MS: u32 = 10_000;

/// The localStorage key that turns the log off in one browser (any value): for tools that drive
/// the page and are not Playwright.
pub const NO_USAGE_KEY: &str = "vd_no_usage";

/// The elements that are controls: an event on anything else (a click on text) is not recorded.
/// An event inside one (the text of a button) counts for the control around it.
pub const CONTROL_SELECTOR: &str =
    "button, input, select, textarea, a[href], form, summary, [role=button], [data-testid]";

/// One day in ms.
pub const DAY_MS: i64 = 86_400_000;

/// The 400 text of a batch the service does not take (never the body sent).
pub const BATCH_REFUSAL: &str =
    "a usage batch is {\"events\": [{\"ts_ms\", \"page\", \"control\", \
     \"kind\"}]}: at most 200 events, ts_ms not negative, page and control at most 120 \
     characters each, kind click, change or submit";

/// The 400 text of a `days` that is not 1..=400 (never the value sent).
pub const DAYS_REFUSAL: &str = "days must be a whole number from 1 to 400";

/// What the operator did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UsageKind {
    Click,
    Change,
    Submit,
}

impl UsageKind {
    /// Every kind, in the order the page installs its listeners.
    pub const ALL: [UsageKind; 3] = [Self::Click, Self::Change, Self::Submit];

    /// The wire / DOM event name (`click`, `change`, `submit`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Click => "click",
            Self::Change => "change",
            Self::Submit => "submit",
        }
    }
}

/// One recorded use of the page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsageEvent {
    /// When, by the browser's clock (UTC unix ms).
    pub ts_ms: i64,
    /// The page's path (`/`).
    pub page: String,
    /// The control ([`control_name`]).
    pub control: String,
    pub kind: UsageKind,
}

impl UsageEvent {
    /// An event as the page records it: page and control [`clip`]ped, so one long id never makes
    /// the service refuse the whole batch.
    pub fn new(ts_ms: i64, page: &str, control: &str, kind: UsageKind) -> Self {
        Self {
            ts_ms,
            page: clip(page),
            control: clip(control),
            kind,
        }
    }
}

/// One POST of the page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsageBatch {
    pub events: Vec<UsageEvent>,
}

/// `text`'s first [`MAX_TEXT_CHARS`] characters.
pub fn clip(text: &str) -> String {
    text.chars().take(MAX_TEXT_CHARS).collect()
}

fn too_long(text: &str) -> bool {
    text.chars().count() > MAX_TEXT_CHARS
}

/// Whether the service takes `batch`: at most [`MAX_EVENTS`] events, no stamp before 1970, page
/// and control at most [`MAX_TEXT_CHARS`] characters each (the kind is one of three by its type).
pub fn check_batch(batch: &UsageBatch) -> Result<(), &'static str> {
    if batch.events.len() > MAX_EVENTS
        || batch
            .events
            .iter()
            .any(|e| e.ts_ms < 0 || too_long(&e.page) || too_long(&e.control))
    {
        return Err(BATCH_REFUSAL);
    }
    Ok(())
}

/// The service's read of a POST body at `now_ms`, whatever its content type (a
/// `navigator.sendBeacon` string arrives as `text/plain`): the typed batch, checked, each stamp
/// capped at `now_ms`, and an event older than the log keeps ([`RETENTION_DAYS`]) left out. A use
/// cannot come after its arrival (a browser clock running ahead would sit in every summary
/// window), and a backdated one would only be pruned again (and could fill every day of every
/// control at once).
pub fn parse_batch(body: &[u8], now_ms: i64) -> Result<UsageBatch, &'static str> {
    let mut batch: UsageBatch = serde_json::from_slice(body).map_err(|_| BATCH_REFUSAL)?;
    check_batch(&batch)?;
    let oldest = first_day(now_ms, RETENTION_DAYS);
    for e in &mut batch.events {
        e.ts_ms = e.ts_ms.min(now_ms);
    }
    batch.events.retain(|e| day_of(e.ts_ms) >= oldest);
    Ok(batch)
}

/// Whether this browser records nothing: an automated session (`navigator.webdriver`, which
/// every Playwright run sets) or a browser carrying the [`NO_USAGE_KEY`] localStorage key.
pub fn excluded(webdriver: bool, no_usage_key: Option<&str>) -> bool {
    webdriver || no_usage_key.is_some()
}

/// A control's name: its `data-testid`, else its `name`, else its tag as `<tag>` (lower case), so
/// a control with no id shows up in the summary as a gap. A blank id counts as none.
pub fn control_name(testid: Option<&str>, name: Option<&str>, tag: &str) -> String {
    let given = |v: Option<&str>| v.filter(|v| !v.trim().is_empty()).map(clip);
    given(testid)
        .or_else(|| given(name))
        .unwrap_or_else(|| clip(&format!("<{}>", tag.to_ascii_lowercase())))
}

/// The page's events not sent yet.
#[derive(Debug, Default)]
pub struct UsageBuffer {
    events: Vec<UsageEvent>,
}

impl UsageBuffer {
    /// Record `event`. A buffer that reaches [`MAX_EVENTS`] is handed back whole, to be sent at
    /// once (nothing is dropped between two flushes).
    pub fn push(&mut self, event: UsageEvent) -> Option<UsageBatch> {
        self.events.push(event);
        if self.events.len() >= MAX_EVENTS {
            return self.take();
        }
        None
    }

    /// The batch to send now: every event recorded since the last one, or none.
    pub fn take(&mut self) -> Option<UsageBatch> {
        if self.events.is_empty() {
            return None;
        }
        Some(UsageBatch {
            events: std::mem::take(&mut self.events),
        })
    }
}

/// One control's use on one UTC day.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DayUse {
    /// Days since 1970-01-01 (UTC).
    pub day: i64,
    pub count: u64,
    pub first_ms: i64,
    pub last_ms: i64,
}

/// One control's days, oldest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlLog {
    pub page: String,
    pub control: String,
    pub kind: UsageKind,
    pub days: Vec<DayUse>,
}

/// The stored log: what the service keeps in its file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsageLog {
    pub controls: Vec<ControlLog>,
    /// Events dropped because they named a new control beyond [`MAX_CONTROLS`], ever: the
    /// summary shows it, so a full key table is never silent.
    #[serde(default)]
    pub dropped: u64,
}

/// What [`UsageLog::record`] did with a batch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Recorded {
    pub recorded: usize,
    /// Events naming a new control beyond [`MAX_CONTROLS`].
    pub dropped: usize,
}

/// The day `ms` falls on (UTC).
pub fn day_of(ms: i64) -> i64 {
    ms.div_euclid(DAY_MS)
}

impl UsageLog {
    /// Add `batch`'s events. An event naming a control not kept yet is dropped once
    /// [`MAX_CONTROLS`] are kept.
    pub fn record(&mut self, batch: &UsageBatch) -> Recorded {
        let mut out = Recorded::default();
        for e in &batch.events {
            let found = self
                .controls
                .iter()
                .position(|c| c.page == e.page && c.control == e.control && c.kind == e.kind);
            let idx = match found {
                Some(i) => i,
                None if self.controls.len() >= MAX_CONTROLS => {
                    out.dropped += 1;
                    continue;
                }
                None => {
                    self.controls.push(ControlLog {
                        page: e.page.clone(),
                        control: e.control.clone(),
                        kind: e.kind,
                        days: Vec::new(),
                    });
                    self.controls.len() - 1
                }
            };
            add_use(&mut self.controls[idx].days, e.ts_ms);
            out.recorded += 1;
        }
        self.dropped += out.dropped as u64;
        out
    }

    /// Forget every day older than [`RETENTION_DAYS`] before `now_ms` (today counts as one), and
    /// a control left with none.
    pub fn prune(&mut self, now_ms: i64) {
        let oldest = first_day(now_ms, RETENTION_DAYS);
        for c in &mut self.controls {
            c.days.retain(|d| d.day >= oldest);
        }
        self.controls.retain(|c| !c.days.is_empty());
    }

    /// The use of every control over the last `days` days up to `now_ms` (today counts as one):
    /// most used first, then by page, control and kind.
    pub fn summary(&self, now_ms: i64, days: u32) -> UsageSummary {
        let from_day = first_day(now_ms, days);
        let mut controls: Vec<UsageRow> = self
            .controls
            .iter()
            .filter_map(|c| {
                let used: Vec<&DayUse> = c.days.iter().filter(|d| d.day >= from_day).collect();
                if used.is_empty() {
                    return None;
                }
                Some(UsageRow {
                    page: c.page.clone(),
                    control: c.control.clone(),
                    kind: c.kind,
                    count: used.iter().map(|d| d.count).sum(),
                    days_used: used.len() as u32,
                    first_ms: used.iter().map(|d| d.first_ms).min().unwrap_or_default(),
                    last_ms: used.iter().map(|d| d.last_ms).max().unwrap_or_default(),
                })
            })
            .collect();
        controls.sort_by(|a, b| {
            b.count
                .cmp(&a.count)
                .then_with(|| (&a.page, &a.control, a.kind).cmp(&(&b.page, &b.control, b.kind)))
        });
        UsageSummary {
            days,
            from_ms: from_day * DAY_MS,
            to_ms: now_ms,
            controls,
            dropped: self.dropped,
        }
    }
}

/// The first day of a window of `days` days ending today (`now_ms`'s day).
fn first_day(now_ms: i64, days: u32) -> i64 {
    day_of(now_ms) - i64::from(days) + 1
}

/// Count a use at `ts_ms` in `days` (kept oldest first).
fn add_use(days: &mut Vec<DayUse>, ts_ms: i64) {
    let day = day_of(ts_ms);
    match days.binary_search_by_key(&day, |d| d.day) {
        Ok(i) => {
            let d = &mut days[i];
            d.count += 1;
            d.first_ms = d.first_ms.min(ts_ms);
            d.last_ms = d.last_ms.max(ts_ms);
        }
        Err(i) => days.insert(
            i,
            DayUse {
                day,
                count: 1,
                first_ms: ts_ms,
                last_ms: ts_ms,
            },
        ),
    }
}

/// `GET` [`SUMMARY_PATH`]'s `days`: absent = [`RETENTION_DAYS`], else a whole number from 1 to
/// [`RETENTION_DAYS`].
pub fn parse_days(days: Option<&str>) -> Result<u32, &'static str> {
    let Some(text) = days else {
        return Ok(RETENTION_DAYS);
    };
    // digits only: `u32::from_str` would also take "+5"
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(DAYS_REFUSAL);
    }
    match text.parse::<u32>() {
        Ok(n) if (1..=RETENTION_DAYS).contains(&n) => Ok(n),
        _ => Err(DAYS_REFUSAL),
    }
}

/// One control's use in a summary window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageRow {
    pub page: String,
    pub control: String,
    pub kind: UsageKind,
    pub count: u64,
    /// The UTC days with a use.
    pub days_used: u32,
    pub first_ms: i64,
    pub last_ms: i64,
}

/// `GET` [`SUMMARY_PATH`]'s answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageSummary {
    pub days: u32,
    /// The window: from the start of its first UTC day to the service's now.
    pub from_ms: i64,
    pub to_ms: i64,
    pub controls: Vec<UsageRow>,
    /// Events ever dropped for the control bound ([`UsageLog::dropped`]), not per window.
    pub dropped: u64,
}

#[cfg(test)]
#[path = "usage_tests.rs"]
mod tests;
