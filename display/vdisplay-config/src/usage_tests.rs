use super::*;

const T0: i64 = 1_765_400_000_000; // 2025-12-10 21:33:20 UTC
const DAY0: i64 = T0 / DAY_MS;

fn ev(ts_ms: i64, control: &str, kind: UsageKind) -> UsageEvent {
    UsageEvent::new(ts_ms, "/", control, kind)
}

fn batch(events: Vec<UsageEvent>) -> UsageBatch {
    UsageBatch { events }
}

#[test]
fn the_kinds_are_named_as_the_dom_names_them() {
    let names: Vec<&str> = UsageKind::ALL.iter().map(|k| k.as_str()).collect();
    assert_eq!(names, ["click", "change", "submit"]);
    for k in UsageKind::ALL {
        assert_eq!(
            serde_json::to_string(&k).unwrap(),
            format!("\"{}\"", k.as_str())
        );
    }
}

#[test]
fn page_and_control_are_clipped_to_the_bound_in_characters() {
    let long = "ž".repeat(MAX_TEXT_CHARS + 5);
    let e = UsageEvent::new(1, &long, &long, UsageKind::Click);
    assert_eq!(e.page.chars().count(), MAX_TEXT_CHARS);
    assert_eq!(e.control.chars().count(), MAX_TEXT_CHARS);
    assert_eq!(clip("add"), "add");
}

#[test]
fn a_batch_within_the_bounds_is_taken() {
    let at_bound = "x".repeat(MAX_TEXT_CHARS);
    let mut events = vec![UsageEvent {
        ts_ms: 0,
        page: at_bound.clone(),
        control: at_bound,
        kind: UsageKind::Submit,
    }];
    events.resize(MAX_EVENTS, events[0].clone());
    assert_eq!(check_batch(&batch(events)), Ok(()));
    assert_eq!(check_batch(&batch(vec![])), Ok(()));
}

#[test]
fn a_batch_outside_the_bounds_is_refused_whole() {
    let ok = ev(T0, "add", UsageKind::Click);
    assert_eq!(
        check_batch(&batch(vec![ok.clone(); MAX_EVENTS + 1])),
        Err(BATCH_REFUSAL)
    );
    let over = "x".repeat(MAX_TEXT_CHARS + 1);
    for bad in [
        UsageEvent {
            ts_ms: -1,
            ..ok.clone()
        },
        UsageEvent {
            page: over.clone(),
            ..ok.clone()
        },
        UsageEvent {
            control: over.clone(),
            ..ok.clone()
        },
    ] {
        assert_eq!(
            check_batch(&batch(vec![ok.clone(), bad.clone()])),
            Err(BATCH_REFUSAL),
            "{bad:?}"
        );
    }
}

#[test]
fn a_posted_body_is_read_typed_and_its_stamps_capped_at_now() {
    let body = br#"{"events":[{"ts_ms":5,"page":"/","control":"add","kind":"click"},
        {"ts_ms":900,"page":"/","control":"save","kind":"submit"}]}"#;
    let b = parse_batch(body, 100).unwrap();
    assert_eq!(b.events[0].ts_ms, 5, "a stamp before now stays");
    assert_eq!(b.events[1].ts_ms, 100, "a stamp after now is now");
    assert_eq!(b.events[1].kind, UsageKind::Submit);
    for bad in [
        &b"not json"[..],
        br#"{"events":[{"ts_ms":1,"page":"/","control":"a","kind":"hover"}]}"#,
        br#"{"events":[{"ts_ms":1,"page":"/","control":"a","kind":"click","x":1}]}"#,
        br#"{"events":[],"extra":1}"#,
        br#"{"events":[{"ts_ms":-3,"page":"/","control":"a","kind":"click"}]}"#,
    ] {
        assert_eq!(parse_batch(bad, 100), Err(BATCH_REFUSAL));
    }
}

#[test]
fn automation_and_the_opt_out_key_record_nothing() {
    assert!(!excluded(false, None));
    assert!(excluded(true, None));
    assert!(excluded(false, Some("")));
    assert!(excluded(true, Some("1")));
}

#[test]
fn a_control_is_named_by_its_test_id_then_its_name_then_its_tag() {
    assert_eq!(control_name(Some("config"), Some("cpus"), "FORM"), "config");
    assert_eq!(control_name(None, Some("cpus"), "INPUT"), "cpus");
    assert_eq!(control_name(Some(" "), Some("cpus"), "INPUT"), "cpus");
    assert_eq!(control_name(Some(""), Some(""), "BUTTON"), "<button>");
    assert_eq!(control_name(None, None, "Select"), "<select>");
    let long = "y".repeat(MAX_TEXT_CHARS * 2);
    assert_eq!(
        control_name(None, Some(&long), "INPUT").chars().count(),
        MAX_TEXT_CHARS
    );
    assert_eq!(
        control_name(None, None, &long).chars().count(),
        MAX_TEXT_CHARS
    );
}

#[test]
fn the_buffer_hands_back_its_events_once_and_at_the_bound_at_once() {
    let mut buf = UsageBuffer::default();
    assert_eq!(buf.take(), None, "nothing recorded, nothing to send");
    for i in 0..MAX_EVENTS - 1 {
        assert_eq!(buf.push(ev(i as i64, "add", UsageKind::Click)), None);
    }
    let full = buf
        .push(ev(9, "add", UsageKind::Click))
        .expect("the 200th event sends the buffer");
    assert_eq!(full.events.len(), MAX_EVENTS);
    assert_eq!(buf.take(), None, "the buffer is empty after a send");
    buf.push(ev(1, "save", UsageKind::Submit));
    assert_eq!(buf.take().unwrap().events.len(), 1);
    assert_eq!(buf.take(), None);
}

#[test]
fn days_are_utc_days_negative_stamps_included() {
    assert_eq!(day_of(0), 0);
    assert_eq!(day_of(DAY_MS - 1), 0);
    assert_eq!(day_of(DAY_MS), 1);
    assert_eq!(day_of(-1), -1);
}

#[test]
fn uses_are_counted_per_control_per_day_with_first_and_last() {
    let mut log = UsageLog::default();
    let r = log.record(&batch(vec![
        ev(T0 + 50, "add", UsageKind::Click),
        ev(T0 + 10, "add", UsageKind::Click),
        ev(T0 + 90, "add", UsageKind::Click),
        ev(T0 - DAY_MS, "add", UsageKind::Click),
        ev(T0 + 20, "add", UsageKind::Change),
        ev(T0 + 30, "remove", UsageKind::Click),
    ]));
    assert_eq!(
        r,
        Recorded {
            recorded: 6,
            dropped: 0
        }
    );
    assert_eq!(log.controls.len(), 3, "add/click, add/change, remove/click");
    let add = &log.controls[0];
    assert_eq!((add.control.as_str(), add.kind), ("add", UsageKind::Click));
    assert_eq!(
        add.days,
        vec![
            DayUse {
                day: DAY0 - 1,
                count: 1,
                first_ms: T0 - DAY_MS,
                last_ms: T0 - DAY_MS
            },
            DayUse {
                day: DAY0,
                count: 3,
                first_ms: T0 + 10,
                last_ms: T0 + 90
            },
        ],
        "days oldest first, an earlier day added after a later one"
    );
}

#[test]
fn a_new_control_beyond_the_bound_is_dropped_a_kept_one_still_counts() {
    let mut log = UsageLog::default();
    let many: Vec<UsageEvent> = (0..MAX_CONTROLS)
        .map(|i| ev(T0, &format!("c{i}"), UsageKind::Click))
        .collect();
    assert_eq!(log.record(&batch(many)).recorded, MAX_CONTROLS);
    let r = log.record(&batch(vec![
        ev(T0, "one-too-many", UsageKind::Click),
        ev(T0, "c0", UsageKind::Click),
        ev(T0, "c0", UsageKind::Change),
    ]));
    assert_eq!(
        r,
        Recorded {
            recorded: 1,
            dropped: 2
        }
    );
    assert_eq!(log.controls.len(), MAX_CONTROLS);
    assert_eq!(log.controls[0].days[0].count, 2);
}

#[test]
fn pruning_keeps_exactly_the_retention_days_and_drops_empty_controls() {
    let mut log = UsageLog::default();
    let oldest_kept = T0 - (i64::from(RETENTION_DAYS) - 1) * DAY_MS;
    log.record(&batch(vec![
        ev(oldest_kept, "kept", UsageKind::Click),
        ev(oldest_kept - DAY_MS, "kept", UsageKind::Click),
        ev(oldest_kept - DAY_MS, "gone", UsageKind::Click),
    ]));
    log.prune(T0);
    assert_eq!(log.controls.len(), 1, "a control with no day left goes");
    assert_eq!(log.controls[0].control, "kept");
    assert_eq!(log.controls[0].days.len(), 1);
    assert_eq!(log.controls[0].days[0].day, day_of(oldest_kept));
}

#[test]
fn the_summary_counts_the_window_most_used_first() {
    let mut log = UsageLog::default();
    log.record(&batch(vec![
        ev(T0 - 2 * DAY_MS, "save", UsageKind::Submit),
        ev(T0 - DAY_MS, "save", UsageKind::Submit),
        ev(T0 - DAY_MS + 7, "save", UsageKind::Submit),
        ev(T0, "save", UsageKind::Submit),
        ev(T0, "bandwidth", UsageKind::Change),
        ev(T0, "add", UsageKind::Click),
        ev(T0 - 5 * DAY_MS, "old", UsageKind::Click),
    ]));
    let s = log.summary(T0, 2);
    assert_eq!(s.days, 2);
    assert_eq!(s.from_ms, (DAY0 - 1) * DAY_MS);
    assert_eq!(s.to_ms, T0);
    let rows: Vec<(&str, u64, u32)> = s
        .controls
        .iter()
        .map(|r| (r.control.as_str(), r.count, r.days_used))
        .collect();
    assert_eq!(
        rows,
        [("save", 3, 2), ("add", 1, 1), ("bandwidth", 1, 1)],
        "the window's two days only; ties by name"
    );
    assert_eq!(s.controls[0].first_ms, T0 - DAY_MS);
    assert_eq!(s.controls[0].last_ms, T0);
    assert_eq!(s.controls[0].kind, UsageKind::Submit);
    assert_eq!(s.controls[0].page, "/");
    let all = log.summary(T0, RETENTION_DAYS);
    assert_eq!(all.controls.len(), 4);
    assert_eq!(all.controls[0].count, 4);
    assert_eq!(all.controls[0].first_ms, T0 - 2 * DAY_MS);
    let today = log.summary(T0, 1);
    assert_eq!(today.from_ms, DAY0 * DAY_MS);
    assert_eq!(today.controls[0].count, 1);
}

#[test]
fn a_tie_in_count_is_ordered_by_page_then_control_then_kind() {
    let mut log = UsageLog::default();
    log.record(&batch(vec![
        UsageEvent::new(T0, "/b", "a", UsageKind::Click),
        UsageEvent::new(T0, "/a", "z", UsageKind::Change),
        UsageEvent::new(T0, "/a", "z", UsageKind::Click),
        UsageEvent::new(T0, "/a", "y", UsageKind::Submit),
    ]));
    let order: Vec<(String, String, UsageKind)> = log
        .summary(T0, 1)
        .controls
        .into_iter()
        .map(|r| (r.page, r.control, r.kind))
        .collect();
    assert_eq!(
        order,
        [
            ("/a".into(), "y".into(), UsageKind::Submit),
            ("/a".into(), "z".into(), UsageKind::Click),
            ("/a".into(), "z".into(), UsageKind::Change),
            ("/b".into(), "a".into(), UsageKind::Click),
        ]
    );
}

#[test]
fn days_is_a_whole_number_from_one_to_the_retention() {
    assert_eq!(parse_days(None), Ok(RETENTION_DAYS));
    assert_eq!(parse_days(Some("1")), Ok(1));
    assert_eq!(parse_days(Some("400")), Ok(400));
    for bad in ["0", "401", "-1", "+5", "1.5", "", " 7", "seven"] {
        assert_eq!(parse_days(Some(bad)), Err(DAYS_REFUSAL), "{bad}");
    }
}

#[test]
fn the_log_round_trips_through_its_file_form_and_refuses_unknown_keys() {
    let mut log = UsageLog::default();
    log.record(&batch(vec![ev(T0, "add", UsageKind::Click)]));
    let text = serde_json::to_string(&log).unwrap();
    assert_eq!(serde_json::from_str::<UsageLog>(&text).unwrap(), log);
    assert!(serde_json::from_str::<UsageLog>(r#"{"controls":[],"x":1}"#).is_err());
}

#[test]
fn a_posted_event_older_than_the_log_keeps_is_left_out() {
    let oldest_kept = T0 - (i64::from(RETENTION_DAYS) - 1) * DAY_MS;
    let first_ms = day_of(oldest_kept) * DAY_MS;
    let body = format!(
        r#"{{"events":[{{"ts_ms":{},"page":"/","control":"old","kind":"click"}},
            {{"ts_ms":{first_ms},"page":"/","control":"kept","kind":"click"}}]}}"#,
        first_ms - 1
    );
    let b = parse_batch(body.as_bytes(), T0).unwrap();
    let names: Vec<&str> = b.events.iter().map(|e| e.control.as_str()).collect();
    assert_eq!(
        names,
        ["kept"],
        "the first kept day's first ms stays, the ms before goes"
    );
}

#[test]
fn dropped_events_are_counted_in_the_log_and_shown_by_the_summary() {
    let mut log = UsageLog::default();
    let many: Vec<UsageEvent> = (0..MAX_CONTROLS)
        .map(|i| ev(T0, &format!("c{i}"), UsageKind::Click))
        .collect();
    log.record(&batch(many));
    assert_eq!(log.dropped, 0);
    log.record(&batch(vec![ev(T0, "x", UsageKind::Click); 2]));
    log.record(&batch(vec![ev(T0, "y", UsageKind::Click)]));
    assert_eq!(log.dropped, 3, "summed over batches");
    assert_eq!(log.summary(T0, 1).dropped, 3);
    // an older file without the field reads as none dropped
    let old: UsageLog = serde_json::from_str(r#"{"controls":[]}"#).unwrap();
    assert_eq!(old.dropped, 0);
}

#[test]
fn the_e2e_names_the_same_controls_as_the_page() {
    // the E2E's "every control has a name" check must look at what the page records
    let spec = include_str!("../../vdisplay-ui/e2e/page.spec.ts");
    assert!(
        spec.contains(&format!("const CONTROLS = \"{CONTROL_SELECTOR}\";")),
        "page.spec.ts's CONTROLS differs from CONTROL_SELECTOR"
    );
    assert_eq!(PAGE, "/");
    const { assert!(MAX_BODY_BYTES > 60 * 1024 && MAX_BODY_BYTES <= 1024 * 1024) };
}
