use std::sync::Arc;
use std::time::{Duration, Instant};

use card_compute::ash::vk;
use card_compute::{point, Card, Error, Job, Kit};

use crate::common::{card, counting, Gate, LIMIT, SHORT};

/// Work that is nothing but its place in the lane.
fn nothing(
    card: &Card,
    commands: vk::CommandBuffer,
    lane: usize,
    waits: &[vk::SemaphoreSubmitInfo],
    signals: &[vk::SemaphoreSubmitInfo],
) -> u64 {
    // SAFETY: the commands use nothing, and every test takes them anew only when they are done.
    unsafe {
        let job = Job::begin(card, commands, None).unwrap();
        job.submit(lane, waits, signals).unwrap()
    }
}

#[test]
fn every_lane_counts_its_own_work() {
    let card = card(3);
    let mut kit = Kit::new(&card);
    let commands = kit.command_buffers(4).unwrap();
    let numbers = [(0, 0), (0, 1), (2, 2), (0, 3)]
        .map(|(lane, n): (usize, usize)| nothing(&card, commands[n], lane, &[], &[]));
    assert_eq!(numbers, [1, 2, 1, 3]);
    assert_eq!([0, 1, 2].map(|lane| card.submitted(lane)), [3, 0, 1]);
    assert!(card.wait(0, 3, LIMIT).unwrap());
    assert!(card.wait(2, 1, LIMIT).unwrap());
    assert!(card.is_done(0, 3).unwrap() && !card.is_done(0, 4).unwrap());
    assert!(card.is_done(1, 0).unwrap() && !card.is_done(1, 1).unwrap());
    assert!(card.is_done(2, 1).unwrap() && !card.is_done(2, 2).unwrap());
    assert!((0..3).all(|lane| card.finished(lane, LIMIT)));
    assert_ne!(card.timeline(0), card.timeline(1));
}

#[test]
fn a_wait_ends_when_the_time_is_over() {
    let card = card(2);
    let mut kit = Kit::new(&card);
    let commands = kit.command_buffers(1).unwrap()[0];
    let gate = Gate::close(&card, 0);
    let number = nothing(&card, commands, 0, &[], &[]);
    assert_eq!(number, 2);

    let started = Instant::now();
    assert!(!card.wait(0, number, SHORT).unwrap());
    assert!(matches!(card.wait_for(0, number, SHORT), Err(Error::Late)));
    assert!(!card.finished(0, SHORT));
    assert!(started.elapsed() >= 3 * SHORT);
    assert!(!card.is_done(0, number).unwrap());
    // Nothing was handed to the other lane, so it has finished.
    assert!(card.finished(1, Duration::ZERO));

    drop(gate);
    card.wait_for(0, number, Duration::MAX).unwrap();
    assert!(card.finished(0, Duration::ZERO));
}

#[test]
fn work_waits_for_others_and_tells_them() {
    let card = card(2);
    let mut kit = Kit::new(&card);
    let commands = kit.command_buffers(2).unwrap();
    let [before, after] = [(); 2].map(|()| counting(&card));
    let waits = [point(before, 5)];
    let first = nothing(&card, commands[0], 0, &waits, &[point(after, 7)]);
    let value = |semaphore| {
        // SAFETY: the semaphore lives until the end of the test.
        unsafe { card.device().get_semaphore_counter_value(semaphore) }.unwrap()
    };
    assert!(!card.wait(0, first, SHORT).unwrap());
    assert_eq!(value(after), 0);
    let go = |value| {
        let info = vk::SemaphoreSignalInfo::default()
            .semaphore(before)
            .value(value);
        // SAFETY: only this test signals it, each time higher.
        unsafe { card.device().signal_semaphore(&info) }.unwrap();
    };
    go(4);
    assert!(!card.wait(0, first, SHORT).unwrap());
    go(5);
    // Work of the other lane that waits for the first one's end.
    let waits = [point(card.timeline(0), first), point(after, 7)];
    let second = nothing(&card, commands[1], 1, &waits, &[]);
    card.wait_for(1, second, LIMIT).unwrap();
    assert!(card.is_done(0, first).unwrap());
    assert_eq!(value(after), 7);
    // SAFETY: all work with them is done.
    unsafe {
        card.device().destroy_semaphore(before, None);
        card.device().destroy_semaphore(after, None);
    }
}

#[test]
fn several_threads_hand_work_to_one_lane() {
    let card = card(1);
    let threads: Vec<_> = (0..4)
        .map(|_| {
            let card = Arc::clone(&card);
            std::thread::spawn(move || {
                let mut kit = Kit::new(&card);
                let commands = kit.command_buffers(1).unwrap()[0];
                let work = |_| {
                    let number = nothing(&card, commands, 0, &[], &[]);
                    card.wait_for(0, number, LIMIT).unwrap();
                    number
                };
                (0..25).map(work).collect::<Vec<_>>()
            })
        })
        .collect();
    let mut numbers: Vec<_> = threads
        .into_iter()
        .flat_map(|t| t.join().unwrap())
        .collect();
    numbers.sort_unstable();
    assert!(numbers.into_iter().eq(1..=100));
}
