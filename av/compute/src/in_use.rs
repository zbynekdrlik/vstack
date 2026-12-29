use std::mem::ManuallyDrop;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::Card;

/// What the card may still use for the work of one lane, such as a [`Kit`](crate::Kit). Dropping it
/// gives nothing back.
pub struct InUse<T> {
    things: ManuallyDrop<T>,
    lane: usize,
    // After the things, which are of this card.
    card: Arc<Card>,
}

/// So long a wait of the thread for a card that hangs lasts.
const TURN: Duration = Duration::from_secs(1);

impl<T: Send + 'static> InUse<T> {
    /// The things are given back in their own order, a tuple from the left to the right.
    pub fn new(card: &Arc<Card>, lane: usize, things: T) -> Self {
        Self {
            things: ManuallyDrop::new(things),
            lane,
            card: Arc::clone(card),
        }
    }

    /// Gives everything back when the card is done with it. For a card that needs longer than
    /// `patience` a thread does the waiting: destroying what the card may still use is not allowed,
    /// and waiting longer would hold up the one who lets go. A program that ends just when that
    /// thread closes the card can crash in the driver.
    pub fn let_go(self, patience: Duration) {
        if self.card.finished(self.lane, patience) {
            drop(ManuallyDrop::into_inner(self.things));
        } else {
            self.leave();
        }
    }

    /// The same for a card that hangs, by one who cannot wait at all.
    pub fn leave(self) {
        let (card, lane) = (self.card.name(), self.lane);
        tracing::error!(card, lane, "the card hangs, its memory stays taken");
        let waiting = thread::Builder::new()
            .name("hanging-card".into())
            .spawn(move || {
                self.give_back();
                tracing::info!("the card that hung is done");
            });
        if let Err(e) = waiting {
            tracing::error!("nobody waits for the card, its memory is lost: {e}");
        }
    }

    /// Waits for the card, for ever if it must be, and only then gives everything back.
    pub fn give_back(self) {
        while !self.card.finished(self.lane, TURN) {
            // Not every failure of the wait takes its time.
            thread::sleep(Duration::from_millis(100));
        }
        drop(ManuallyDrop::into_inner(self.things));
    }
}
