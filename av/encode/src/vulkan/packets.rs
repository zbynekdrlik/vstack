//! The finished packets, in the order of their pictures.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::task::{Context, Poll, Wake};
use std::thread::Thread;
use std::time::{Duration, Instant};

use pixelforge::{EncodeFuture, EncodedPacket};

use super::EncodeError;

/// How many packets may wait to be taken before the encoder refuses another picture: a second at 60.
pub const MAX_WAITING: usize = 60;

/// One picture of the stream: one access unit, with start codes (Annex B). A key picture has the
/// stream's parameter sets in front, so a decoder can start at it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    /// The picture's number in this stream, from 1.
    pub number: u64,
    /// The time the picture was handed over with.
    pub grid_ns: i64,
    pub key: bool,
    pub data: Vec<u8>,
}

/// The packets of one [`super::CardEncoder`].
#[derive(Debug)]
pub struct Packets(Queue<EncodeFuture>);

impl Packets {
    /// The next packet; `None` = it is not there within the time. After the encoder's end the
    /// packets it still wrote come, then [`EncodeError::Ended`].
    pub fn next_packet(&mut self, within: Duration) -> Result<Option<Packet>, EncodeError> {
        self.0.next_packet(within)
    }
}

/// A picture the library works on.
struct Handed<F> {
    number: u64,
    grid_ns: i64,
    packet: F,
}

/// The encoder's end.
pub(super) struct Hand<F> {
    to: Sender<Handed<F>>,
    waiting: Arc<AtomicUsize>,
    number: u64,
}

struct Queue<F> {
    from: Receiver<Handed<F>>,
    waiting: Arc<AtomicUsize>,
    /// The one that was not ready in time.
    first: Option<Handed<F>>,
}

impl<F> std::fmt::Debug for Queue<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} waiting", self.waiting.load(Ordering::Relaxed))
    }
}

pub(super) fn packets() -> (Hand<EncodeFuture>, Packets) {
    let (hand, queue) = queue();
    (hand, Packets(queue))
}

fn queue<F>() -> (Hand<F>, Queue<F>) {
    let (to, from) = std::sync::mpsc::channel();
    let waiting = Arc::new(AtomicUsize::new(0));
    let hand = Hand {
        to,
        waiting: waiting.clone(),
        number: 0,
    };
    let first = None;
    (
        hand,
        Queue {
            from,
            waiting,
            first,
        },
    )
}

impl<F> Hand<F> {
    /// Whether one more picture may go in. Asked before it does: a picture the encoder has seen
    /// cannot be left out of the stream.
    pub fn check(&self) -> Result<(), EncodeError> {
        // the receiver's end has the other one
        if Arc::strong_count(&self.waiting) == 1 {
            return Err(EncodeError::NobodyTakes);
        }
        if self.waiting.load(Ordering::Relaxed) < MAX_WAITING {
            Ok(())
        } else {
            Err(EncodeError::PacketsWait)
        }
    }

    /// Gives the picture's number.
    pub fn hand(&mut self, grid_ns: i64, packet: F) -> Result<u64, EncodeError> {
        self.number += 1;
        let number = self.number;
        self.waiting.fetch_add(1, Ordering::Relaxed);
        let handed = Handed {
            number,
            grid_ns,
            packet,
        };
        self.to.send(handed).map_err(|_| EncodeError::NobodyTakes)?;
        Ok(number)
    }
}

impl<F: Future<Output = pixelforge::error::Result<EncodedPacket>> + Unpin> Queue<F> {
    fn next_packet(&mut self, within: Duration) -> Result<Option<Packet>, EncodeError> {
        let from = Instant::now();
        let mut handed = match self.first.take() {
            Some(first) => first,
            None => match self.from.recv_timeout(within) {
                Ok(next) => next,
                Err(RecvTimeoutError::Timeout) => return Ok(None),
                Err(RecvTimeoutError::Disconnected) => return Err(EncodeError::Ended),
            },
        };
        let left = within.saturating_sub(from.elapsed());
        let Some(written) = wait_for(&mut handed.packet, left) else {
            self.first = Some(handed);
            return Ok(None);
        };
        self.waiting.fetch_sub(1, Ordering::Relaxed);
        let written = written.map_err(EncodeError::library)?;
        Ok(Some(Packet {
            number: handed.number,
            grid_ns: handed.grid_ns,
            key: written.is_key_frame(),
            data: written.data,
        }))
    }
}

struct Unpark(Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// Wait on this thread until `future` is ready; `None` = not within the time.
fn wait_for<F: Future + Unpin>(future: &mut F, within: Duration) -> Option<F::Output> {
    let from = Instant::now();
    let waker = Arc::new(Unpark(std::thread::current())).into();
    let mut context = Context::from_waker(&waker);
    loop {
        if let Poll::Ready(output) = Pin::new(&mut *future).poll(&mut context) {
            return Some(output);
        }
        let left = within.saturating_sub(from.elapsed());
        if left.is_zero() {
            return None;
        }
        std::thread::park_timeout(left);
    }
}

#[cfg(test)]
#[path = "packets_tests.rs"]
mod tests;
