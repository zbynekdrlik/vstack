//! The operator's monitor on a real graphics card (vstack#178): a dark and a bright picture in turn,
//! 30 a second, with a black row at the top and the bottom. It says what shows them and each error.
//! CI has no card, so this is run by hand, as root and with vcapture stopped, on a box or in a
//! virtual machine: `operator_monitor <seconds>`.

#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    use camera_box::display::{connected_connectors, FramebufferDisplay};
    use camera_box::operator_screen::OperatorScreen;
    use camera_box::preview_layout::{Part, Rect};
    use std::time::{Duration, Instant};

    tracing_subscriber::fmt().with_ansi(false).init();
    let seconds: u64 = std::env::args().nth(1).unwrap_or_default().parse()?;
    let mut screen = OperatorScreen::new(FramebufferDisplay::open("/dev/fb0")?);
    let (w, h) = screen.dimensions();
    let stride = w as usize * 4;
    let greys = [60, 200].map(|grey| vec![grey; stride * (h as usize - 2)]);
    let start = Instant::now();
    let (mut shown, mut failed, mut said) = (0u64, 0u64, None);
    let mut drawing = Duration::ZERO;
    while start.elapsed() < Duration::from_secs(seconds) {
        let begun = Instant::now();
        let monitors = connected_connectors("/sys/class/drm");
        screen.note_monitors(monitors.as_deref());
        if monitors.is_some_and(|m| m.is_empty()) {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        let row = |y| Part::Black(Rect { x: 0, y, w, h: 1 });
        let to = Rect {
            y: 1,
            h: h - 2,
            x: 0,
            w,
        };
        let rows = &greys[shown as usize % 2][..];
        let picture = [row(0), Part::Pixels { rows, stride, to }, row(h - 1)];
        match screen.show(&picture, begun) {
            Ok(()) => shown += 1,
            Err(e) => {
                failed += 1;
                println!("not shown: {e:#}");
            }
        }
        if said != screen.presenter() {
            said = screen.presenter();
            println!("{:.1} s: shown by {said:?}", start.elapsed().as_secs_f32());
        }
        drawing += begun.elapsed();
        std::thread::sleep(Duration::from_millis(33).saturating_sub(begun.elapsed()));
    }
    let fps = shown as f64 / start.elapsed().as_secs_f64();
    let ms = drawing.as_secs_f64() * 1000.0 / (shown + failed).max(1) as f64;
    println!("{shown} pictures shown, {fps:.1} a second, {ms:.1} ms each, {failed} failed");
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() {}
