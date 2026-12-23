//! vstack#130: one box's wall from the arrival of its pictures to the refresh they show in, on a
//! clock of its own: the real [`Wall`], [`Mailbox`], [`Pool`] and [`Shared`], three outputs and a
//! sender as uneven as Resolume Arena. It says where each lost picture went.

use std::collections::HashMap;

use super::*;
use crate::present::Acquire;
use crate::wall::Wall;

const PERIOD: i64 = 16_666_340;
const MS: i64 = 1_000_000;

/// A small random source: the same run every time.
struct Dice(u64);

impl Dice {
    fn unit(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
    /// From 0 to `ms`, in ns.
    fn upto(&mut self, ms: f64) -> i64 {
        (self.unit() * ms * MS as f64) as i64
    }
}

/// How the sender's pictures come.
#[derive(Clone, Copy)]
struct Sender {
    /// The part of its 60 places a second it leaves out.
    skips: f64,
    /// How far a timecode lies off its place (ms, up to).
    wobble: f64,
    /// Each output's timecodes wobble by themselves.
    apart: bool,
    /// The pictures are stamped as they are handed to NDI, one output after the other.
    handed: bool,
    /// How late the pictures arrive (ms, up to): each output's own part, and all three's.
    own: f64,
    common: f64,
    /// Output 3's pictures come this much later (ms).
    third: f64,
    ppm: f64,
}

#[derive(Default, Debug, Clone, Copy)]
struct Count {
    received: u64,
    shown: u64,
    late: u64,
    apart: u64,
    /// Pictures no other output got, by the wall's count.
    alone: u64,
    lost: [u64; Lost::LINE.len()],
    /// The longest from its arrival to its refresh (ns).
    delay: i64,
}

struct Output {
    seat: Seat,
    phase: i64,
    arrivals: VecDeque<(i64, i64)>,
    mailbox: Mailbox<i64>,
    pool: Arc<Pool>,
    shared: Shared,
    c: Counters,
    drawing: Option<(i64, Drawn, i64, Instant)>,
    flipping: Option<(i64, i64, Drawn, Instant)>,
    on_screen: Option<Drawn>,
    refreshed: Option<Instant>,
    wake: i64,
    n: Count,
    /// The sender's number of each stamp and of each drawn buffer, and the refresh it showed in.
    numbers: HashMap<i64, i64>,
    drawn: HashMap<usize, i64>,
    showed: HashMap<i64, i64>,
}

fn run(sender: Sender, reserve_ms: u64, secs: i64) -> [Count; 3] {
    let mut dice = Dice(0x9E37_79B9_7F4A_7C15);
    let wall = Arc::<Wall>::default();
    let (_tx, rx) = watch::channel(ScreenConfig::default());
    let base = Instant::now() + Duration::from_secs(1);
    let at = |ns: i64| base + Duration::from_nanos(ns as u64);
    let reserve = Duration::from_millis(reserve_ms);
    let mut outs: Vec<Output> = [0, 1_829_000, 2_742_000]
        .iter()
        .enumerate()
        .map(|(i, &phase)| {
            let pool = Pool::new(2, pool_max(1920 * 1080 * 2));
            Output {
                seat: Seat {
                    wall: wall.clone(),
                    key: format!("HDMI-A-{}", i + 1).into(),
                    config: rx.clone(),
                },
                phase,
                arrivals: VecDeque::new(),
                mailbox: Mailbox::default(),
                on_screen: Some(Drawn::on_screen(1, &pool)),
                pool,
                shared: Shared::default(),
                c: Default::default(),
                drawing: None,
                flipping: None,
                refreshed: None,
                wake: i64::MAX,
                n: Count::default(),
                numbers: HashMap::new(),
                drawn: HashMap::new(),
                showed: HashMap::new(),
            }
        })
        .collect();
    let mut last = [0i64; 3];
    for n in 0..secs * 60 {
        if dice.unit() < sender.skips {
            continue;
        }
        let place = 100 * MS + (n as f64 * 1e9 / 60.0 * (1.0 + sender.ppm / 1e6)) as i64;
        let wobble = dice.upto(sender.wobble);
        let common = dice.upto(sender.common) * i64::from(dice.unit() < 0.3) + dice.upto(3.0);
        for (i, o) in outs.iter_mut().enumerate() {
            let own = if sender.apart && i == 2 {
                dice.upto(sender.wobble)
            } else {
                wobble
            };
            // out2 0.7 to 3.6 ms and out3 1.4 to 5 ms after out1, most of them near the lower end
            let handed = match (sender.handed, i) {
                (true, 1) => 700_000 + dice.upto(1.0) * dice.upto(2.9) / MS,
                (true, 2) => 1_400_000 + dice.upto(1.0) * dice.upto(3.6) / MS,
                _ => 0,
            };
            let code = 17_000_000_000_000_000 + (place + own + handed) / 100;
            o.numbers.insert(code, n);
            let third = if i == 2 { sender.third } else { 0.0 };
            let come = place + common + handed + dice.upto(sender.own) + (third * MS as f64) as i64;
            last[i] = come.max(last[i] + MS / 2);
            o.arrivals.push_back((last[i], code));
        }
    }
    for turn in 0.. {
        assert!(turn < secs * 3000, "it goes round at one moment");
        // the next thing that happens
        let mut now = i64::MAX;
        for o in &outs {
            now = now.min(o.arrivals.front().map_or(i64::MAX, |a| a.0));
            now = now.min(o.drawing.as_ref().map_or(i64::MAX, |d| d.0));
            now = now.min(o.flipping.as_ref().map_or(o.wake, |f| f.0));
        }
        if now == i64::MAX {
            break;
        }
        for o in &mut outs {
            while o.arrivals.front().is_some_and(|a| a.0 <= now) {
                let (t, code) = o.arrivals.pop_front().unwrap();
                o.n.received += 1;
                o.mailbox.put_within(WALL_ROOM, code, at(t), &o.c);
            }
            if o.drawing.as_ref().is_some_and(|d| d.0 <= now) {
                let (_, drawn, due, arrived) = o.drawing.take().unwrap();
                o.n.late += u64::from(due < now);
                o.shared.offer(drawn, arrived, &o.c);
                o.wake = o.wake.min(now);
            }
            while o.drawing.is_none() {
                let Some((code, arrived)) = o.mailbox.take(Duration::ZERO) else {
                    break;
                };
                let Some((due, stamp)) = o.seat.due(code, arrived, reserve, &o.c) else {
                    continue;
                };
                let left = due.saturating_duration_since(at(now));
                let idx = match o.pool.acquire() {
                    Acquire::Free(i) => i,
                    Acquire::Make(i) => {
                        o.pool.made(i);
                        i
                    }
                    Acquire::Full => {
                        o.c.lose(Lost::Buffer, 1);
                        continue;
                    }
                };
                o.drawn.insert(idx, o.numbers[&code]);
                let mut drawn = Drawn::new(idx, 1920 * 1080 * 2, &o.pool);
                (drawn.stamp, drawn.wait) = (stamp, due.saturating_duration_since(arrived));
                let took = crate::present::pace(left).as_nanos() as i64;
                let due = due.duration_since(base).as_nanos() as i64;
                o.drawing = Some((now + took, drawn, due, arrived));
            }
            if o.flipping.as_ref().is_some_and(|f| f.0 <= now) {
                let (_, stamp, drawn, arrived) = o.flipping.take().unwrap();
                let period = Duration::from_nanos(PERIOD as u64);
                let apart = wall.shown(&o.seat.key, drawn.stamp, at(stamp), period);
                let delay = at(now).duration_since(arrived).as_nanos() as i64;
                o.n.delay = o.n.delay.max(delay);
                o.n.apart += u64::from(apart);
                o.showed.insert(o.drawn[&drawn.idx], stamp);
                o.n.shown += 1;
                o.refreshed = Some(at(stamp));
                o.on_screen = Some(drawn);
                o.wake = now;
            }
            if o.flipping.is_none() && o.wake <= now {
                let mut held = o.shared.held.lock().unwrap();
                match o.shared.next(&mut held, o.refreshed, at(now), &o.c) {
                    Next::Take(drawn, arrived, _) => {
                        // waking up and queueing the flip took up to 2.5 ms on cam3
                        let queued = now + dice.upto(2.5);
                        let k = (queued - o.phase).div_euclid(PERIOD) + 1;
                        let stamp = o.phase + k * PERIOD;
                        // the card's stamps lie up to its blank lines off
                        o.flipping = Some((stamp, stamp + dice.upto(0.67), drawn, arrived));
                    }
                    Next::At(due) => o.wake = due.duration_since(base).as_nanos() as i64,
                    Next::Empty => o.wake = i64::MAX,
                }
            }
        }
    }
    // the wall's own count against the sender's numbers
    let split = |n: &i64, t: &i64| {
        let others = outs.iter().filter_map(|o| o.showed.get(n));
        others.into_iter().any(|o| (o - t).abs() * 2 > PERIOD)
    };
    let split = (outs[0].showed.iter()).filter(|(n, t)| split(n, t)).count() as u64;
    let counted: u64 = outs.iter().map(|o| o.n.apart).sum();
    assert!(split <= counted, "{split} apart, {counted} counted");
    [0, 1, 2].map(|i| tally(&outs[i]))
}

fn tally(o: &Output) -> Count {
    let lost = o.c.lost.each_ref().map(|a| a.load(Ordering::Relaxed));
    let alone = o.c.wall_alone.load(Ordering::Relaxed);
    Count { lost, alone, ..o.n }
}

/// Resolume Arena on 22.12.2026 at the box: 54 of 60 a second, up to 27 ms late, its timecodes
/// near a 60 Hz grid. How near was not recorded: with 3 ms this model loses in its worst 10 s
/// what the box lost (83 and 87), on the grid exactly it loses one picture in 5 minutes.
const ARENA: Sender = Sender {
    skips: 0.1,
    wobble: 3.0,
    apart: false,
    handed: false,
    own: 4.0,
    common: 20.0,
    third: 8.0,
    // past the outputs' refreshes once in the two minutes a run takes
    ppm: 140.0,
};
const SECS: i64 = 120;

/// A due time moved past the outputs' refreshes, and one refresh until the next.
fn longest(reserve_ms: u64) -> i64 {
    reserve_ms as i64 * MS + 8_242_000 + PERIOD
}

#[test]
fn an_even_sender_loses_nothing_at_25_ms_and_waits_for_no_refresh_more() {
    let even = Sender {
        skips: 0.0,
        wobble: 0.0,
        common: 0.0,
        third: 0.0,
        ..ARENA
    };
    for n in run(even, 25, SECS) {
        assert_eq!((n.received, n.late, n.apart), (7200, 0, 0), "{n:?}");
        assert_eq!((n.shown, n.lost.iter().sum()), (7200, 0u64), "{n:?}");
        assert!(n.delay < longest(25), "{n:?}");
    }
}

/// Output 1 lost 92 of 6512 at 40 ms: only pictures due in one refresh with another, none for
/// want of a buffer or of room.
#[test]
fn an_uneven_sender_that_leaves_refreshes_free_loses_no_picture_that_came_in_time() {
    for own_timecodes in [false, true] {
        let sender = Sender {
            apart: own_timecodes,
            ..ARENA
        };
        for reserve in [40, 55] {
            for n in run(sender, reserve, SECS) {
                let what = format!("{reserve} ms, own timecodes {own_timecodes}: {n:?}");
                assert_eq!(n.late, 0, "{what}");
                // before the first refreshes the wall does not know where they lie
                assert!(n.lost.iter().sum::<u64>() <= 1, "{what}");
                assert!(n.apart <= 1, "{what}");
                // one refresh later at most
                assert!(n.delay < longest(reserve) + PERIOD, "{what}");
            }
        }
    }
}

/// Arena on 23.12.2026: no two outputs had a stamp in common, and every picture was one no other
/// output got.
#[test]
fn outputs_whose_stamps_lie_some_ms_apart_show_a_picture_in_one_refresh() {
    let sender = Sender {
        handed: true,
        ..ARENA
    };
    for reserve in [40, 55] {
        for n in run(sender, reserve, SECS) {
            let what = format!("{reserve} ms: {n:?}");
            assert!(n.alone <= 1, "{what}");
            assert!(n.apart <= 1, "{what}");
            assert!(n.lost.iter().sum::<u64>() <= 1, "{what}");
        }
    }
}

/// Which output's picture comes first changes all the time: it must not move the due time.
#[test]
fn an_even_sender_that_hands_its_outputs_over_in_turn_loses_nothing() {
    for ppm in [5.0, 20.0, 140.0] {
        let sender = Sender {
            skips: 0.0,
            wobble: 0.0,
            common: 0.0,
            third: 0.0,
            handed: true,
            ppm,
            ..ARENA
        };
        for n in run(sender, 40, 600) {
            let what = format!("{ppm} ppm: {n:?}");
            assert_eq!((n.received, n.shown), (36_000, 36_000), "{what}");
            assert_eq!((n.apart, n.alone), (0, 0), "{what}");
        }
    }
}
