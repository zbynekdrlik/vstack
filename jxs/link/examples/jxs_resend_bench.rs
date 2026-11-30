//! vstack#38: the resend sweep. Every scenario runs the real sender and receiver at 1080p 8 bpp
//! through a lossy loopback relay (`camera_box_jxs::jxs_resend_bench`) and prints one row.
//! The decode speed is this machine's, not a stream box's.

#[cfg(target_os = "linux")]
fn main() {
    use camera_box_jxs::jxs_resend_bench::{run, Scenario};

    let mut rows: Vec<(String, Scenario)> = Vec::new();
    for hold in [0u32, 10, 20, 33] {
        for burst in [1usize, 5, 20, 40, 64, 80, 128, 200] {
            rows.push((format!("burst {burst}"), Scenario::new(hold, burst)));
        }
        for (frames_hit, burst) in [(2usize, 20usize), (3, 20), (2, 64)] {
            let mut s = Scenario::new(hold, burst);
            s.frames_hit = frames_hit;
            rows.push((format!("{frames_hit} frames x {burst}"), s));
        }
        let mut s = Scenario::new(hold, 20);
        s.at = 1500;
        rows.push(("tail 20 (from dgram 1500)".to_string(), s));
        let mut s = Scenario::new(hold, 20);
        s.drop_requests = 1;
        rows.push(("burst 20, 1st request lost".to_string(), s));
        let mut s = Scenario::new(hold, 20);
        s.drop_resends = 5;
        rows.push(("burst 20, 5 resends lost".to_string(), s));
    }
    println!(
        "R_ms | case | hit | whole | too_late | asked | recovered | resent | capped | missed | clean_damaged | dropped_busy | clean_p50/max_ms | hit_p99/max_ms"
    );
    for (name, s) in rows {
        match run(s, 20 + s.every * s.events + 10) {
            Ok(o) => {
                let h = o.hold.unwrap_or_default();
                println!(
                    "{} | {name} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {:.1}/{:.1} | {:.1}/{:.1}",
                    s.hold_ms,
                    o.hit_frames,
                    o.hit_whole,
                    h.too_late,
                    h.asked_datagrams + h.asked_slices,
                    h.recovered,
                    o.resent,
                    o.resend_capped,
                    o.resend_missed,
                    o.clean_damaged,
                    o.dropped_busy,
                    o.clean_p50_ms,
                    o.clean_max_ms,
                    o.hit_p99_ms,
                    o.hit_max_ms,
                );
            }
            Err(e) => println!("{} | {name} | error: {e}", s.hold_ms),
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {}
