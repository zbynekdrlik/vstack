//! vstack#139: sound next to the pictures over the real NDI library. One source sends 1080p60
//! pictures from one thread and 100 blocks of stereo sound a second from another; a receiver of
//! this crate takes both. It checks that every sound sample comes back in its place and channel with
//! its level, and that the sender counts its receiver. NDI packs the sound on the way: a sample
//! came back a few thousandths of a percent off (23.12.2026, library 6.3.2).
//!
//! The sender can be nstack's (vstack#154); the receiver is always the NDI library's.
//!
//! `cargo run --release -p av-ndi --example ndi_sound -- [secs] [sdk|nstack]`

use av_capture::capture::FrameRate;
use av_ndi::ndi::{NdiLibrary, NdiReceiver, NdiSendHandle, NdiSender, Received, SentSound};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const NAME: &str = "vstack-139-sound";
const W: u32 = 1920;
const H: u32 = 1080;
const RATE: u32 = 48_000;
const BLOCK: usize = 480;

/// Sample `n` of a channel: a saw over one block, so a sample's neighbours are 0.002 away.
fn sample(n: usize, channel: usize) -> f32 {
    let v = (n % BLOCK + 1) as f32 / 512.0;
    if channel == 0 {
        v
    } else {
        -v
    }
}

/// Whether a received sample is sample `n`: ten times closer than its neighbours.
fn is(got: f32, n: usize, channel: usize) -> bool {
    (got - sample(n, channel)).abs() < 0.0002
}

/// Sends until `stop`, and gives the longest time one block took.
fn send_sound(handle: &NdiSendHandle, stop: &AtomicBool) -> anyhow::Result<Duration> {
    let start = Instant::now();
    let mut worst = Duration::ZERO;
    for block in 0.. {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let due = start + Duration::from_millis(10 * block as u64);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        let first = block * BLOCK;
        let planes: Vec<f32> = (0..2)
            .flat_map(|c| (first..first + BLOCK).map(move |n| sample(n, c)))
            .collect();
        let begun = Instant::now();
        let sent = handle.send_sound(&SentSound {
            sample_rate: RATE,
            channels: 2,
            planes: &planes,
            timecode_100ns: block as i64 * 100_000,
        })?;
        anyhow::ensure!(sent, "sound left out");
        worst = worst.max(begun.elapsed());
    }
    Ok(worst)
}

fn main() -> anyhow::Result<()> {
    let secs: u64 = std::env::args().nth(1).map_or(Ok(10), |a| a.parse())?;
    let rate = FrameRate {
        numerator: 60,
        denominator: 1,
    };
    let library = match std::env::args().nth(2).as_deref() {
        None | Some("sdk") => NdiLibrary::Sdk,
        Some("nstack") => NdiLibrary::Nstack,
        Some(other) => anyhow::bail!("{other}: sdk or nstack"),
    };
    let mut sender = NdiSender::with_library(library, NAME, rate)?;
    println!("on port {:?}", sender.port());
    let handle = sender.handle();
    println!("receivers before: {}", handle.receivers());
    let stop = Arc::new(AtomicBool::new(false));

    let (sound_handle, sound_stop) = (handle.clone(), Arc::clone(&stop));
    let sound = std::thread::spawn(move || send_sound(&sound_handle, &sound_stop));
    let picture_stop = Arc::clone(&stop);
    let pictures = std::thread::spawn(move || -> anyhow::Result<(u64, Duration, NdiSender)> {
        let picture = [128, 80].repeat((W * H) as usize);
        let (start, mut worst) = (Instant::now(), Duration::ZERO);
        let mut n = 0;
        while !picture_stop.load(Ordering::Relaxed) {
            let due = start + Duration::from_nanos(n * 1_000_000_000 / 60);
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            let begun = Instant::now();
            let time = (n * 10_000_000 / 60) as i64;
            let uyvy = v4l::FourCC::new(b"UYVY");
            sender.send_frame_data_with_timecode(&picture, W, H, uyvy, W * 2, time)?;
            worst = worst.max(begun.elapsed());
            n += 1;
        }
        // the sender goes back: dropped here, it would leave out the last sound
        Ok((n, worst, sender))
    });

    let mut receiver = NdiReceiver::connect(NAME, 10)?;
    let (mut seen, mut blocks, mut wrong, mut next) = (0u64, 0u64, 0u64, None);
    let mut counted = 0;
    // the connection takes up to 2 s: the time runs from the first frame
    let mut end = Instant::now() + Duration::from_secs(10);
    let mut connected = false;
    while Instant::now() < end {
        let frame = receiver.capture(100)?;
        if frame.is_some() && !connected {
            connected = true;
            end = Instant::now() + Duration::from_secs(secs);
        }
        match frame {
            Some(Received::Video(_)) => seen += 1,
            Some(Received::Audio(a)) => {
                blocks += 1;
                counted = counted.max(handle.receivers());
                let first = (a.timecode_100ns / 100_000) as usize * BLOCK;
                let good = next.is_none_or(|n| n == first)
                    && (a.sample_rate, a.channels) == (RATE, 2)
                    && a.interleaved_f32
                        .chunks(2)
                        .enumerate()
                        .all(|(i, s)| is(s[0], first + i, 0) && is(s[1], first + i, 1));
                wrong += u64::from(!good);
                next = Some(first + a.samples_per_channel as usize);
            }
            None => {}
        }
    }
    stop.store(true, Ordering::Relaxed);
    let (sent, worst_picture, _sender) = pictures.join().expect("picture thread")?;
    let worst_sound = sound.join().expect("sound thread")?;
    println!("receivers while connected: {counted}");
    println!("sound: {blocks} blocks received, {wrong} wrong or out of order");
    println!("pictures: {sent} sent, {seen} received");
    println!("longest call: sound {worst_sound:?}, picture {worst_picture:?}");
    anyhow::ensure!(counted == 1 && blocks > 0 && wrong == 0, "not as sent");
    Ok(())
}
