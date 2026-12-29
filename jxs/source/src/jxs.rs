//! JPEG XS as an origin.

use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context};
use camera_box_jxs::jxs_link::SenderSays;
use camera_box_jxs::jxs_recv::{JxsReceiver, ReceiverConfig};
use tracing::{info, warn};

use crate::origin::{Arrivals, Arrived, Origin, Resends, Traffic, Volume};
use crate::picture::{Decoded, Picture, Size};

/// How long datagrams may come without a picture before the receiver is of no use.
const NO_USE: Duration = Duration::from_secs(2);

/// When no datagram comes for so long, nothing is wrong with the receiver.
const SILENCE: Duration = Duration::from_millis(500);

/// After a silence the sender says something new in this time, or what it said before is still right.
const SAYS: Duration = Duration::from_secs(3);

/// So many pictures wait for a whole one after a silence. Then they are shown as damaged: most of the old parts are
/// gone, and a way on which nothing comes whole is seen.
const WITHHELD: u32 = 30;

/// A sender of JPEG XS, and how its pictures are received. It sends one for every slot of the grid.
/// A clone has the same switch for half of the size.
#[derive(Clone, Debug)]
pub struct JpegXs {
    config: ReceiverConfig,
    is_small: Arc<AtomicBool>,
}

impl JpegXs {
    pub fn new(config: ReceiverConfig) -> Self {
        Self {
            config,
            is_small: Arc::default(),
        }
    }

    /// The switch between all of the size and half of it.
    pub fn half_size(&self) -> HalfSize {
        HalfSize(Arc::clone(&self.is_small))
    }
}

impl Origin for JpegXs {
    fn open(&self, name: &str) -> anyhow::Result<Box<dyn Arrivals>> {
        Ok(Box::new(Jxs::open(name, self)?))
    }

    /// An address in use is a wrong setting.
    fn has_to_open(&self) -> bool {
        true
    }

    fn fills_every_slot(&self) -> bool {
        true
    }
}

/// Switches how much of a picture is decoded, at any time and from any thread. A small picture costs less.
#[derive(Clone, Debug)]
pub struct HalfSize(Arc<AtomicBool>);

impl HalfSize {
    /// From the next picture on only half of the width and of the height is decoded, or all of it again.
    pub fn set(&self, is_enough: bool) {
        self.0.store(is_enough, Ordering::Relaxed);
    }
}

/// It takes only the first sender it hears, so a spare one with another number needs a new receiver. One to which
/// nothing comes is kept: only it knows then how many pictures the sender has sent meanwhile.
struct Jxs {
    /// Of the sender, for the log.
    name: String,
    receiver: JxsReceiver,
    /// How long a picture waits for what is missing, in ms.
    hold: u32,
    /// Whether half of its size is enough now.
    is_small: Arc<AtomicBool>,
    /// Whether only half of the last picture was decoded.
    was_small: bool,
    /// How many pixels the sender sent in the last picture.
    pixels: u64,
    hearing: Hearing,
}

impl Jxs {
    fn open(name: &str, origin: &JpegXs) -> anyhow::Result<Self> {
        let config = origin.config;
        let receiver = JxsReceiver::bind(config).with_context(|| config.listen.to_string())?;
        info!("{name}: {}", receiver.listen_line()?);
        Ok(Self {
            name: name.to_owned(),
            receiver,
            hold: config.hold_ms,
            is_small: Arc::clone(&origin.is_small),
            was_small: false,
            pixels: 0,
            hearing: Hearing::new(Instant::now()),
        })
    }
}

impl Arrivals for Jxs {
    fn next(&mut self, within: Duration) -> anyhow::Result<Option<Arrived<'_>>> {
        let datagrams = self.receiver.totals().datagrams;
        if self.hearing.is_of_no_use(datagrams, Instant::now()) {
            bail!("no more pictures");
        }
        if let Some(line) = self.receiver.take_window_line() {
            info!("{}: {line}", self.name);
            let error = self.receiver.take_last_error();
            if let Some(e) = error.filter(|e| self.hearing.is_new(e)) {
                warn!("{}: {e}", self.name);
            }
        }
        self.receiver
            .set_small(self.is_small.load(Ordering::Relaxed));
        let Some(frame) = self.receiver.poll(within)? else {
            return Ok(None);
        };
        self.hearing.useful = Instant::now();
        if !self.hearing.is_readable(frame.lost_slices) {
            return Ok(None);
        }
        if let Some(n) = self.hearing.withheld() {
            warn!(
                "{}: {n} pictures after a silence were not shown, none was whole",
                self.name
            );
        }
        if frame.small != self.was_small {
            self.was_small = frame.small;
            let part = if frame.small { "half" } else { "all" };
            info!("{}: {part} of its size is decoded", self.name);
        }
        let planes = &frame.planes;
        let picture = Picture {
            y: planes.y(),
            u: planes.u(),
            v: planes.v(),
        };
        let (times, picture) = match frame.small {
            true => (2, Decoded::Half(picture)),
            false => (1, Decoded::Whole(picture)),
        };
        let size = Size {
            width: planes.width() * times,
            height: planes.height() * times,
        };
        self.pixels = u64::from(size.width) * u64::from(size.height);
        Ok(Some(Arrived {
            stamp: frame.timecode_100ns,
            size,
            picture,
        }))
    }

    fn traffic(&mut self) -> Traffic {
        let totals = self.receiver.totals();
        let unreadable = [totals.undecodable_frames, self.hearing.unread];
        // It holds nothing when it has no reserve.
        let held = self.receiver.hold_counts().unwrap_or_default();
        let said = self.receiver.take_hold_stats().sender;
        Traffic {
            received: self.hearing.read,
            damaged: Some(self.hearing.damaged),
            // It knows nothing of the time before it was opened, so all of them are counted by their times.
            lost: said.map(|said| lost_on_way(said.lost, unreadable)),
            cut: 0,
            unsent: said.map(|said| said.left_out),
            has_signal: said.and_then(|said| self.hearing.signal(said, Instant::now())),
            left_out: totals.dropped_unread,
            resends: Some(Resends {
                resend_hold_ms: self.hold,
                asked: held.asked_datagrams,
                asked_slices: held.asked_slices,
                recovered: held.recovered,
                too_late: held.too_late,
            }),
            volume: Some(Volume {
                bytes: totals.bytes,
                pictures: totals.frames + totals.undecodable_frames + totals.dropped_unread,
                pixels: self.pixels,
            }),
        }
    }
}

/// Whether something comes to a receiver, and whether it makes pictures of it.
struct Hearing {
    /// So many datagrams had come when more of them were seen the last time.
    datagrams: u64,
    heard: Instant,
    is_silent: bool,
    /// When the last picture came, or when there was nothing to receive.
    useful: Instant,
    /// The picture before this one is from before a silence.
    is_after_silence: bool,
    /// So many pictures were not shown because of that.
    withheld: u32,
    /// The pictures that are shown, and those of them with a part missing.
    read: u64,
    damaged: u64,
    /// Those that are not shown, because nobody has what is missing in them.
    unread: u64,
    /// What the sender had said when it was silent, and until when that is not told.
    old: Option<(SenderSays, Instant)>,
    /// What went wrong the last time while it was silent.
    trouble: String,
}

impl Hearing {
    fn new(now: Instant) -> Self {
        Self {
            datagrams: 0,
            heard: now,
            is_silent: false,
            useful: now,
            is_after_silence: false,
            withheld: 0,
            read: 0,
            damaged: 0,
            unread: 0,
            old: None,
            trouble: String::new(),
        }
    }

    /// So many datagrams have come until now.
    fn is_of_no_use(&mut self, datagrams: u64, now: Instant) -> bool {
        if datagrams != self.datagrams {
            self.datagrams = datagrams;
            self.heard = now;
        }
        self.is_silent = now - self.heard >= SILENCE;
        if self.is_silent {
            self.useful = now;
            self.is_after_silence = true;
        } else {
            self.trouble.clear();
        }
        now - self.useful >= NO_USE
    }

    /// Whether a picture can be shown that came with so many parts missing. They were taken from the picture before
    /// it.
    fn is_readable(&mut self, missing: u32) -> bool {
        self.is_after_silence &= missing > 0 && self.withheld < WITHHELD;
        if self.is_after_silence {
            self.withheld += 1;
            self.unread += 1;
        } else {
            self.read += 1;
            self.damaged += u64::from(missing > 0);
        }
        !self.is_after_silence
    }

    /// How many were not shown before this one, if some were.
    fn withheld(&mut self) -> Option<NonZeroU32> {
        NonZeroU32::new(std::mem::take(&mut self.withheld))
    }

    /// Whether the box that sends gets a picture from its camera, by the last that it said. While it is silent, and until
    /// it says something new, nobody knows.
    fn signal(&mut self, said: SenderSays, now: Instant) -> Option<bool> {
        if self.is_silent {
            self.old = Some((said, now + SAYS));
        }
        self.old = self.old.filter(|(old, until)| *old == said && now < *until);
        said.signal.filter(|_| self.old.is_none())
    }

    /// Whether this trouble is worth a line in the log. While the way is cut, the receiver goes on trying.
    fn is_new(&mut self, trouble: &str) -> bool {
        let is_known = self.is_silent && self.trouble == trouble;
        trouble.clone_into(&mut self.trouble);
        !is_known
    }
}

/// The pictures that the sender sent and nobody could use. For the sender, one that came and could not be read is no
/// lost one.
fn lost_on_way(lost: u64, unreadable: [u64; 2]) -> u64 {
    lost + unreadable.iter().sum::<u64>()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_receiver_is_given_up_when_something_comes_and_no_picture() {
        let begun = Instant::now();
        let mut hearing = Hearing::new(begun);
        let mut at = |ms, datagrams| {
            let is_of_no_use = hearing.is_of_no_use(datagrams, begun + Duration::from_millis(ms));
            (is_of_no_use, hearing.is_silent)
        };
        // Nothing has come yet. That can last.
        assert_eq!(at(499, 0), (false, false));
        assert_eq!(at(500, 0), (false, true));
        assert_eq!(at(60_000, 0), (false, true));
        // Now something comes, with a short pause in it.
        assert_eq!(at(60_100, 40), (false, false));
        assert_eq!(at(60_599, 40), (false, false));
        assert_eq!(at(61_000, 90), (false, false));
        assert_eq!(at(61_999, 91), (false, false));
        assert_eq!(at(62_000, 92), (true, false));
        // The way is cut, and it is whole again.
        assert_eq!(at(62_500, 92), (false, true));
        assert_eq!(at(90_000, 92), (false, true));
        assert_eq!(at(90_010, 93), (false, false));
        assert_eq!(at(91_999, 200), (false, false));
        assert_eq!(at(92_000, 201), (true, false));
    }

    /// A receiver to which nothing has come for as long as that counts as a silence.
    fn silent(begun: Instant) -> Hearing {
        let mut hearing = Hearing::new(begun);
        assert!(!hearing.is_of_no_use(1, begun));
        assert!(!hearing.is_of_no_use(1, begun + SILENCE));
        hearing
    }

    #[test]
    fn after_a_silence_a_whole_picture_is_awaited_for_a_second() {
        let begun = Instant::now();
        let mut hearing = Hearing::new(begun);
        assert!(hearing.is_readable(2) && hearing.is_readable(0));
        assert_eq!((hearing.read, hearing.damaged, hearing.unread), (2, 1, 0));
        assert_eq!(hearing.withheld(), None);

        let mut hearing = silent(begun);
        let shown = [2, 1, 0, 2].map(|n| hearing.is_readable(n));
        assert_eq!(shown, [false, false, true, true]);
        assert_eq!((hearing.read, hearing.damaged, hearing.unread), (2, 1, 2));
        assert_eq!(hearing.withheld(), NonZeroU32::new(2));
        assert_eq!(hearing.withheld(), None, "it is told once");

        let mut hearing = silent(begun);
        let shown = (0..40).filter(|_| hearing.is_readable(1)).count();
        assert_eq!(shown, 10);
        assert_eq!(
            (hearing.read, hearing.damaged, hearing.unread),
            (10, 10, 30)
        );
    }

    #[test]
    fn what_was_said_before_a_silence_is_told_when_nothing_else_is_said_for_long() {
        let said = |lost, signal| SenderSays {
            left_out: 0,
            lost,
            signal: Some(signal),
        };
        let begun = Instant::now();
        let end = begun + SILENCE;
        let ms = Duration::from_millis;
        let mut hearing = Hearing::new(begun);
        assert_eq!(hearing.signal(said(0, false), begun), Some(false));
        let after = |words: &[(u64, bool, u64)]| {
            let mut hearing = silent(begun);
            assert_eq!(hearing.signal(said(0, false), end), None);
            assert!(!hearing.is_of_no_use(2, end));
            let mut told = |(lost, signal, at): &(u64, bool, u64)| {
                hearing.signal(said(*lost, *signal), end + ms(*at))
            };
            words.iter().map(&mut told).collect::<Vec<_>>()
        };
        assert_eq!(
            after(&[(0, false, 2999), (0, false, 3000)]),
            [None, Some(false)]
        );
        let words = [(0, false, 40), (20, true, 41), (20, true, 42)];
        assert_eq!(after(&words), [None, Some(true), Some(true)]);
        // It has lost its signal again.
        assert_eq!(
            after(&[(20, true, 1), (20, false, 2)]),
            [Some(true), Some(false)]
        );
    }

    #[test]
    fn the_same_trouble_is_told_once_in_a_silence() {
        let begun = Instant::now();
        let mut hearing = Hearing::new(begun);
        assert!(hearing.is_new("no route"));
        assert!(hearing.is_new("no route"));
        let mut hearing = silent(begun);
        let told = ["no route", "no route", "no buffers", "no buffers"];
        assert_eq!(
            told.map(|it| hearing.is_new(it)),
            [true, false, true, false]
        );
        assert!(!hearing.is_of_no_use(2, begun + SILENCE));
        assert!(!hearing.is_of_no_use(2, begun + 2 * SILENCE));
        assert!(hearing.is_new("no buffers"), "in the next one it is news");
    }

    #[test]
    fn a_picture_that_could_not_be_read_was_sent_too() {
        assert_eq!(lost_on_way(3, [2, 0]), 5);
        assert_eq!(lost_on_way(0, [2, 7]), 9);
    }
}
