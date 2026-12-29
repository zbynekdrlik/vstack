//! NDI, and what the application gives for it, both only pretended.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::bail;
use ndi_output::{
    Grid, Network, PictureForm, Pictures, Sender, SentPicture, SentSound, Slot, Sound, SoundSender,
    Source,
};
use rig_core::slots::Ticks;

/// Whatever takes longer does not come.
pub const LIMIT: Duration = Duration::from_secs(20);
pub const SIZE: (u32, u32) = (4, 2);

pub fn grid() -> Grid {
    Grid::new(30.try_into().unwrap())
}

/// What goes on in the network.
#[derive(Clone, Debug, Default)]
pub struct Sky {
    /// Those who take every output.
    pub receivers: u32,
    pub form: PictureForm,
    /// No picture comes.
    pub is_dark: bool,
    /// The first picture comes only after so long.
    pub first_after: Duration,
    /// The library takes so long for each picture.
    pub sends_for: Duration,
    /// The next picture takes so long and then fails, as on a card that hangs.
    pub hangs: Option<Duration>,
    /// Every picture fails with this.
    pub fails: Option<&'static str>,
    /// The program has no sound yet.
    pub is_silent: bool,
    /// The sound of a slot is there so long after its end.
    pub sound_after_ms: i64,
    /// The next sound that is asked for fails with this.
    pub deaf: Option<&'static str>,
    /// Nothing gets into the network for this reason.
    pub refuses: Option<&'static str>,
    /// Where they are.
    pub ports: BTreeMap<String, u16>,
    /// The ports of other programs.
    pub foreign: BTreeSet<u16>,
    /// The ports that were not free once. NDI does not try them again.
    pub lost: BTreeSet<u16>,
    /// Another number is another network. Then everybody leaves and comes back.
    pub network: usize,
    /// How often one did that, or tried to.
    pub moves: usize,
    /// How often one looked for that.
    pub looks: usize,
    /// The one with this name takes long to come, also when it comes back. Nothing when it begins to.
    pub is_long: Option<&'static str>,
    /// The one with this name does not get into the network so many times.
    pub refused: Option<(&'static str, u32)>,
    /// The next sound fails with this.
    pub mutes: Option<&'static str>,
    /// The next sender that is asked for something panics.
    pub panics: bool,
    /// The one with this name does not come back from coming, nor from a picture, as long as it is here.
    pub is_stuck: Option<&'static str>,
    /// The one with this name takes long to leave. Nothing when it begins to.
    pub is_slow: Option<&'static str>,
    /// Who is in the network now.
    pub names: Vec<String>,
    /// Everybody who ever came into it.
    pub begun: Vec<String>,
    /// Two had the same name.
    pub is_mixed_up: bool,
    /// What is drawn now.
    pub drawn: Vec<String>,
    /// Whose sound is taken now.
    pub heard: Vec<String>,
    /// How often pictures were asked for.
    pub asked: usize,
    pub sent: BTreeMap<String, Sent>,
}

impl Sky {
    /// The lowest port that was given back, or else the next one, as the real library does it.
    fn settle(&mut self, name: &str) {
        let is_new = |port: &u16| {
            let is_taken = self.ports.values().any(|taken| taken == port);
            !is_taken && !self.lost.contains(port)
        };
        let port = (5961..).find(is_new).unwrap();
        if self.foreign.contains(&port) {
            self.lost.insert(port);
            return self.settle(name);
        }
        self.ports.insert(name.into(), port);
    }

    /// How many pictures and sounds went out under this name.
    pub fn count(&self, name: &str) -> (usize, usize) {
        let sent = self.sent.get(name);
        sent.map_or((0, 0), |sent| (sent.pictures.len(), sent.sounds.len()))
    }
}

/// What went out under one name.
#[derive(Clone, Debug, Default)]
pub struct Sent {
    /// The slot of a picture, and what it shows. Nothing is black.
    pub pictures: Vec<(Slot, Option<u8>)>,
    pub form: PictureForm,
    pub sounds: Vec<(Slot, Vec<f32>)>,
}

#[derive(Clone, Default)]
pub struct Pretend(Arc<Mutex<Sky>>);

/// The bytes of a picture that shows this.
pub fn look(show: &str) -> u8 {
    show.bytes().fold(0, u8::wrapping_add)
}

/// The sound of a slot, on the left side. On the right one it is below zero.
pub fn hum(slot: Slot) -> impl Iterator<Item = f32> + Clone {
    let first = (slot.0 % 1000) as u32 * 1600 + 1;
    (first..first + 1600).map(|place| place as f32)
}

/// The slot that begins at this time.
fn slot_of(timecode_100ns: i64) -> Slot {
    let time = u64::try_from(timecode_100ns).unwrap();
    let slot = grid().slot_of_stamp(time);
    assert_eq!(grid().start_of(slot), time, "it is off the grid");
    slot
}

fn is_black(picture: &SentPicture) -> bool {
    let pixels = (picture.width * picture.height) as usize;
    // Pixel after pixel it takes too long without optimisations.
    match picture.form {
        PictureForm::Uyvy => picture.pixels == [128, 16].repeat(pixels),
        PictureForm::Nv12 => {
            picture.pixels[..pixels] == vec![16; pixels]
                && picture.pixels[pixels..] == vec![128; pixels / 2]
        }
    }
}

impl Pretend {
    pub fn set(&self, change: impl FnOnce(&mut Sky)) {
        change(&mut self.0.lock().unwrap());
    }

    pub fn sky(&self) -> Sky {
        self.0.lock().unwrap().clone()
    }

    /// Whether this one gets into the network now.
    fn ask(&self, name: &str) -> anyhow::Result<()> {
        let sky = self.sky();
        if let Some(why) = sky.refuses {
            bail!("{why}");
        }
        if let Some((refused, times @ 1..)) = sky.refused.filter(|(refused, _)| *refused == name) {
            self.set(|sky| sky.refused = Some((refused, times - 1)));
            bail!("not this one");
        }
        Ok(())
    }

    fn take_long(&self, name: &str) {
        let mut is_long = false;
        self.set(|sky| is_long = sky.is_long.take_if(|it| *it == name).is_some());
        if is_long {
            sleep(Duration::from_secs(3));
        }
    }

    fn stand(&self, name: &str) {
        while self.sky().is_stuck == Some(name) {
            sleep(Duration::from_millis(5));
        }
    }

    /// Waits until something is so in the network.
    pub fn wait(&self, what: &str, is_so: impl Fn(&Sky) -> bool) -> Sky {
        let end = Instant::now() + LIMIT;
        loop {
            let sky = self.sky();
            if is_so(&sky) {
                return sky;
            }
            assert!(Instant::now() < end, "{what} does not come: {sky:?}");
            sleep(Duration::from_millis(5));
        }
    }
}

impl Source for Pretend {
    fn pictures(&self, show: &str) -> anyhow::Result<Box<dyn Pictures>> {
        self.set(|sky| {
            sky.drawn.push(show.into());
            sky.asked += 1;
        });
        let Sky {
            form, first_after, ..
        } = self.sky();
        Ok(Box::new(PretendPictures {
            air: self.clone(),
            show: show.into(),
            form,
            from: Instant::now() + first_after,
            ticks: Ticks::new(grid()),
            pixels: vec![look(show); form.bytes(SIZE.0, SIZE.1).unwrap()],
        }))
    }

    /// Only the program has any.
    fn sound(&self, show: &str) -> Option<Box<dyn Sound>> {
        let is_heard = show.starts_with("program") && !self.sky().is_silent;
        is_heard.then(|| {
            self.set(|sky| sky.heard.push(show.into()));
            Box::new(Hum(self.clone(), show.into())) as Box<dyn Sound>
        })
    }
}

struct PretendPictures {
    air: Pretend,
    show: String,
    form: PictureForm,
    from: Instant,
    ticks: Ticks,
    pixels: Vec<u8>,
}

impl Pictures for PretendPictures {
    fn next(&mut self, within: Duration) -> anyhow::Result<Option<SentPicture<'_>>> {
        let mut hangs = None;
        self.air.set(|sky| hangs = sky.hangs.take());
        if let Some(long) = hangs {
            sleep(long);
            bail!("the card hangs");
        }
        let Sky { is_dark, fails, .. } = self.air.sky();
        if let Some(why) = fails {
            bail!("{why}");
        }
        if is_dark || Instant::now() < self.from {
            sleep(within);
            return Ok(None);
        }
        let tick = self.ticks.wait();
        Ok(Some(SentPicture {
            form: self.form,
            width: SIZE.0,
            height: SIZE.1,
            pixels: &self.pixels,
            timecode_100ns: grid().start_of(tick.slot) as i64,
        }))
    }
}

impl Drop for PretendPictures {
    fn drop(&mut self) {
        self.air.set(|sky| {
            let at = sky.drawn.iter().position(|show| *show == self.show);
            sky.drawn.remove(at.unwrap());
        });
    }
}

struct Hum(Pretend, String);

impl Drop for Hum {
    fn drop(&mut self) {
        self.0.set(|sky| {
            let at = sky.heard.iter().position(|show| *show == self.1);
            sky.heard.remove(at.unwrap());
        });
    }
}

impl Sound for Hum {
    fn due_ns(&self, slot: Slot) -> i64 {
        grid().start_ns(slot.next()) + self.0.sky().sound_after_ms * 1_000_000
    }

    fn of(&mut self, slot: Slot) -> anyhow::Result<Vec<[f32; 2]>> {
        let mut fails = None;
        self.0.set(|sky| fails = sky.deaf.take());
        match fails {
            Some(why) => bail!("{why}"),
            None => Ok(hum(slot).map(|left| [left, -left]).collect()),
        }
    }
}

impl Network for Pretend {
    fn sender(&self, name: &str, rate: NonZeroU32) -> anyhow::Result<Box<dyn Sender>> {
        assert_eq!(rate.get(), 30);
        self.ask(name)?;
        self.take_long(name);
        self.stand(name);
        self.set(|sky| {
            sky.settle(name);
            sky.is_mixed_up |= sky.names.iter().any(|other| other == name);
            sky.names.push(name.into());
            sky.begun.push(name.into());
        });
        Ok(Box::new(PretendSender {
            air: self.clone(),
            name: name.into(),
            network: self.sky().network,
        }))
    }
}

struct PretendSender {
    air: Pretend,
    name: String,
    network: usize,
}

struct Voice(Pretend, String);

impl Sender for PretendSender {
    fn follow_network(&mut self) -> anyhow::Result<()> {
        let network = self.air.sky().network;
        self.air.set(|sky| sky.looks += 1);
        if network == self.network {
            return Ok(());
        }
        self.air.set(|sky| {
            sky.ports.remove(&self.name);
        });
        sleep(Duration::from_millis(5));
        self.air.take_long(&self.name);
        let came = self.air.ask(&self.name);
        self.air.set(|sky| {
            sky.moves += 1;
            if came.is_ok() {
                sky.settle(&self.name);
            }
        });
        came?;
        self.network = network;
        Ok(())
    }

    fn receivers(&self) -> u32 {
        let mut panics = false;
        self.air.set(|sky| panics = std::mem::take(&mut sky.panics));
        assert!(!panics, "it was told to");
        self.air.sky().receivers
    }

    fn port(&self) -> Option<u16> {
        self.air.sky().ports.get(&self.name).copied()
    }

    fn picture(&mut self, picture: &SentPicture) -> anyhow::Result<()> {
        let whole = picture.form.bytes(picture.width, picture.height);
        assert_eq!(whole, Some(picture.pixels.len()));
        let shows = (!is_black(picture)).then(|| picture.pixels[0]);
        self.air.set(|sky| {
            let sent = sky.sent.entry(self.name.clone()).or_default();
            sent.pictures.push((slot_of(picture.timecode_100ns), shows));
            sent.form = picture.form;
        });
        sleep(self.air.sky().sends_for);
        self.air.stand(&self.name);
        Ok(())
    }

    fn voice(&mut self) -> Box<dyn SoundSender> {
        Box::new(Voice(self.air.clone(), self.name.clone()))
    }
}

impl Drop for PretendSender {
    fn drop(&mut self) {
        let mut is_slow = false;
        (self.air).set(|sky| is_slow = sky.is_slow.take_if(|it| *it == self.name).is_some());
        if is_slow {
            sleep(Duration::from_secs(1));
        }
        self.air.set(|sky| {
            let at = sky.names.iter().position(|name| *name == self.name);
            sky.names.remove(at.unwrap());
            sky.ports.remove(&self.name);
        });
    }
}

impl SoundSender for Voice {
    fn sound(&mut self, sound: &SentSound) -> anyhow::Result<()> {
        assert_eq!((sound.sample_rate, sound.channels), (48_000, 2));
        let slot = slot_of(sound.timecode_100ns);
        assert!(grid().start_of(slot) <= Ticks::now(), "it is still to come");
        let mut fails = None;
        self.0.set(|sky| {
            fails = sky.mutes.take();
            assert!(sky.names.contains(&self.1), "it is sound of nobody");
            let sent = sky.sent.entry(self.1.clone()).or_default();
            sent.sounds.push((slot, sound.planes.to_vec()));
        });
        match fails {
            Some(why) => bail!("{why}"),
            None => Ok(()),
        }
    }
}
