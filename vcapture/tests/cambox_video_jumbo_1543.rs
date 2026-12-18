//! Issue 1543: the cambox `:8896/video.json` `jxs` record carries the vstack#58 jumbo state of the
//! JPEG XS link (datagram size in force, off/try/on, ups/downs, the last fallback reason, probes),
//! so the jumbo A/B and the loss pager read it from the node instead of grepping the log.
//! Default features: the counters and the schema mapping.

use camera_box::cambox_video_stats::{
    render_json, CamboxVideoCounters, CounterSnapshot, JxsWindow, NodeMeta, JUMBO_DOWN_REASONS,
    JUMBO_STATES,
};
use camera_box::jxs_link::{DatagramSize, DownReason, JumboCounts, JumboWindow, SendWindow};
use serde_json::Value;

fn meta() -> NodeMeta {
    NodeMeta {
        node: "cam5".into(),
        ndi_name: "CAM5 (usb)".into(),
        jxs_target: Some("10.77.9.202:7000".into()),
        jxs_target_name: None,
        run_start_unix_ms: 1_795_142_950_000,
        run_id: None,
        version: "1.8.26".into(),
    }
}

fn jumbo(permitted: bool, size: DatagramSize, counts: JumboCounts) -> JumboWindow {
    JumboWindow {
        size,
        permitted,
        counts,
    }
}

fn jxs_record(c: &CamboxVideoCounters) -> Value {
    let v = render_json(&meta(), &c.snapshot(), 1_795_143_005_000);
    v["connections"][1].clone()
}

#[test]
fn before_any_window_the_jumbo_keys_read_null_and_zero() {
    let v = render_json(&meta(), &CounterSnapshot::default(), 1_795_143_005_000);
    let jxs = &v["connections"][1];
    assert_eq!(jxs["kind"], "jxs");
    assert_eq!(jxs["datagram"], Value::Null);
    assert_eq!(jxs["jumbo_state"], Value::Null);
    assert_eq!(jxs["jumbo_down_last"], Value::Null);
    assert_eq!(jxs["jumbo_ups"], 0);
    assert_eq!(jxs["jumbo_downs"], 0);
    assert_eq!(jxs["probes_sent"], 0);
    assert_eq!(jxs["probes_answered"], 0);
}

#[test]
fn a_link_without_the_permission_reads_off_at_1472() {
    let c = CamboxVideoCounters::default();
    c.note_jxs_window(
        1,
        &JxsWindow {
            jumbo: jumbo(false, DatagramSize::DEFAULT, JumboCounts::default()),
            ..JxsWindow::default()
        },
    );
    let jxs = jxs_record(&c);
    assert_eq!(jxs["datagram"], 1472);
    assert_eq!(jxs["jumbo_state"], "off");
    assert_eq!(jxs["jumbo_down_last"], Value::Null);
}

#[test]
fn the_jumbo_facts_are_stored_from_the_newest_window_never_summed() {
    let c = CamboxVideoCounters::default();
    // window 1: permitted, the first probe passed -> on 8972
    c.note_jxs_window(
        1,
        &JxsWindow {
            jumbo: jumbo(
                true,
                DatagramSize::JUMBO,
                JumboCounts {
                    probes_sent: 1,
                    probes_answered: 1,
                    ups: 1,
                    ..JumboCounts::default()
                },
            ),
            ..JxsWindow::default()
        },
    );
    let jxs = jxs_record(&c);
    assert_eq!(jxs["datagram"], 8972);
    assert_eq!(jxs["jumbo_state"], "on");
    assert_eq!(jxs["jumbo_ups"], 1);
    assert_eq!(jxs["probes_sent"], 1);
    assert_eq!(jxs["probes_answered"], 1);

    // window 2 (cumulative in vstack): a probe got lost -> back on 1472, permitted = try
    c.note_jxs_window(
        2,
        &JxsWindow {
            jumbo: jumbo(
                true,
                DatagramSize::DEFAULT,
                JumboCounts {
                    probes_sent: 3,
                    probes_answered: 2,
                    ups: 1,
                    downs: 1,
                    down_probe: 1,
                    last_down: Some(DownReason::ProbeLost),
                    ..JumboCounts::default()
                },
            ),
            ..JxsWindow::default()
        },
    );
    let jxs = jxs_record(&c);
    assert_eq!(jxs["datagram"], 1472);
    assert_eq!(jxs["jumbo_state"], "try");
    // stored, not summed: 1 up total, never 2
    assert_eq!(jxs["jumbo_ups"], 1);
    assert_eq!(jxs["jumbo_downs"], 1);
    assert_eq!(jxs["probes_sent"], 3);
    assert_eq!(jxs["probes_answered"], 2);
    assert_eq!(jxs["jumbo_down_last"], "probe-lost");
}

#[test]
fn every_fallback_reason_reads_with_the_vstack_word() {
    for (reason, word) in [
        (DownReason::ProbeLost, "probe-lost"),
        (DownReason::SendRefused, "send-refused"),
        (DownReason::Loss, "loss"),
    ] {
        assert_eq!(reason.to_string(), word, "the vstack display word moved");
        let c = CamboxVideoCounters::default();
        c.note_jxs_window(
            1,
            &JxsWindow {
                jumbo: jumbo(
                    true,
                    DatagramSize::DEFAULT,
                    JumboCounts {
                        downs: 1,
                        last_down: Some(reason),
                        ..JumboCounts::default()
                    },
                ),
                ..JxsWindow::default()
            },
        );
        assert_eq!(jxs_record(&c)["jumbo_down_last"], word);
    }
    assert_eq!(JUMBO_DOWN_REASONS, ["probe-lost", "send-refused", "loss"]);
}

/// The state words are the vstack sender status line's own (`jumbo=off|try|on`), so a reader of
/// the log and of the endpoint sees one vocabulary.
#[test]
fn the_state_words_match_the_vstack_status_line() {
    assert_eq!(JUMBO_STATES, ["off", "try", "on"]);
    for (permitted, size, word) in [
        (false, DatagramSize::DEFAULT, "off"),
        (true, DatagramSize::DEFAULT, "try"),
        (true, DatagramSize::JUMBO, "on"),
    ] {
        let j = jumbo(permitted, size, JumboCounts::default());
        assert!(
            j.text().contains(&format!("jumbo={word} ")),
            "{} vs {word}",
            j.text()
        );
        let c = CamboxVideoCounters::default();
        c.note_jxs_window(
            1,
            &JxsWindow {
                jumbo: j,
                ..JxsWindow::default()
            },
        );
        assert_eq!(jxs_record(&c)["jumbo_state"], word);
    }
}

#[test]
fn a_poll_carries_the_send_windows_jumbo_through() {
    let c = CamboxVideoCounters::default();
    let w = SendWindow {
        frames: 150,
        jumbo: jumbo(
            true,
            DatagramSize::JUMBO,
            JumboCounts {
                probes_sent: 4,
                probes_answered: 4,
                ups: 2,
                downs: 1,
                down_loss: 1,
                last_down: Some(DownReason::Loss),
                ..JumboCounts::default()
            },
        ),
        ..Default::default()
    };
    c.note_jxs_poll(Some((1, w)));
    let s = c.snapshot();
    assert_eq!(s.jxs_datagram, Some(8972));
    assert_eq!(s.jxs_jumbo_state, Some("on"));
    assert_eq!(s.jxs_jumbo_ups, 2);
    assert_eq!(s.jxs_jumbo_downs, 1);
    assert_eq!(s.jxs_jumbo_down_last, Some("loss"));
    assert_eq!(s.jxs_probes_sent, 4);
    assert_eq!(s.jxs_probes_answered, 4);
}
