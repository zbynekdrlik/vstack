//! The other programs of the card's tests.
//!
//! `writer NAME BASE FORMAT WIDTH HEIGHT SLOTS HOW`: draw until the standard input closes or this
//! is killed. HOW is `plain` (as fast as the card goes), `60` (60 a second), `pattern` (five
//! pictures, then wait), `blocked` or `late` (three good pictures and one the card does not finish,
//! then wait). It prints `up` when its pictures can be read.
//!
//! `reader NAME BASE COUNT`: read COUNT pictures and print `read=N refused=N wrong=N`.
//!
//! `dmabuf NAME BASE FORMAT WIDTH HEIGHT MODIFIER`: draw a picture into a DMA-BUF as Chromium would,
//! print its descriptor's number, offset and stride, and wait until the standard input closes.

#[cfg(target_os = "linux")]
mod foreign;
#[cfg(target_os = "linux")]
mod gpu;
#[cfg(target_os = "linux")]
mod pictures;

#[cfg(target_os = "linux")]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["writer", name, base, format, width, height, slots, how] => {
            let spec = card_share::ShareSpec {
                width: width.parse().expect("a width"),
                height: height.parse().expect("a height"),
                format: gpu::format_named(format),
                slots: slots.parse().expect("a number"),
            };
            writer(&share_name(base, name), &spec, how);
        }
        ["reader", name, base, count] => {
            reader(&share_name(base, name), count.parse().expect("a number"))
        }
        ["dmabuf", _, _, format, width, height, modifier] => {
            let extent = card_share::vulkan::ash::vk::Extent2D {
                width: width.parse().expect("a width"),
                height: height.parse().expect("a height"),
            };
            dmabuf(format, extent, modifier.parse().expect("a number"));
        }
        _ => panic!("arguments: {args:?}"),
    }
}

#[cfg(target_os = "linux")]
fn share_name(base: &str, name: &str) -> card_share::ShareName {
    card_share::ShareName::under(base, name).expect("a name")
}

#[cfg(target_os = "linux")]
fn writer(name: &card_share::ShareName, spec: &card_share::ShareSpec, how: &str) {
    use gpu::{Entry, Gpu};
    use pictures::{How, Painter};
    use std::io::Read;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    static END: AtomicBool = AtomicBool::new(false);
    std::thread::spawn(|| {
        let _ = std::io::stdin().read_to_end(&mut Vec::new());
        END.store(true, Ordering::Relaxed);
    });
    let gpu = Gpu::drawing();
    let card = gpu.card(Entry::Ash);
    let mut w = card_share::vulkan::CardWriter::bind(&card, name, spec, None).expect("bind");
    let mut painter = Painter::new(&gpu, spec.slots);
    let end = || END.load(Ordering::Relaxed);
    let wait_for_the_end = || {
        while !end() {
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let mut draw = |n, how| painter.draw(&mut w, n, how, || n as i64 * 1000);
    match how {
        "plain" | "60" => {
            draw(1, How::Plain);
            println!("up");
            let from = Instant::now();
            for n in 2.. {
                if end() {
                    break;
                }
                if how == "60" {
                    let due = from + Duration::from_nanos(16_666_667 * n);
                    std::thread::sleep(due.saturating_duration_since(Instant::now()));
                }
                draw(n, How::Plain);
            }
        }
        "pattern" => {
            (1..=5).for_each(|n| draw(n, How::Pattern));
            println!("up");
            wait_for_the_end();
        }
        "blocked" | "late" => {
            (1..=3).for_each(|n| draw(n, How::Plain));
            assert!(w.wait_finished(3, gpu::LIMIT).expect("wait"));
            let bad = if how == "late" {
                How::Late
            } else {
                How::Blocked
            };
            painter.draw(&mut w, 4, bad, || 4000);
            println!("up");
            wait_for_the_end();
            // the picture never comes: no orderly end
            std::process::exit(0);
        }
        _ => panic!("how: {how}"),
    }
}

#[cfg(target_os = "linux")]
fn reader(name: &card_share::ShareName, count: u32) {
    use gpu::{Entry, Gpu};
    use pictures::{Copier, How};
    use std::time::Duration;

    let gpu = Gpu::computing();
    let card = gpu.card(Entry::Raw);
    let mut share = card_share::ShareReader::connect(name).expect("connect");
    let pictures = card_share::vulkan::CardPictures::open(&card, &mut share).expect("open");
    println!("up");
    let mut copier = Copier::new(&gpu, share.spec());
    let (mut read, mut refused, mut wrong, mut last) = (0, 0, 0, 0);
    while read < count {
        share.wait(gpu::LIMIT).expect("the writer");
        let within = Duration::from_millis(50);
        let Some(p) = pictures.newest_finished(&share, within).expect("look") else {
            continue;
        };
        if p.number == last {
            continue;
        }
        last = p.number;
        copier.start(&pictures, &p, 0);
        let whole = copier.finish(&pictures, &p, p.number, How::Plain);
        if !share.still_valid(&p) {
            refused += 1;
            continue;
        }
        read += 1;
        wrong += u32::from(!whole);
    }
    println!("read={read} refused={refused} wrong={wrong}");
}

#[cfg(target_os = "linux")]
fn dmabuf(format: &str, extent: card_share::vulkan::ash::vk::Extent2D, modifier: u64) {
    use card_share::vulkan::ash::vk::QueueFlags;
    use card_share::vulkan::{DMA_BUF_EXTENSIONS, REQUIRED_EXTENSIONS};
    use std::io::Read;
    use std::os::fd::AsRawFd;

    let extensions = [&REQUIRED_EXTENSIONS[..], &DMA_BUF_EXTENSIONS].concat();
    let gpu = gpu::Gpu::open_with(QueueFlags::GRAPHICS, QueueFlags::empty(), &extensions);
    let format = match format {
        "bgra" => foreign::BGRA,
        "rgba" => foreign::RGBA,
        _ => panic!("format: {format}"),
    };
    let (fd, offset, stride) = foreign::draw(&gpu, format, extent, modifier);
    println!("up\n{} {offset} {stride}", fd.as_raw_fd());
    let _ = std::io::stdin().read_to_end(&mut Vec::new());
}

#[cfg(not(target_os = "linux"))]
fn main() {}
