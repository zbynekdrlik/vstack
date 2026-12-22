//! A reader that finds its writer again by itself.

use std::time::{Duration, Instant};

use crate::reader::{Asking, ANSWER_WITHIN};
use crate::{ShareError, ShareName, ShareReader};

/// The longest pause between two attempts.
const MAX_PAUSE: Duration = Duration::from_secs(3600);

/// What [`Reconnecting::wait`] saw.
#[derive(Debug)]
pub enum Event {
    /// There is a new connection. The writer's memory is new too: import
    /// [`ShareReader::take_descriptors`] and use nothing of the connection before. When that fails,
    /// ask for another connection with [`Reconnecting::connect_again`]. A picture may be there
    /// already.
    Connected,
    /// The writer offered a new picture.
    Fresh,
    /// Nothing happened within the time.
    Quiet,
    /// The connection ended, or an attempt to connect failed (then once per pause). The next attempt
    /// comes by itself, whatever the reason.
    Down(ShareError),
}

/// A [`ShareReader`] that connects again after its writer went. The first attempt is made in the
/// first [`Reconnecting::wait`].
#[derive(Debug)]
pub struct Reconnecting {
    name: ShareName,
    pause: Duration,
    answer_within: Duration,
    state: State,
}

#[derive(Debug)]
enum State {
    /// Not connected; the next attempt is due at this time.
    Down(Instant),
    /// Connected, the answer is not there yet.
    Asking(Asking),
    Up(ShareReader),
}

impl Reconnecting {
    /// `pause`: the time from a failure to the next attempt, an hour at most.
    pub fn new(name: ShareName, pause: Duration) -> Self {
        Self {
            name,
            pause: pause.min(MAX_PAUSE),
            answer_within: ANSWER_WITHIN,
            state: State::Down(Instant::now()),
        }
    }

    /// The connection, `None` while there is none.
    pub fn reader(&self) -> Option<&ShareReader> {
        match &self.state {
            State::Up(reader) => Some(reader),
            _ => None,
        }
    }

    /// [`Reconnecting::reader`], to take its descriptors.
    pub fn reader_mut(&mut self) -> Option<&mut ShareReader> {
        match &mut self.state {
            State::Up(reader) => Some(reader),
            _ => None,
        }
    }

    /// Give this connection up and make a new one after the pause; [`Event::Connected`] says when it
    /// is there. For a program that could not open the pictures, for example because the card had no
    /// memory left for a moment: the descriptors are given once per connection, so without this it
    /// would stay connected to a writer it cannot read.
    pub fn connect_again(&mut self) {
        self.state = State::Down(Instant::now() + self.pause);
    }

    /// Wait up to `timeout` for the next event, connecting on the way when it is time. It never
    /// takes longer, also when a writer is there and does not answer.
    pub fn wait(&mut self, timeout: Duration) -> Event {
        let deadline = Instant::now().checked_add(timeout);
        match self.step(deadline) {
            Ok(event) => event,
            Err(why) => {
                self.state = State::Down(Instant::now() + self.pause);
                Event::Down(why)
            }
        }
    }

    fn step(&mut self, deadline: Option<Instant>) -> Result<Event, ShareError> {
        if let State::Up(reader) = &mut self.state {
            let woken = reader.wait_until(deadline)?;
            return Ok(if woken { Event::Fresh } else { Event::Quiet });
        }
        if let State::Down(due) = self.state {
            let until = deadline.map_or(due, |d| d.min(due));
            std::thread::sleep(until.saturating_duration_since(Instant::now()));
            if until < due {
                return Ok(Event::Quiet);
            }
            self.state = State::Asking(Asking::open(&self.name, self.answer_within)?);
        }
        if let State::Asking(asking) = &self.state {
            if !asking.wait(deadline)? {
                return Ok(Event::Quiet);
            }
        }
        // the answer is there: take the connection out of its state
        let down = State::Down(Instant::now());
        if let State::Asking(asking) = std::mem::replace(&mut self.state, down) {
            self.state = State::Up(asking.finish()?);
        }
        Ok(Event::Connected)
    }
}

#[cfg(test)]
#[path = "reconnect_tests.rs"]
mod tests;
