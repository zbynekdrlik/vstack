//! Receives sources as a program that draws 60 pictures a second does, and says each second what came and
//! how long the drawing was held up:
//!
//! `cargo run --release -p ndi-in --example watch -- SECONDS LIBRARY "COMPUTER (source)" …`

use ndi_in::gpu_card::{Card, wgpu};
use ndi_in::{Line, Live, Receiver, Seen, Size, Sources, start};
use std::path::Path;
use std::time::{Duration, Instant};

const PICTURE: Duration = Duration::from_nanos(16_666_667);

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let seconds: u64 = args.next().ok_or("for how many seconds?")?.parse()?;
    let library = args.next().ok_or("with which library?")?;
    let names: Vec<String> = args.collect();
    let card = Card::with(wgpu::Features::empty())?;
    let (ndi, version) = start(Some(Path::new(&library)))?;
    println!("{} and {version}", card.name);
    let sources = Sources::look(&ndi)?;
    let mut receiver = Receiver::new(&card, &ndi);
    let follow = |name: &String| receiver.follow(name);
    let mut lives: Vec<Live> = names.iter().map(follow).collect::<Result<_, _>>()?;
    let mut counts = vec![[0; 4]; lives.len()];
    let (mut worst, mut all) = (Duration::ZERO, Duration::ZERO);
    let begin = Instant::now();
    for drawing in 1..=seconds as u32 * 60 {
        let start = Instant::now();
        for (live, count) in lives.iter_mut().zip(&mut counts) {
            count[match live.look()? {
                Seen::New => 0,
                Seen::Same => 1,
                Seen::Waiting => 2,
                Seen::Nothing => 3,
            }] += 1;
            live.newest();
        }
        let took = start.elapsed();
        worst = worst.max(took);
        all += took;
        if drawing % 60 == 0 {
            for (live, [new, same, waiting, nothing]) in lives.iter().zip(&mut counts) {
                let name = live.name();
                println!("{name}: {new} new, {same} same, {waiting} waiting, {nothing} nothing");
                [*new, *same, *waiting, *nothing] = [0; 4];
            }
            println!("held up {:?} in the mean, {worst:?} at worst", all / 60);
            (worst, all) = (Duration::ZERO, Duration::ZERO);
        }
        let next = begin + PICTURE * drawing;
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
    }
    println!("there are {:?}", sources.names()?);
    for (live, name) in lives.iter_mut().zip(&names) {
        let size = live.newest().map(|one| [one.width(), one.height()]);
        let mut small = Line::open(&ndi, name, Size::Small)?;
        let end = Instant::now() + Duration::from_secs(3);
        while small.ask()?.is_none() && Instant::now() < end {
            std::thread::sleep(PICTURE);
        }
        let small = small.ask()?.map(|taken| (taken.size(), taken.form()));
        println!("{name}: {size:?}, the small one {small:?}");
    }
    let begin = Instant::now();
    drop(lives);
    let let_go = begin.elapsed();
    drop(receiver);
    println!("let go in {let_go:?}, ended after {:?}", begin.elapsed());
    Ok(())
}
