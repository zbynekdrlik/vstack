//! Locks that a dead program left behind, and those that a living one keeps.

use super::super::lock::{holder, holder_of_the_list, End, Sentinel};
use super::*;
use crate::lock::Holder;
use crate::state::PATIENCE;
use spout_names::{lock_of, lock_of_the_picture, LIST};
use std::sync::mpsc::{channel, Sender as Tell};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::core::{Owned, HSTRING};
use windows::Win32::Foundation::{HANDLE, WAIT_ABANDONED, WAIT_EVENT, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};

/// Opens the lock, or makes it as Spout does.
fn open(name: &str) -> Owned<HANDLE> {
    // SAFETY: the name lives as long as the call, and what is opened is only here.
    unsafe { Owned::new(CreateMutexW(None, false, &HSTRING::from(name)).unwrap()) }
}

fn wait(lock: &Owned<HANDLE>, limit_ms: u32) -> WAIT_EVENT {
    // SAFETY: it is open.
    unsafe { WaitForSingleObject(**lock, limit_ms) }
}

fn give(lock: &Owned<HANDLE>) {
    // SAFETY: it is open.
    unsafe { ReleaseMutex(**lock) }.unwrap();
}

/// A lock that this thread has until it is dropped.
pub struct Ours(Owned<HANDLE>);

impl Ours {
    pub fn take(name: &str, limit_ms: u32) -> Ours {
        let lock = open(name);
        let wait = wait(&lock, limit_ms);
        // A test before this one may have failed and died with it.
        assert!(
            [WAIT_OBJECT_0, WAIT_ABANDONED].contains(&wait),
            "{name}: {wait:?}"
        );
        Ours(lock)
    }
}

impl Drop for Ours {
    fn drop(&mut self) {
        give(&self.0);
    }
}

/// Another program that has a lock: a thread, which is the same to Windows.
pub struct Other {
    end: Tell<bool>,
    thread: JoinHandle<()>,
}

impl Other {
    pub fn takes(name: &str) -> Other {
        let name = name.to_owned();
        let (end, word) = channel();
        let (tell, has_it) = channel();
        let thread = std::thread::spawn(move || {
            let lock = open(&name);
            let _ = tell.send(wait(&lock, 5_000));
            if word.recv() == Ok(true) {
                give(&lock);
            }
        });
        assert_eq!(has_it.recv().unwrap(), WAIT_OBJECT_0);
        Other { end, thread }
    }

    pub fn gives_back(self) {
        self.end.send(true).unwrap();
        self.thread.join().unwrap();
    }

    fn dies(self) {
        self.end.send(false).unwrap();
        self.thread.join().unwrap();
    }
}

/// Leaves a lock behind, as a program that died with it. It is there as long as what this returns.
fn left_behind(name: &str) -> Owned<HANDLE> {
    let lock = open(name);
    Other::takes(name).dies();
    lock
}

/// What another program finds that waits for the lock: `WAIT_OBJECT_0` it is free,
/// `WAIT_ABANDONED` it was left behind and nobody took it since then, `WAIT_TIMEOUT` it is kept.
fn found_by_others(name: &str) -> WAIT_EVENT {
    let name = name.to_owned();
    let look = move || {
        let lock = open(&name);
        let wait = wait(&lock, 300);
        if wait != WAIT_TIMEOUT {
            give(&lock);
        }
        wait
    };
    std::thread::spawn(look).join().unwrap()
}

/// This program, as the holder of a lock is told.
fn this_program() -> Holder {
    let exe = std::env::current_exe().unwrap();
    Holder::new(std::process::id(), exe.to_str())
}

fn same(holder: Option<impl ToString>) -> bool {
    let lower = |text: String| text.to_lowercase();
    holder.map(|h| lower(h.to_string())) == Some(lower(this_program().to_string()))
}

#[test]
fn the_list_of_a_dead_program_is_given_back() {
    let _turn = alone();
    let list = lock_of(LIST);
    let _open = left_behind(&list);
    let _sender = sender("spout-out test dead list");
    assert_eq!(found_by_others(&list), WAIT_OBJECT_0);
}

#[test]
fn the_entry_of_a_dead_program_is_given_back() {
    let _turn = alone();
    let name = "spout-out test dead entry";
    let picture = Rgba::waves(8, 8, 0);
    let mut first = sender(name);
    first.send(picture.picture()).unwrap();
    let lock = lock_of(name);
    let _open = left_behind(&lock);
    // The next sender looks at all entries, finds this one so, and drops it from the list.
    let _second = sender("spout-out test looks");
    assert_eq!(found_by_others(&lock), WAIT_OBJECT_0);
}

#[test]
fn a_program_that_died_with_the_list_and_an_entry_blocks_neither() {
    let _turn = alone();
    let name = "spout-out test dead both";
    let picture = Rgba::waves(8, 8, 0);
    let mut first = sender(name);
    first.send(picture.picture()).unwrap();
    let locks = [lock_of(LIST), lock_of(name)];
    let _open = locks.each_ref().map(|lock| left_behind(lock));
    let _second = sender("spout-out test looks at both");
    for lock in &locks {
        assert_eq!(found_by_others(lock), WAIT_OBJECT_0, "{lock}");
    }
}

#[test]
fn the_picture_of_a_dead_program_is_given_back() {
    let _turn = alone();
    let name = "spout-out test dead picture";
    let picture = Rgba::waves(8, 8, 0);
    let mut sender = sender(name);
    sender.send(picture.picture()).unwrap();
    let lock = lock_of_the_picture(name);
    let _open = left_behind(&lock);
    let next = Rgba::waves(8, 8, 1);
    assert!(sender.send(next.picture()).unwrap().left_out);
    assert_eq!(found_by_others(&lock), WAIT_OBJECT_0);
    assert!(!sender.send(next.picture()).unwrap().left_out);
    assert!(
        received(name) == next.premultiplied(),
        "and the pictures go on"
    );
}

#[test]
fn a_kept_picture_ends_the_sender_and_a_new_one_works() {
    let _turn = alone();
    let name = "spout-out test kept picture";
    let picture = Rgba::waves(8, 8, 0);
    let mut old = sender(name);
    old.send(picture.picture()).unwrap();
    let other = Other::takes(&lock_of_the_picture(name));
    let start = Instant::now();
    let (time, why, holder) = refusal(&mut old, PATIENCE + 5);
    assert_eq!((time, why), (PATIENCE, KEPT));
    assert!(same(holder), "it is named");
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!((listed(name), there(name)), (0, None));
    other.gives_back();
    drop(old);
    sender(name).send(picture.picture()).unwrap();
}

#[test]
fn a_kept_list_is_told_with_its_holder() {
    let _turn = alone();
    let name = "spout-out test kept list";
    let mut sender = sender(name);
    let other = Other::takes(&lock_of(LIST));
    let sent = sender.send(Rgba::waves(8, 8, 0).picture()).unwrap();
    assert!(!sent.listed, "nobody knows whether others find it");
    let (_, why, holder) = refusal(&mut sender, 3 * PATIENCE);
    let of_the_list = holder_of_the_list();
    other.gives_back();
    assert_eq!(why, UNREADABLE);
    assert!(same(holder) && same(of_the_list));
    assert_eq!(holder_of_the_list(), None);
    drop(sender);
    assert_eq!(listed(name), 0);
}

#[test]
fn a_list_that_somebody_reads_does_not_stop_the_pictures() {
    let _turn = alone();
    let mut sender = sender("spout-out test busy list");
    let picture = Rgba::waves(8, 8, 0);
    sender.send(picture.picture()).unwrap();
    let other = Other::takes(&lock_of(LIST));
    for _ in 0..2 * LOOK {
        let sent = sender.send(picture.picture()).unwrap();
        assert!(!sent.listed_again && !sent.left_out, "{sent:?}");
    }
    other.gives_back();
}

#[test]
fn only_somebody_else_is_a_holder() {
    let name = "spout-out test holder";
    assert_eq!(holder(name), None, "there is no such lock");
    let _open = open(name);
    assert_eq!(holder(name), None, "it is free");
    let ours = Ours::take(name, 0);
    assert_eq!(holder(name), None, "it is ours");
    drop(ours);
    let other = Other::takes(name);
    let there = holder(name);
    other.gives_back();
    assert!(same(there));
}

/// How it ended, waited for up to ten seconds.
fn end(sentinel: &Sentinel) -> Option<End> {
    (0..1000).find_map(|_| {
        std::thread::sleep(Duration::from_millis(10));
        sentinel.ended()
    })
}

#[test]
fn the_sentinel_gives_back_the_lock_of_a_dead_program() {
    let name = "spout-out test sentinel dead";
    let _open = open(name);
    for died in [true, false] {
        let other = Other::takes(name);
        let sentinel = Sentinel::at(name).unwrap();
        assert_eq!(sentinel.ended(), None);
        match died {
            true => other.dies(),
            false => other.gives_back(),
        }
        assert_eq!(end(&sentinel), Some(End::GivenBack { died }));
        assert_eq!(found_by_others(name), WAIT_OBJECT_0);
    }
}

#[test]
fn the_sentinel_stops_when_it_is_told_to() {
    let name = "spout-out test sentinel stops";
    let other = Other::takes(name);
    let mut sentinel = Sentinel::at(name).unwrap();
    sentinel.stop();
    assert_eq!(sentinel.ended(), Some(End::Stopped));
    assert_eq!(
        found_by_others(name),
        WAIT_TIMEOUT,
        "the other one still has it"
    );
    other.gives_back();
    let sentinel = Sentinel::at("spout-out test no lock").unwrap();
    assert!(matches!(end(&sentinel), Some(End::Failed(_))));
}
