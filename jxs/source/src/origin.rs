//! What a source receives from, and what it says of its pictures.

use std::time::Duration;

use crate::picture::{Decoded, Size};

/// Where the pictures of a source come from. It is opened anew when the last receiver is of no use any more.
pub trait Origin: Send + 'static {
    /// `name` is the one of the source, for the log.
    fn open(&self, name: &str) -> anyhow::Result<Box<dyn Arrivals>>;

    /// Whether the first opening has to work. Then an error in it is one of [`crate::Source::start`], as when a port is
    /// in use. Otherwise the sender may come later, and the source goes on trying.
    fn has_to_open(&self) -> bool;

    /// Whether the sender has a picture for every slot of the grid. Only then those that are not here are lost.
    fn fills_every_slot(&self) -> bool;
}

/// The pictures of a sender, one after another.
pub trait Arrivals: Send {
    /// Waits for the next one. After an error it is of no use any more.
    fn next(&mut self, within: Duration) -> anyhow::Result<Option<Arrived<'_>>>;

    /// What was counted since it was opened. The counts only grow.
    ///
    /// `lost` and `unsent` are what the sender says. The source finds out itself which pictures are not here, and puts
    /// that in the place of `lost`, `cut` and `unsent`; when the sender does not fill every slot, it tells none of them.
    fn traffic(&mut self) -> Traffic;
}

/// A picture that came.
#[derive(Clone, Copy, Debug)]
pub struct Arrived<'a> {
    /// When it was captured, in 100 ns since the Unix epoch.
    pub stamp: u64,
    /// What the sender sends, however much of it was decoded.
    pub size: Size,
    pub picture: Decoded<'a>,
}

/// The parts of the pictures that did not come, and the sender was asked for them again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Resends {
    /// How long a picture waits for what is missing, in ms. With 0 nothing is asked again.
    pub resend_hold_ms: u32,
    /// Since the start, as the numbers below: the packets that were asked for again.
    pub asked: u64,
    /// The slices of a picture of which nothing came, so that nobody knows how many packets they were.
    pub asked_slices: u64,
    /// The packets that came after they were asked for, and in time.
    pub recovered: u64,
    /// The slices that were not whole in time although they were asked for.
    pub too_late: u64,
}

/// How much came. The bits a pixel say how well the pictures are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Volume {
    /// Without the headers of the packets.
    pub bytes: u64,
    /// So many pictures they were, with those that nobody read.
    pub pictures: u64,
    /// The size of the newest one. 0 before the first.
    pub pixels: u64,
}

/// What came from a sender and what did not.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Traffic {
    /// Pictures that came and were read, the damaged ones too.
    pub received: u64,
    /// Those that came with a part missing. `None` when the way does not say it, as below.
    pub damaged: Option<u64>,
    /// Pictures that never came or could not be read. One receiver knows only of those that the sender says were lost
    /// on the way.
    pub lost: Option<u64>,
    /// Those of them that it sent while nothing came for more than ten seconds.
    pub cut: u64,
    /// Those of them that the sender did not send, when it says so.
    pub unsent: Option<u64>,
    /// Whether the box that sends gets a picture from its camera.
    pub has_signal: Option<bool>,
    /// Pictures that came and got no place on the grid: nobody read them in time, or they were refused.
    pub left_out: u64,
    pub resends: Option<Resends>,
    /// Only JPEG XS has it.
    pub volume: Option<Volume>,
}

impl Traffic {
    /// Together with what the next receiver has counted. No receiver knows all that was lost.
    pub(crate) fn and(self, next: Self) -> Self {
        let damaged = next.damaged.map(|n| self.damaged.unwrap_or(0) + n);
        let resends = next.resends.map(|next| {
            let before = self.resends.unwrap_or_default();
            Resends {
                resend_hold_ms: next.resend_hold_ms,
                asked: before.asked + next.asked,
                asked_slices: before.asked_slices + next.asked_slices,
                recovered: before.recovered + next.recovered,
                too_late: before.too_late + next.too_late,
            }
        });
        let volume = next.volume.map(|next| {
            let before = self.volume.unwrap_or_default();
            Volume {
                bytes: before.bytes + next.bytes,
                pictures: before.pictures + next.pictures,
                pixels: next.pixels,
            }
        });
        Self {
            received: self.received + next.received,
            damaged,
            lost: None,
            cut: 0,
            unsent: None,
            has_signal: next.has_signal,
            left_out: self.left_out + next.left_out,
            resends,
            volume,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_another_receiver_counted_is_added() {
        let traffic = |n| Traffic {
            received: n,
            damaged: Some(n + 1),
            lost: None,
            cut: 0,
            unsent: None,
            has_signal: Some(n > 1),
            left_out: n + 2,
            resends: Some(Resends {
                resend_hold_ms: 27,
                asked: n + 3,
                asked_slices: n + 4,
                recovered: n + 5,
                too_late: n + 6,
            }),
            volume: Some(Volume {
                bytes: n + 7,
                pictures: n + 8,
                pixels: 2_073_600,
            }),
        };
        let both = Traffic {
            received: 101,
            damaged: Some(103),
            lost: None,
            cut: 0,
            unsent: None,
            has_signal: Some(true),
            left_out: 105,
            resends: Some(Resends {
                resend_hold_ms: 27,
                asked: 107,
                asked_slices: 109,
                recovered: 111,
                too_late: 113,
            }),
            volume: Some(Volume {
                bytes: 115,
                pictures: 117,
                pixels: 2_073_600,
            }),
        };
        assert_eq!(traffic(1).and(traffic(100)), both);
        assert_eq!(Traffic::default().and(traffic(1)), traffic(1));
        let ndi = Traffic::default();
        assert_eq!(ndi.and(ndi), ndi, "it says nothing of them");
    }
}
