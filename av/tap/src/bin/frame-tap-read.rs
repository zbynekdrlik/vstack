//! `frame-tap-read [--socket PATH] [--seconds N]`: attach to the frame tap and print once a second
//! what arrives. The check of the tap on a box without autofocus, and the reader process the
//! tests kill and stop. Only what it prints is its output; it changes nothing.

#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use frame_tap::{monotonic_ns, TapError, TapReader, DEFAULT_SOCKET};
    use std::io::Write;
    use std::time::{Duration, Instant};

    let (mut socket, mut seconds) = (DEFAULT_SOCKET.to_string(), u64::MAX);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let value = args.next().ok_or(format!("{a} needs a value"))?;
        match a.as_str() {
            "--socket" => socket = value,
            "--seconds" => seconds = value.parse()?,
            _ => return Err(format!("unknown argument {a}").into()),
        }
    }
    let mut tap = TapReader::connect(&socket)?;
    let (w, h) = (tap.width(), tap.height());
    let mut out = std::io::stdout().lock();
    writeln!(out, "attached {w}x{h}")?;
    out.flush()?;
    let mut luma = vec![0; w * h];
    let mut last_seq = None;
    for _ in 0..seconds {
        let (mut frames, mut missed, mut repeats, mut torn) = (0u32, 0, 0, 0);
        // microseconds: first USB packet to the tap, the tap to this process, the copy out of it
        let (mut to_tap, mut to_us, mut copy) = (Vec::new(), Vec::new(), Vec::new());
        let end = Instant::now() + Duration::from_secs(1);
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            let Some(f) = tap.next(left)? else { break };
            let woken = monotonic_ns();
            let i = *f.info();
            frames += 1;
            missed += last_seq.map_or(0, |l| i.frame_seq - l - 1);
            last_seq = Some(i.frame_seq);
            repeats += u32::from(i.repeat);
            to_tap.push(i.publish_mono_ns.saturating_sub(i.capture_mono_ns) / 1000);
            to_us.push(woken.saturating_sub(i.publish_mono_ns) / 1000);
            match f.copy_rect(0, 0, w, h, &mut luma) {
                Ok(()) => copy.push((monotonic_ns() - woken) / 1000),
                Err(TapError::Overwritten) => torn += 1,
                Err(e) => return Err(e.into()),
            }
        }
        let show = |v: &[u64]| {
            let n = v.len().max(1) as u64;
            let max = v.iter().max().copied().unwrap_or(0);
            format!("{}/{max}", v.iter().sum::<u64>() / n)
        };
        writeln!(
            out,
            "frames={frames} missed={missed} repeats={repeats} overwritten={torn} \
             capture_to_tap_us_avg/max={} tap_to_reader_us_avg/max={} copy_us_avg/max={}",
            show(&to_tap),
            show(&to_us),
            show(&copy)
        )?;
        out.flush()?;
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("the frame tap is Linux only");
    std::process::exit(2);
}
