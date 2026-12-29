use std::fmt::Display;
use std::num::NonZeroU64;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{anyhow, ensure, Context};
use rig_core::slots::{Grid, Slot, Ticks};
use tracing::{info, warn};

use crate::ages::Ages;
use crate::ending::Ending;
use crate::missing::{Missing, Moment};
use crate::origin::{Arrivals, Arrived, Origin, Traffic};
use crate::track::{Counts, Signal, Track, MOST};

/// How long one wait for a picture is, before it is looked whether the source should stop.
const PATIENCE: Duration = Duration::from_millis(100);

/// The shortest time between two attempts to receive.
const AGAIN: Duration = Duration::from_secs(1);

/// One source: a thread that receives its pictures and puts them on the grid.
#[derive(Debug)]
pub struct Source<P> {
    held: Arc<Mutex<Held<P>>>,
    ending: Arc<Ending>,
    thread: Option<JoinHandle<()>>,
}

/// What the thread of the source and the application share.
#[derive(Debug)]
struct Held<P> {
    track: Track<P>,
    ages: Ages,
    traffic: Traffic,
}

impl<P: Clone + Send + 'static> Source<P> {
    /// Starts to receive. `name` is for the log.
    ///
    /// `keep` copies a picture to where the application reads it, or says why it does not take it: that is told in the
    /// log once. It runs on the source's own thread, so that a slow copy holds up no other source.
    ///
    /// The first source that is dropped ends all others that have the same `ending`. One that is replaced while the
    /// others go on needs its own. It is an error when the end is told already, or when the grid has more than 64 slots
    /// in a second.
    pub fn start<E>(
        name: &str,
        origin: impl Origin,
        grid: Grid,
        keep: impl FnMut(&Arrived) -> Result<P, E> + Send + 'static,
        ending: Arc<Ending>,
    ) -> anyhow::Result<Self>
    where
        E: Display + PartialEq + Send + 'static,
    {
        ensure!(!ending.is_told(), "{name}: the end of its sources is told");
        let rate = grid.rate();
        ensure!(
            rate <= MOST,
            "{name}: {rate} slots in a second are too many"
        );
        let held = Arc::new(Mutex::new(Held {
            track: Track::new(rate),
            ages: Ages::default(),
            traffic: Traffic::default(),
        }));
        let first = match origin.has_to_open() {
            true => Some(origin.open(name).with_context(|| name.to_owned())?),
            false => None,
        };
        let reception = Reception {
            name: name.to_owned(),
            origin,
            grid,
            held: Arc::clone(&held),
            ending: Arc::clone(&ending),
            keep,
            trouble: String::new(),
            refused: None,
            before: Traffic::default(),
            missing: Missing::default(),
        };
        let thread = thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || reception.run(first))?;
        Ok(Self {
            held,
            ending,
            thread: Some(thread),
        })
    }

    /// The picture for a slot, see [`Track::take`].
    pub fn take(&self, wanted: Slot) -> Option<P> {
        lock(&self.held).track.take(wanted).cloned()
    }

    pub fn signal(&self) -> Signal {
        lock(&self.held).track.signal()
    }

    pub fn counts(&self) -> Counts {
        lock(&self.held).track.counts()
    }

    /// Since the start, whatever happened to the receiver.
    pub fn traffic(&self) -> Traffic {
        lock(&self.held).traffic
    }

    /// How old the pictures were when they were ready, since the last question: from the start of the slot in which
    /// they were captured. When nobody asks, the newest 108,000 are kept: an hour at 30 pictures a second.
    pub fn take_ages(&self) -> Vec<Duration> {
        lock(&self.held).ages.take()
    }

    /// The longest of these times since the last question for it. `None` when nothing came.
    pub fn take_oldest(&self) -> Option<Duration> {
        lock(&self.held).ages.take_oldest()
    }
}

impl<P> Drop for Source<P> {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            self.ending.wait(thread);
        }
    }
}

/// A track stays whole even when a thread panics while it holds it: at worst one picture is gone.
fn lock<P>(held: &Mutex<Held<P>>) -> MutexGuard<'_, Held<P>> {
    held.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Reception<O, P, K, E> {
    name: String,
    origin: O,
    grid: Grid,
    held: Arc<Mutex<Held<P>>>,
    ending: Arc<Ending>,
    keep: K,
    /// Why nothing comes, so that the log tells it once.
    trouble: String,
    /// The same of the last picture that was refused.
    refused: Option<E>,
    /// What the receivers before this one counted, and the pictures that were refused.
    before: Traffic,
    missing: Missing,
}

impl<O, P, K, E> Reception<O, P, K, E>
where
    O: Origin,
    K: FnMut(&Arrived) -> Result<P, E>,
    E: Display + PartialEq,
{
    /// Receives until the source is stopped, whatever happens to one receiver.
    fn run(mut self, mut open: Option<Box<dyn Arrivals>>) {
        while !self.ending.is_told() {
            let begun = Instant::now();
            let received = AssertUnwindSafe(|| self.receive(open.take()));
            // The panic itself is in the log already. What it may have left half done is the receiver, and
            // that is gone with it.
            let done =
                catch_unwind(received).unwrap_or_else(|_| Err(anyhow!("the receiver broke")));
            if let Err(why) = done {
                self.tell(format!("{why:#}"));
            }
            loop {
                let left = AGAIN.saturating_sub(begun.elapsed());
                if left.is_zero() || self.ending.is_told() {
                    break;
                }
                thread::sleep(left.min(PATIENCE));
            }
        }
    }

    /// Receives until the source is stopped or the receiver is of no use any more.
    fn receive(&mut self, open: Option<Box<dyn Arrivals>>) -> anyhow::Result<()> {
        let mut arrivals = match open {
            Some(open) => open,
            None => self.origin.open(&self.name)?,
        };
        self.before = lock(&self.held).traffic;
        self.missing.begin();
        while !self.ending.is_told() {
            let mut came = None;
            if let Some(arrived) = arrivals.next(PATIENCE)? {
                self.tell(String::new());
                self.put(&arrived);
                came = Some(self.grid.slot_of_stamp(arrived.stamp));
            }
            let now = arrivals.traffic();
            let mut traffic = self.before.and(now);
            if self.origin.fills_every_slot() {
                if let Some(slot) = came {
                    self.missing.came(slot, Moment::now(), &now, self.grid);
                }
                traffic.lost = Some(self.missing.lost());
                traffic.cut = self.missing.cut();
                traffic.unsent = self.missing.unsent();
            }
            let before = std::mem::replace(&mut lock(&self.held).traffic, traffic);
            if let Some(n) = NonZeroU64::new(traffic.cut.saturating_sub(before.cut)) {
                warn!(
                    "{}: {n} pictures that it sent were lost around a long pause",
                    self.name
                );
            }
        }
        Ok(())
    }

    /// Says once why nothing comes, and that something comes again.
    fn tell(&mut self, trouble: String) {
        if self.trouble != trouble {
            match trouble.as_str() {
                "" => info!("{}: its pictures come again", self.name),
                why => warn!("{}: {why}, it is tried again", self.name),
            }
            self.trouble = trouble;
        }
    }

    fn put(&mut self, arrived: &Arrived) {
        let refused = match (self.keep)(arrived) {
            Ok(picture) => {
                let slot = self.grid.slot_of_stamp(arrived.stamp);
                let now = Ticks::now();
                let age = Duration::from_nanos(now.saturating_sub(arrived.stamp) * 100);
                let mut held = lock(&self.held);
                held.ages.push(age);
                held.track.put(slot, self.grid.slot_at(now), picture);
                None
            }
            Err(e) => {
                self.before.left_out += 1;
                Some(e)
            }
        };
        if self.refused != refused {
            match &refused {
                Some(e) => warn!("{}: {e}", self.name),
                None => info!("{}: its pictures are taken again", self.name),
            }
            self.refused = refused;
        }
    }
}
