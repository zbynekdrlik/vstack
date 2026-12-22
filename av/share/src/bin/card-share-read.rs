//! `card-share-read NAME [--base DIR] [--seconds N]`: connect to a share and print once a second
//! what is offered. The check of a share on a box, and the reader process the tests kill and stop.
//! It reads the header only and never touches the card. When the writer goes it prints a last line
//! and ends.

#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use card_share::{ShareError, ShareName, ShareReader, DEFAULT_BASE};
    use std::io::Write;
    use std::time::{Duration, Instant};

    let mut args = std::env::args().skip(1);
    let name = args
        .next()
        .ok_or("card-share-read NAME [--base DIR] [--seconds N]")?;
    let (mut base, mut seconds) = (DEFAULT_BASE.to_string(), u64::MAX);
    while let Some(a) = args.next() {
        let value = args.next().ok_or(format!("{a} needs a value"))?;
        match a.as_str() {
            "--base" => base = value,
            "--seconds" => seconds = value.parse()?,
            _ => return Err(format!("unknown argument {a}").into()),
        }
    }
    let mut share = ShareReader::connect(&ShareName::under(base, &name)?)?;
    let mut out = std::io::stdout().lock();
    let s = *share.spec();
    writeln!(
        out,
        "connected {}x{} {:?} slots={}",
        s.width, s.height, s.format, s.slots
    )?;
    out.flush()?;
    let mut last = None;
    for _ in 0..seconds {
        let (mut pictures, mut missed, mut closed) = (0u64, 0, false);
        let end = Instant::now() + Duration::from_secs(1);
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match share.wait(left) {
                Ok(_) => {}
                Err(ShareError::Closed) => closed = true,
                Err(e) => return Err(e.into()),
            }
            if let Some(p) = share.newest().filter(|p| Some(p.number) != last) {
                pictures += 1;
                missed += last.map_or(0, |l| p.number - l - 1);
                last = Some(p.number);
            }
            if closed {
                break;
            }
        }
        let newest = last.unwrap_or(0);
        writeln!(out, "pictures={pictures} missed={missed} newest={newest}")?;
        if closed {
            writeln!(out, "closed")?;
            break;
        }
        out.flush()?;
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("a card share is Linux only");
    std::process::exit(2);
}
