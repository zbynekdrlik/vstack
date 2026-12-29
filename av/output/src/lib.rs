//! The outputs of a program over NDI (vstack#200, from vswitcher). Each has a thread of its own: it takes
//! its pictures from the application, as [`Source`] gives them, and sends them, with their sound beside
//! them. It is in the network as long as it is on, whatever happens to its pictures: without one it is
//! black, because a receiver that lost it would need long to come back.
//!
//! The application calls [`Outputs::follow`] with what it wants and [`Outputs::report`] for how it goes,
//! both again and again. [`Ndi`] is the network: nstack, on trial under a mark on the disk.

mod library;
mod output;
mod ports;
mod voice;

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;
use std::sync::mpsc::{channel, Sender as Wishes};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub use av_ndi::library::NdiLibrary;
pub use av_ndi::ndi::{PictureForm, SentPicture, SentSound};
pub use rig_core::slots::{Grid, Slot};
use tracing::{info, warn};

pub use library::Ndi;
use output::Output;
use ports::{Berth, Ports};

/// The frames of sound in a second.
pub const RATE: u32 = 48_000;

/// An output is lost when it does not come back to say how it goes for so long.
const STILL: Duration = Duration::from_secs(5);

/// What the application gives to go out.
pub trait Source: Send + Sync {
    /// The pictures of what an output shows, from now on. Somebody takes them until it is dropped: that
    /// is when nobody receives the output any more.
    fn pictures(&self, show: &str) -> anyhow::Result<Box<dyn Pictures>>;

    /// The sound of what an output shows. While there is none it is asked for with every picture.
    fn sound(&self, show: &str) -> Option<Box<dyn Sound>>;
}

pub trait Pictures: Send {
    /// Waits for the picture after the last one. After an error it is of no use any more.
    fn next(&mut self, within: Duration) -> anyhow::Result<Option<SentPicture<'_>>>;
}

/// The sound beside the pictures. Each slot's goes out once, when both the slot and it are there. What a
/// computer that was held up owes goes out at once, and after its clock was set back it is silent until
/// that time comes again. When that is more than three seconds, it goes on with the newest slot.
pub trait Sound: Send {
    /// When all of the sound of this slot is there, in ns since 1970, at most two seconds after the slot
    /// began. It may change at any time, as with a delay that is set, and is asked for often.
    fn due_ns(&self, slot: Slot) -> i64;

    /// The left and the right side of the slot at [`RATE`], with what did not come silent. It can still
    /// wait a little for that. After an error the sound begins anew.
    fn of(&mut self, slot: Slot) -> anyhow::Result<Vec<[f32; 2]>>;
}

/// NDI, as far as the outputs need it.
pub trait Network: Send + Sync {
    /// Begins a source with this name in the network. It ends when it is dropped.
    fn sender(&self, name: &str, rate: NonZeroU32) -> anyhow::Result<Box<dyn Sender>>;
}

pub trait Sender: Send {
    /// Leaves and comes back when the network is another one than before. After an error it is out of it
    /// and of no use any more.
    fn follow_network(&mut self) -> anyhow::Result<()>;
    /// How many take it now.
    fn receivers(&self) -> u32;
    /// Where it is. `None` when that is not known.
    fn port(&self) -> Option<u16>;
    fn picture(&mut self, picture: &SentPicture) -> anyhow::Result<()>;
    /// What sends the sound. It goes before the sender does.
    fn voice(&mut self) -> Box<dyn SoundSender>;
}

pub trait SoundSender: Send {
    fn sound(&mut self, sound: &SentSound) -> anyhow::Result<()>;
}

/// What an output is to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wanted {
    /// In the network, after the name of the computer.
    pub name: String,
    /// What it shows, in the application's own words.
    pub show: String,
    pub on: bool,
    /// Nothing came to be shown yet, and that is no trouble: a camera may be left at home.
    pub may_be_dark: bool,
}

impl Wanted {
    /// Whether the network sees another output than before.
    fn is_elsewhere(&self, before: &Self) -> bool {
        (self.on, &self.name) != (before.on, &before.name)
    }
}

/// How it goes with an output that is on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Told {
    /// How many take it.
    pub receivers: u32,
    pub how: How,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum How {
    Well,
    /// Nothing goes out, or only black, for this reason. It is tried again and again.
    Lost(String),
    /// Something in it does not come back, and nothing in this process can help it. A program that has
    /// nothing else ends itself now.
    Still,
}

impl Told {
    fn well(receivers: u32) -> Self {
        let how = How::Well;
        Self { receivers, how }
    }

    fn lost(receivers: u32, why: &str) -> Self {
        let how = How::Lost(why.to_owned());
        Self { receivers, how }
    }
}

/// What every output needs.
#[derive(Clone)]
struct Studio {
    source: Arc<dyn Source>,
    network: Arc<dyn Network>,
    rate: NonZeroU32,
    /// The names that are in the network now. Two of the same name would get other ones there.
    names: Arc<Mutex<BTreeSet<String>>>,
    ports: Arc<Ports>,
}

impl Studio {
    fn grid(&self) -> Grid {
        Grid::new(self.rate)
    }
}

/// All outputs that the program has, by their ids.
pub struct Outputs {
    studio: Studio,
    running: BTreeMap<String, Running>,
    /// Those that the program does not have any more.
    ending: Vec<JoinHandle<()>>,
}

struct Running {
    wanted: Wanted,
    /// The output ends when this is gone.
    wishes: Wishes<Wanted>,
    berth: Arc<Berth>,
    life: Arc<Mutex<Life>>,
    /// Whether it stands still.
    trouble: Said,
    thread: JoinHandle<()>,
}

/// How an output says that it goes.
struct Life {
    now: Told,
    /// It is off, and says nothing until it is to do something else.
    sleeps: bool,
    /// When it was not in anything that may not come back.
    lived: Instant,
}

impl Outputs {
    /// Receivers go back to the port that they remember, whatever its name is there. So each id in `order`
    /// has its own port, from the first one of NDI on, and the others come after these. No other NDI of
    /// this process may send.
    pub fn new(
        source: Arc<dyn Source>,
        network: Arc<dyn Network>,
        rate: NonZeroU32,
        order: &[&str],
    ) -> Self {
        Self {
            studio: Studio {
                source,
                network,
                rate,
                names: Arc::default(),
                ports: Arc::new(Ports::new(order)),
            },
            running: BTreeMap::new(),
            ending: Vec::new(),
        }
    }

    /// Takes over what the program wants, by the ids of the outputs. Call it again and again, also with the
    /// same: an output that broke begins anew here.
    pub fn follow(&mut self, wanted: &BTreeMap<String, Wanted>) {
        self.ending.retain(|thread| !thread.is_finished());
        // The panic of one that broke is in the log.
        let gone = |id: &String, running: &mut Running| {
            !wanted.contains_key(id) || running.thread.is_finished()
        };
        // The others wait for one that broke until the new one has its place.
        let gone: Vec<_> = self.running.extract_if(.., gone).collect();
        let mut wanted: Vec<_> = wanted.iter().collect();
        // Whoever comes has to know of those below it.
        wanted.sort_by_key(|(id, _)| self.studio.ports.rank(id));
        for (id, wanted) in wanted {
            match self.running.get_mut(id) {
                Some(running) => running.wish(wanted),
                None => match Running::start(&self.studio, id, wanted) {
                    Ok(running) => drop(self.running.insert(id.clone(), running)),
                    Err(why) => warn!("the NDI output {id} does not start: {why}"),
                },
            }
        }
        self.ending.extend(gone.into_iter().map(|(_, running)| {
            running.berth.want(false);
            running.thread
        }));
    }

    /// How it goes with those that are on.
    pub fn report(&mut self) -> BTreeMap<String, Told> {
        let on = (self.running.iter_mut()).filter(|(_, running)| running.wanted.on);
        on.map(|(id, running)| (id.clone(), running.told()))
            .collect()
    }

    /// Begins to end all of them.
    pub fn stop(&mut self) {
        let running = std::mem::take(&mut self.running).into_values();
        self.ending.extend(running.map(|running| running.thread));
    }

    /// Waits until all of them are gone from the network, at most `until` then.
    pub fn end(mut self, until: Instant) {
        self.stop();
        while !self.ending.iter().all(JoinHandle::is_finished) {
            if Instant::now() >= until {
                warn!("an NDI output does not come to its end");
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Running {
    fn start(studio: &Studio, id: &str, wanted: &Wanted) -> std::io::Result<Self> {
        let (wishes, waiting) = channel();
        // Nothing is known of it before its first turn, and that comes at once.
        let life = Arc::new(Mutex::new(Life {
            now: Told::well(0),
            sleeps: false,
            lived: Instant::now(),
        }));
        let berth = Arc::new(Berth::new(&studio.ports, id));
        berth.want(wanted.on);
        let output = Output::new(
            studio.clone(),
            wanted.clone(),
            Arc::clone(&life),
            Arc::clone(&berth),
        );
        let thread = thread::Builder::new()
            .name("ndi-output".into())
            .spawn(move || output.run(&waiting))?;
        Ok(Self {
            wanted: wanted.clone(),
            wishes,
            berth,
            life,
            trouble: Said::default(),
            thread,
        })
    }

    fn wish(&mut self, wanted: &Wanted) {
        if self.wanted == *wanted {
            return;
        }
        if wanted.is_elsewhere(&self.wanted) {
            self.berth.want(wanted.on);
        }
        let mut life = held(&self.life);
        if life.sleeps {
            // It had nothing to say until now.
            life.lived = Instant::now();
        }
        drop(life);
        self.wanted = wanted.clone();
        // It is gone only after a panic, and then a new one takes its place.
        let _ = self.wishes.send(wanted.clone());
    }

    fn told(&mut self) -> Told {
        let life = held(&self.life);
        let (now, lived) = (life.now.clone(), life.lived);
        drop(life);
        // One that broke is in the log already.
        let has_ended = self.thread.is_finished();
        let stands = !has_ended && lived.elapsed() >= STILL;
        let name = &self.wanted.name;
        if self.trouble.is_new(if stands { "still" } else { "" }) {
            match stands {
                true => warn!("{name} stands still: something in it does not come back"),
                false => info!("{name} goes on"),
            }
        }
        match (stands, has_ended) {
            (true, _) => Told {
                receivers: 0,
                how: How::Still,
            },
            (_, true) => Told::lost(0, "it broke and begins anew"),
            _ => now,
        }
    }
}

fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Whoever holds one only puts whole values there, so a panic has broken nothing.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A trouble that is said once and not with every attempt.
#[derive(Default)]
struct Said(String);

impl Said {
    /// Whether it is another one than the last time. An empty one is said when the trouble is over.
    fn is_new(&mut self, trouble: &str) -> bool {
        let is_new = self.0 != trouble;
        self.0 = trouble.to_owned();
        is_new
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_trouble_is_said_once() {
        let mut said = Said::default();
        let new = ["", "away", "away", "full", "away", "", ""].map(|it| said.is_new(it));
        assert_eq!(new, [false, true, false, true, true, true, false]);
    }
}
