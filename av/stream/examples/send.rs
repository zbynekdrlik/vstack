//! Sends a picture that moves, as large as an LED wall of 2580 x 360, and says each second how long
//! the library took for one:
//!
//! ```text
//! cargo run --release -p ndi-stream --example send -- SECONDS NAME PORT [LIBRARY]
//! ```
//!
//! The library is the installed NDI, or the file that is given, with its whole path.

use ndi_stream::{Frame, Outbox, Stream, name};
use std::error::Error;
use std::ops::ControlFlow;
use std::path::Path;
use std::time::{Duration, Instant};

const WIDTH: usize = 2580;
const HEIGHT: usize = 360;
const FPS: u32 = 60;

fn main() -> Result<(), Box<dyn Error>> {
    tracing_subscriber::fmt().init();
    let given: Vec<String> = std::env::args().skip(1).collect();
    let [seconds, source, port, library @ ..] = given.as_slice() else {
        return Err("usage: send SECONDS NAME PORT [LIBRARY]".into());
    };
    let pictures = seconds.parse::<u32>()? * FPS;
    let library = library.first().map(Path::new);
    let stream = Stream::open(source, Some(port.parse()?), FPS, library)?;
    println!("{} with {}", name::in_the_network(source), stream.runtime());

    let mut took = Vec::new();
    let outbox = Outbox::spawn("output", 2, move |rgba: Vec<u8>| {
        let begin = Instant::now();
        let sent = stream.send(Frame {
            width: WIDTH as u32,
            height: HEIGHT as u32,
            stride: WIDTH * 4,
            rgba: &rgba,
            solid: true,
        });
        if let Err(e) = sent {
            println!("{e}");
            return ControlFlow::Break(());
        }
        took.push(begin.elapsed());
        if took.len() == FPS as usize {
            let (all, longest) = (took.iter().sum::<Duration>(), took.iter().max());
            let receivers = stream.receivers();
            println!(
                "{receivers} receive it, {:?} a picture, {longest:?}",
                all / FPS
            );
            took.clear();
        }
        ControlFlow::Continue(())
    })?;
    let start = Instant::now();
    let mut left_out = 0;
    for n in 0..pictures {
        let due = start + Duration::from_secs(1) * n / FPS;
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        let points = (0..WIDTH * HEIGHT).flat_map(|i| {
            let (x, y) = (i % WIDTH + n as usize * 4, i / WIDTH);
            [x as u8, y as u8, ((x / 8) ^ (y / 8)) as u8, 255]
        });
        left_out += u32::from(outbox.offer(points.collect()).is_err());
    }
    drop(outbox);
    println!("{left_out} of {pictures} pictures were left out");
    Ok(())
}
