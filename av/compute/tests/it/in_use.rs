use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use card_compute::{InUse, Kit};

use crate::common::{card, Gate, LIMIT, SHORT};

/// Tells when it is given back.
struct Told(Sender<()>);

impl Drop for Told {
    fn drop(&mut self) {
        self.0.send(()).unwrap();
    }
}

fn told() -> (Told, Receiver<()>) {
    let (send, receive) = channel();
    (Told(send), receive)
}

#[test]
fn what_the_card_is_done_with_is_given_back_at_once() {
    let card = card(1);
    let (thing, given_back) = told();
    InUse::new(&card, 0, (Kit::new(&card), thing)).let_go(Duration::ZERO);
    assert!(given_back.try_recv().is_ok());
    assert_eq!(Arc::strong_count(&card), 1);
}

#[test]
fn a_card_that_hangs_keeps_what_it_uses() {
    let card = card(1);
    let gate = Gate::close(&card, 0);
    let (thing, given_back) = told();
    InUse::new(&card, 0, (Kit::new(&card), thing)).let_go(SHORT);
    assert!(given_back.recv_timeout(SHORT).is_err());
    // A thread waits for the card, and gives it back.
    drop(gate);
    given_back.recv_timeout(LIMIT).unwrap();
    // The card too. A program that ends while a thread closes a card can crash in the driver.
    let started = Instant::now();
    while Arc::strong_count(&card) > 1 && started.elapsed() < LIMIT {
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(Arc::strong_count(&card), 1);
}

#[test]
fn nothing_is_given_back_by_dropping_it() {
    let card = card(1);
    let (thing, given_back) = told();
    drop(InUse::new(&card, 0, thing));
    assert!(given_back.try_recv().is_err());
}

#[test]
fn one_who_has_time_waits_for_the_card() {
    let card = card(1);
    let gate = Gate::close(&card, 0);
    let (thing, given_back) = told();
    let in_use = InUse::new(&card, 0, thing);
    let waiting = thread::spawn(move || in_use.give_back());
    // Longer than one turn of the wait.
    assert!(given_back
        .recv_timeout(Duration::from_millis(1200))
        .is_err());
    drop(gate);
    waiting.join().unwrap();
    assert!(given_back.try_recv().is_ok());
}
