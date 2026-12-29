//! vstack#200: an output of this crate over the real library, and a receiver of `av-ndi` that takes it. The
//! pictures are 1080p30 in NV12, and each is as bright as its slot says; the sound says its slot too. After
//! a third of the time the pictures stop for three seconds. It checks that everything comes with its own
//! time, that black takes the place of the pictures and that the sound goes on.
//!
//! Both ends can be nstack, as by default, or the closed library.
//!
//! `NSTACK_DIR=<folder> cargo run --release -p ndi-output --example ndi_output -- [secs] [sends] [receives]`

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use av_ndi::ndi::{NdiReceiver, Received, RecvColor, RecvOptions};
use ndi_output::{
    Grid, Ndi, NdiLibrary, Outputs, PictureForm, Pictures, SentPicture, Slot, Sound, Source, Wanted,
};
use rig_core::slots::Ticks;

const NAME: &str = "vstack-200-output";
const W: u32 = 1920;
const H: u32 = 1080;

fn grid() -> Grid {
    Grid::new(30.try_into().unwrap())
}

/// How bright the picture of a slot is.
fn luma(slot: Slot) -> u8 {
    40 + (slot.0 % 150) as u8
}

/// The sound of a slot: one level, the same on the right side below zero.
fn level(slot: Slot) -> f32 {
    (slot.0 % 100 + 1) as f32 / 128.0
}

#[derive(Clone, Default)]
struct Test {
    is_dark: Arc<AtomicBool>,
}

struct Grey {
    test: Test,
    ticks: Ticks,
    pixels: Vec<u8>,
}

struct Levels;

impl Source for Test {
    fn pictures(&self, _: &str) -> anyhow::Result<Box<dyn Pictures>> {
        Ok(Box::new(Grey {
            test: self.clone(),
            ticks: Ticks::new(grid()),
            pixels: vec![128; PictureForm::Nv12.bytes(W, H).unwrap()],
        }))
    }

    fn sound(&self, _: &str) -> Option<Box<dyn Sound>> {
        Some(Box::new(Levels))
    }
}

impl Pictures for Grey {
    fn next(&mut self, within: Duration) -> anyhow::Result<Option<SentPicture<'_>>> {
        if self.test.is_dark.load(Ordering::Relaxed) {
            std::thread::sleep(within);
            return Ok(None);
        }
        let slot = self.ticks.wait().slot;
        self.pixels[..(W * H) as usize].fill(luma(slot));
        Ok(Some(SentPicture {
            form: PictureForm::Nv12,
            width: W,
            height: H,
            pixels: &self.pixels,
            timecode_100ns: grid().start_of(slot) as i64,
        }))
    }
}

impl Sound for Levels {
    fn due_ns(&self, slot: Slot) -> i64 {
        grid().start_ns(slot.next())
    }

    fn of(&mut self, slot: Slot) -> anyhow::Result<Vec<[f32; 2]>> {
        Ok(vec![[level(slot), -level(slot)]; 1600])
    }
}

/// What came, by slots.
#[derive(Default)]
struct Came {
    pictures: u64,
    black: u64,
    wrong_pictures: u64,
    sounds: u64,
    wrong_sounds: u64,
    missing_sounds: u64,
    last_sound: Option<Slot>,
}

impl Came {
    fn take(&mut self, received: Received) {
        let slot = |time: i64| grid().slot_of_stamp(time as u64);
        match received {
            Received::Video(picture) => {
                let slot = slot(picture.timecode_100ns);
                // UYVY: the brightness is every second byte.
                let bright = picture.data[(picture.data.len() / 2) | 1];
                self.pictures += 1;
                match bright.abs_diff(luma(slot)) {
                    0..=2 => {}
                    _ if bright.abs_diff(16) <= 2 => self.black += 1,
                    _ => self.wrong_pictures += 1,
                }
            }
            Received::Audio(sound) => {
                let slot = slot(sound.timecode_100ns);
                let is_near = |got: f32, sent: f32| (got - sent).abs() < 0.001;
                let mut frames = sound.interleaved_f32.chunks(2);
                let is_right = sound.interleaved_f32.len() == 3200
                    && frames.all(|it| is_near(it[0], level(slot)) && is_near(it[1], -level(slot)));
                self.sounds += 1;
                self.wrong_sounds += u64::from(!is_right);
                if let Some(last) = self.last_sound.replace(slot) {
                    self.missing_sounds += slot.0.abs_diff(last.0 + 1);
                }
            }
        }
    }
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt().init();
    let secs: u64 = std::env::args().nth(1).map_or(Ok(15), |a| a.parse())?;
    let folder = tempfile::tempdir()?;
    let test = Test::default();
    let is_dark = Arc::clone(&test.is_dark);
    let library = |n| match std::env::args().nth(n).as_deref() {
        None | Some("nstack") => Ok(NdiLibrary::Nstack),
        Some("sdk") => Ok(NdiLibrary::Sdk),
        Some(other) => Err(anyhow::anyhow!("{other}: sdk or nstack")),
    };
    let mark = folder.path().join("mark");
    let ndi = match library(2)? {
        NdiLibrary::Nstack => Ndi::only_nstack(mark),
        NdiLibrary::Sdk => Ndi::open(NdiLibrary::Sdk, mark),
    };
    let mut outputs = Outputs::new(Arc::new(test), Arc::new(ndi), 30.try_into()?, &["test"]);
    let wanted = Wanted {
        name: NAME.into(),
        show: "grey".into(),
        on: true,
        may_be_dark: false,
    };
    let wanted = BTreeMap::from([("test".to_owned(), wanted)]);
    outputs.follow(&wanted);

    let options = RecvOptions {
        color: RecvColor::UyvyBgra,
        library: library(3)?,
        ..RecvOptions::default()
    };
    let mut receiver = NdiReceiver::connect_with_options(10, NAME, options, |sources, _| {
        let mut names = sources.iter().map(|source| &source.name);
        names.find(|name| name.contains(NAME)).cloned()
    })?;
    let mut came = Came::default();
    let mut told = None;
    let mut start = None;
    let begun = Instant::now();
    loop {
        if let Some(received) = receiver.capture(100)? {
            start.get_or_insert_with(Instant::now);
            came.take(received);
        }
        anyhow::ensure!(start.is_some() || begun.elapsed().as_secs() < 10, "nothing");
        let passed = start.map_or(0.0, |start: Instant| start.elapsed().as_secs_f64());
        let dark_from = secs as f64 / 3.0;
        is_dark.store(
            (dark_from..dark_from + 3.0).contains(&passed),
            Ordering::Relaxed,
        );
        outputs.follow(&wanted);
        let now = outputs.report().remove("test");
        if now != told {
            println!("{passed:.1} s: {now:?}");
            told = now;
        }
        if passed >= secs as f64 {
            break;
        }
    }
    drop(receiver);
    outputs.end(Instant::now() + Duration::from_secs(5));
    let Came {
        pictures,
        black,
        wrong_pictures,
        sounds,
        wrong_sounds,
        missing_sounds,
        ..
    } = came;
    println!("pictures: {pictures} came, {black} of them black, {wrong_pictures} wrong");
    println!("sound of {sounds} slots, {wrong_sounds} wrong, {missing_sounds} missing");
    anyhow::ensure!(black > 0 && wrong_pictures == 0, "not the pictures");
    anyhow::ensure!(
        sounds > 0 && wrong_sounds + missing_sounds == 0,
        "not the sound"
    );
    Ok(())
}
