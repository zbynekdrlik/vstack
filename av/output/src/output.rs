//! One output: when it is in the network, and what goes out there.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure};
use av_ndi::ndi::{PictureForm, SentPicture};
use rig_core::slots::{Grid, Slot, Ticks};
use tracing::{info, warn};

use crate::ports::Berth;
use crate::voice::Voice;
use crate::{held, Life, Pictures, Said, Sender, Source, Studio, Told, Wanted};

/// How often it is looked whether somebody takes the output.
const TURN: Duration = Duration::from_millis(100);
/// Without a picture for so long black goes out, and the output is lost.
const PATIENCE: Duration = Duration::from_secs(1);
/// The time after a failure before it is tried again.
const REST: Duration = Duration::from_secs(2);
/// How often it is looked whether another output has let go of the name.
const SOON: Duration = Duration::from_millis(10);
/// How often an output looks whether the network is another one.
const LOOK: Duration = Duration::from_secs(2);
/// An output that is off waits for the next wish. This is only how often it wakes up.
const LONG: Duration = Duration::from_secs(3600);
/// What is shown before anything came.
const FULL_HD: (u32, u32) = (1920, 1080);
/// Why an output is black when nothing failed.
const NOTHING_COMES: &str = "no picture comes";

pub struct Output {
    studio: Studio,
    wanted: Wanted,
    life: Arc<Mutex<Life>>,
    /// Its place in the network.
    open: Option<Open>,
    berth: Arc<Berth>,
    shown: Shown,
    /// When the last picture came, or since when one could come.
    seen: Instant,
    black: Black,
    trouble: Said,
}

struct Open {
    // They go in this order: the sound before the sender, and both before the name is free.
    voice: Option<Voice>,
    sender: Box<dyn Sender>,
    name: Name,
    /// The port that was told in the log.
    port: Option<u16>,
    /// When it looked at the network.
    looked: Instant,
}

/// What the output shows.
struct Shown {
    source: Arc<dyn Source>,
    /// Only while somebody takes the output: nobody draws what nobody wants.
    pictures: Option<Box<dyn Pictures>>,
    /// After a failure: until when nothing is tried. It stays until something works again.
    rest: Option<Instant>,
}

impl Shown {
    /// Waits for the next picture. After a failure it rests.
    fn next(&mut self, show: &str, within: Duration) -> anyhow::Result<Option<SentPicture<'_>>> {
        let left = |rest: Instant| rest.saturating_duration_since(Instant::now());
        if self.rest.is_some_and(|rest| !left(rest).is_zero()) {
            sleep(within);
            return Ok(None);
        }
        // It stays only when something fails before the end, and then the pictures are of no use any more.
        if self.rest.replace(Instant::now() + REST).is_some() {
            self.pictures = None;
        }
        let pictures = match self.pictures.take() {
            Some(pictures) => pictures,
            None => self.source.pictures(show)?,
        };
        let picture = self.pictures.insert(pictures).next(within)?;
        self.rest = None;
        Ok(picture)
    }

    /// Takes nothing any more, until the next picture is wanted.
    fn let_go(&mut self) {
        self.pictures = None;
    }
}

/// A name that nobody else has in the network.
struct Name {
    name: String,
    studio: Studio,
}

impl Name {
    /// `None` while another output has it.
    fn take(name: &str, studio: &Studio) -> Option<Self> {
        let is_free = held(&studio.names).insert(name.to_owned());
        is_free.then(|| Self {
            name: name.to_owned(),
            studio: studio.clone(),
        })
    }
}

impl Drop for Name {
    fn drop(&mut self) {
        held(&self.studio.names).remove(&self.name);
    }
}

impl Output {
    pub fn new(studio: Studio, wanted: Wanted, life: Arc<Mutex<Life>>, berth: Arc<Berth>) -> Self {
        Self {
            shown: Shown {
                source: Arc::clone(&studio.source),
                pictures: None,
                rest: None,
            },
            studio,
            wanted,
            life,
            open: None,
            berth,
            seen: Instant::now(),
            black: Black::default(),
            trouble: Said::default(),
        }
    }

    /// Works until nobody can wish anything any more.
    pub fn run(mut self, wishes: &Receiver<Wanted>) {
        let mut next = Instant::now();
        loop {
            held(&self.life).lived = Instant::now();
            match wishes.recv_timeout(next.saturating_duration_since(Instant::now())) {
                Ok(wanted) => {
                    // Any other change waits until it has rested after a failure.
                    if wanted.is_elsewhere(&self.wanted) {
                        next = Instant::now();
                    }
                    self.change(wanted);
                    continue;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            let pause = self.turn().unwrap_or_else(|why| {
                let why = format!("{why:#}");
                self.tell(Told::lost(0, &why));
                self.say(&why);
                // It stays in the network, because its port would go to another one.
                if let Some(open) = &mut self.open {
                    open.voice = None;
                }
                self.shown.let_go();
                // Nobody misses a picture while it rests.
                self.seen = Instant::now() + REST;
                REST
            });
            next = Instant::now() + pause;
        }
    }

    /// Those who take the output keep it when only the picture is another one.
    fn change(&mut self, wanted: Wanted) {
        if wanted.is_elsewhere(&self.wanted) {
            // Nothing is known of the new one yet. It is told first, because the other ones can hold it up here.
            self.tell(Told::well(0));
            self.berth.leave(|| self.open = None);
            self.seen = Instant::now();
        }
        if wanted.show != self.wanted.show || !wanted.on {
            self.shown.let_go();
            self.shown.rest = None;
        }
        if let Some(open) = self
            .open
            .as_mut()
            .filter(|_| wanted.show != self.wanted.show)
        {
            open.voice = None;
        }
        if self.wanted.may_be_dark && !wanted.may_be_dark {
            // Nobody missed a picture until now.
            self.seen = Instant::now();
        }
        self.wanted = wanted;
    }

    /// Sends what is there now. Gives the time until the next turn.
    fn turn(&mut self) -> anyhow::Result<Duration> {
        if !self.wanted.on {
            self.tell(Told::well(0));
            held(&self.life).sleeps = true;
            return Ok(LONG);
        }
        let looked = self.open.as_ref().map(|open| open.looked.elapsed());
        if looked.is_none_or(|passed| passed >= LOOK) {
            self.come()?;
        }
        let Some(Open {
            voice,
            sender,
            name,
            port,
            ..
        }) = &mut self.open
        else {
            if self.is_dark() {
                let why = "another output has to come before it";
                self.tell(Told::lost(0, why));
                self.say(why);
            }
            return Ok(SOON);
        };
        // It can be another one after the network changed.
        if let Some(now) = sender.port().filter(|now| Some(*now) != *port) {
            *port = Some(now);
            match self.berth.port() {
                Some(known) if known != now => warn!(
                    "{} is on port {now} and not on {known}: some receivers show another output in its place",
                    name.name
                ),
                _ => info!("{} is on port {now}", name.name),
            }
        }
        let receivers = sender.receivers();
        let before = held(&self.life).now.receivers;
        if receivers != before {
            info!("{}: {receivers} take it over NDI", name.name);
        }
        if receivers == 0 {
            self.shown.let_go();
            *voice = None;
            self.seen = Instant::now();
            self.tell(Told::well(0));
            return Ok(TURN);
        }
        if let Some(voice) = voice {
            ensure!(!voice.has_ended(), "its sound broke");
        } else if let Some(sound) = self.studio.source.sound(&self.wanted.show) {
            let grid = self.studio.grid();
            *voice = Some(Voice::start(&name.name, grid, sound, sender.voice())?);
        }
        self.picture()?;
        let is_lost = self.is_dark() && !self.wanted.may_be_dark;
        // Why the pictures rest was said already.
        if is_lost && self.shown.rest.is_none() {
            self.say(NOTHING_COMES);
        }
        self.tell(match is_lost {
            true => Told::lost(receivers, &self.trouble.0),
            false => Told::well(receivers),
        });
        Ok(Duration::ZERO)
    }

    /// Comes into the network. An output that is there looks whether it is another one. When it is not its turn, that is
    /// tried again in the next one, and meanwhile it goes on with its pictures.
    fn come(&mut self) -> anyhow::Result<()> {
        if let Some(open) = &mut self.open {
            let looked = (self.berth).come(|| open.sender.follow_network());
            if let Ok(Some(())) = looked {
                open.looked = Instant::now();
            }
            if looked.is_err() {
                self.open = None;
            }
            return looked.map(drop);
        }
        let Some(name) = Name::take(&self.wanted.name, &self.studio) else {
            if self.is_dark() {
                self.berth.fail();
                bail!("another output still has this name");
            }
            return Ok(());
        };
        let Studio { network, rate, .. } = &self.studio;
        let sender = (self.berth).come(|| network.sender(&name.name, *rate))?;
        self.open = sender.map(|sender| {
            info!("{} is in the network over NDI", name.name);
            // Nobody missed a picture while it waited.
            self.seen = Instant::now();
            Open {
                voice: None,
                sender,
                name,
                port: None,
                looked: Instant::now(),
            }
        });
        Ok(())
    }

    fn is_dark(&self) -> bool {
        self.seen.elapsed() >= PATIENCE
    }

    /// Sends the next picture. When none came for too long, it is black.
    fn picture(&mut self) -> anyhow::Result<()> {
        let is_dark = self.is_dark();
        let grid = self.studio.grid();
        let Some(Open { sender, .. }) = &mut self.open else {
            return Ok(());
        };
        let next = grid.slot_at(Ticks::now()).next();
        // Black goes out for each slot when it begins, as pictures do.
        let within = if is_dark { until(&grid, next) } else { TURN };
        let came = (self.shown).next(&self.wanted.show, within);
        match came {
            Ok(Some(picture)) => {
                sender.picture(&picture)?;
                self.black.form = picture.form;
                self.black.size = (picture.width, picture.height);
                self.seen = Instant::now();
                self.say("");
            }
            Ok(None) if is_dark => {
                // The application may have waited by another clock.
                sleep(until(&grid, next));
                sender.picture(&self.black.at(grid.start_of(next) as i64))?;
            }
            Ok(None) => {}
            Err(why) => self.say(&format!("{why:#}")),
        }
        Ok(())
    }

    fn tell(&self, now: Told) {
        let mut life = held(&self.life);
        life.now = now;
        life.sleeps = false;
    }

    /// Nothing means that all is well again.
    fn say(&mut self, trouble: &str) {
        if self.trouble.is_new(trouble) {
            match trouble {
                "" => info!("{} goes out over NDI again", self.wanted.name),
                _ => warn!("{} does not go out over NDI: {trouble}", self.wanted.name),
            }
        }
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        self.berth.leave(|| self.open = None);
    }
}

/// How long it is until a slot begins that is the next one.
fn until(grid: &Grid, slot: Slot) -> Duration {
    let left = grid.start_of(slot).saturating_sub(Ticks::now());
    // Longer it is only when the clock was set.
    Duration::from_nanos(left.min(grid.slot_length()) * 100)
}

/// What goes out when there is nothing to show.
struct Black {
    /// The form, the width and the height of the last picture.
    form: PictureForm,
    size: (u32, u32),
    /// Those of `pixels`.
    made: Option<(PictureForm, (u32, u32))>,
    pixels: Vec<u8>,
}

impl Default for Black {
    fn default() -> Self {
        Self {
            form: PictureForm::default(),
            size: FULL_HD,
            made: None,
            pixels: Vec::new(),
        }
    }
}

impl Black {
    fn at(&mut self, timecode_100ns: i64) -> SentPicture<'_> {
        let (form, (width, height)) = (self.form, self.size);
        if self.made.replace((form, self.size)) != Some((form, self.size)) {
            let pixels = width as usize * height as usize;
            self.pixels = match form {
                PictureForm::Uyvy => [128, 16].repeat(pixels),
                PictureForm::Nv12 => [vec![16; pixels], vec![128; pixels / 2]].concat(),
            };
        }
        SentPicture {
            form,
            width,
            height,
            pixels: &self.pixels,
            timecode_100ns,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn black_has_the_form_and_the_size_of_the_last_picture() {
        let mut black = Black::default();
        let first = black.at(7);
        assert_eq!((first.width, first.height), (1920, 1080));
        assert_eq!((first.form, first.timecode_100ns), (PictureForm::Uyvy, 7));
        assert_eq!(first.pixels.len(), 1920 * 1080 * 2);
        assert_eq!(first.pixels[..5], [128, 16, 128, 16, 128]);
        black.size = (4, 2);
        assert_eq!(black.at(8).pixels, [128, 16].repeat(8));
        black.form = PictureForm::Nv12;
        let last = black.at(9);
        assert_eq!(last.form, PictureForm::Nv12);
        assert_eq!(last.pixels, [[16; 4], [16; 4], [128; 4]].concat());
    }
}
