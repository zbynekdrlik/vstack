//! The ports of the outputs. Receivers go back to the port that they remember and do not look at the name, and NDI
//! cannot be asked for one: it gives out the lowest that was given back, or else the next one. So an output comes into
//! the network only when all of those are there that belong below it.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, TryLockError};
use std::time::{Duration, Instant};

use crate::held;

/// The first port that NDI gives out.
const FIRST: u16 = 5961;
/// So long the others wait for one that failed, and it is tried again twice. The same for one that does not even try.
/// The tests in here do not wait as long.
const PATIENCE: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 5 });

pub struct Ports {
    /// The outputs that receivers remember, by their ids, from the first port on. Any others come after
    /// these.
    order: Vec<String>,
    /// Held by the one that comes or leaves, so that the port of one that leaves goes to nobody who just comes.
    turn: Mutex<()>,
    places: Mutex<BTreeMap<Key, Place>>,
    count: AtomicU64,
}

impl Ports {
    pub fn new(order: &[&str]) -> Self {
        Self {
            order: order.iter().map(|id| id.to_string()).collect(),
            turn: Mutex::default(),
            places: Mutex::default(),
            count: AtomicU64::default(),
        }
    }

    /// Where an output belongs among the others.
    pub fn rank(&self, id: &str) -> u16 {
        let mut known = (FIRST..u16::MAX).zip(&self.order);
        let port = known.find_map(|(port, known)| (known == id).then_some(port));
        port.unwrap_or(u16::MAX)
    }
}

/// The port, and a number that no other output has.
type Key = (u16, u64);

/// One output, as the others see it.
struct Place {
    /// Whether it is to be in the network. Only the one who gives out the wishes says so.
    is_wanted: bool,
    /// Whether it is there. Only the output says so.
    is_there: bool,
    has_failed: bool,
    /// When it failed for the first time. Before that, when it was heard of the last time.
    since: Instant,
    /// The others waited for it a second time, because it was the network that had failed.
    had_its_chance: bool,
}

impl Place {
    fn go_on(&mut self) {
        if !self.has_failed {
            self.since = Instant::now();
        }
    }

    /// Its time begins anew.
    fn begin(&mut self) {
        self.has_failed = false;
        self.since = Instant::now();
    }

    fn is_awaited(&self) -> bool {
        let left = PATIENCE.saturating_sub(self.since.elapsed());
        self.is_wanted && !self.is_there && !left.is_zero()
    }
}

/// The place of one output among the others.
pub struct Berth {
    ports: Arc<Ports>,
    key: Key,
}

impl Berth {
    pub fn new(ports: &Arc<Ports>, id: &str) -> Self {
        let key = (ports.rank(id), ports.count.fetch_add(1, Ordering::Relaxed));
        let place = Place {
            is_wanted: false,
            is_there: false,
            has_failed: false,
            since: Instant::now(),
            had_its_chance: false,
        };
        held(&ports.places).insert(key, place);
        let ports = Arc::clone(ports);
        Self { ports, key }
    }

    /// Where the receivers know it.
    pub fn port(&self) -> Option<u16> {
        Some(self.key.0).filter(|port| *port != u16::MAX)
    }

    /// Says that it is to come into the network now, or not to be there any more. Those above it wait for it.
    pub fn want(&self, is_wanted: bool) {
        self.change(|place| {
            place.is_wanted = is_wanted;
            place.had_its_chance = false;
            place.begin();
        });
    }

    /// Comes into the network, or leaves it and comes back. `None` when it is not its turn. After an error it is away.
    pub fn come<T>(&self, come: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<Option<T>> {
        let turn = self.ports.turn.try_lock();
        if matches!(turn, Err(TryLockError::WouldBlock)) || self.has_to_wait() {
            self.change(Place::go_on);
            return Ok(None);
        }
        let came = come();
        if came.is_err() {
            self.fail();
        } else if self.lets_others_go_first() {
            // What it opened is closed here, and the port is free again.
            return Ok(None);
        }
        came.map(Some)
    }

    /// The network lets it in. When those below it failed for so long that it did not wait any more, it may have been
    /// the network, and then their ports are not for this one. Each of them gets its time once more, but only once.
    fn lets_others_go_first(&self) -> bool {
        let mut places = held(&self.ports.places);
        let was_away = places.get(&self.key).is_some_and(|place| !place.is_there);
        let mut is_one = false;
        if was_away {
            let below = places.range_mut(..(self.key.0, 0)).map(|(_, place)| place);
            for place in below.filter(|it| it.is_wanted && it.has_failed && !it.had_its_chance) {
                place.had_its_chance = true;
                place.begin();
                is_one = true;
            }
        }
        if let Some(place) = places.get_mut(&self.key) {
            place.begin();
            place.is_there = !is_one;
            place.had_its_chance &= is_one;
        }
        is_one
    }

    /// It does not get into the network.
    pub fn fail(&self) {
        self.change(|place| {
            place.is_there = false;
            place.go_on();
            place.has_failed = true;
        });
    }

    /// Leaves the network.
    pub fn leave(&self, leave: impl FnOnce()) {
        let _turn = held(&self.ports.turn);
        self.change(|place| {
            place.is_there = false;
            place.go_on();
        });
        leave();
    }

    fn change(&self, change: impl FnOnce(&mut Place)) {
        // It is there as long as the berth is.
        held(&self.ports.places).entry(self.key).and_modify(change);
    }

    fn has_to_wait(&self) -> bool {
        let places = held(&self.ports.places);
        let mut below = places.range(..(self.key.0, 0));
        below.any(|(_, place)| place.is_awaited())
    }
}

impl Drop for Berth {
    fn drop(&mut self) {
        held(&self.ports.places).remove(&self.key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ports() -> Arc<Ports> {
        Arc::new(Ports::new(&["program", "crew", "multiview"]))
    }

    fn two() -> [Berth; 2] {
        let ports = ports();
        ["program", "crew"].map(|id| Berth::new(&ports, id))
    }

    fn comes(berth: &Berth) -> bool {
        berth.come(|| Ok(())).unwrap().is_some()
    }

    #[test]
    fn each_id_that_receivers_remember_has_its_port() {
        let ports = ports();
        let port = |id| Berth::new(&ports, id).port();
        assert_eq!(
            ["program", "crew", "multiview", "guests"].map(port),
            [Some(5961), Some(5962), Some(5963), None]
        );
    }

    #[test]
    fn one_that_is_turned_on_again_before_it_left_is_waited_for() {
        let [program, crew] = two();
        program.want(true);
        // This is still for the time when it was turned off.
        program.leave(|| ());
        assert!(!comes(&crew));
        assert!(comes(&program) && comes(&crew));
    }

    #[test]
    fn one_that_is_off_is_not_waited_for_whatever_it_still_does() {
        let [program, crew] = two();
        program.want(true);
        program.want(false);
        // It hears of that one after the other.
        program.leave(|| ());
        program.leave(|| ());
        assert!(comes(&crew));
    }

    #[test]
    fn one_that_is_turned_off_and_on_while_it_comes_is_waited_for() {
        let [program, crew] = two();
        program.want(true);
        let came = program.come(|| {
            program.want(false);
            program.want(true);
            Ok(())
        });
        assert!(came.unwrap().is_some());
        program.leave(|| ());
        assert!(!comes(&crew));
    }

    #[test]
    fn one_that_broke_is_waited_for() {
        let [program, crew] = two();
        program.want(true);
        assert!(comes(&program) && comes(&crew));
        // Nobody turned it off.
        program.leave(|| ());
        assert!(!comes(&crew));
    }

    #[test]
    fn those_who_waited_for_one_that_fails_come_in_their_order() {
        let ports = ports();
        let three = ["program", "crew", "multiview"].map(|id| Berth::new(&ports, id));
        three.iter().for_each(|berth| berth.want(true));
        let [program, crew, multiview] = three;
        program.fail();
        let start = Instant::now();
        loop {
            assert!(!comes(&multiview), "it did not wait for the crew");
            if comes(&crew) {
                break;
            }
            assert!(start.elapsed() < 3 * PATIENCE, "it waits and waits");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(comes(&multiview));
    }

    #[test]
    fn after_a_long_failure_of_all_those_below_come_first() {
        let [program, crew] = two();
        program.want(true);
        crew.want(true);
        for _ in 0..2 {
            program.fail();
            crew.fail();
            std::thread::sleep(PATIENCE);
            // The network works again, and this one finds it out.
            assert!(!comes(&crew));
            assert!(!comes(&crew), "it is not its turn yet");
            assert!(comes(&program) && comes(&crew));
        }
    }

    #[test]
    fn one_that_fails_alone_is_waited_for_only_once_more() {
        let [program, crew] = two();
        program.want(true);
        crew.want(true);
        program.fail();
        std::thread::sleep(PATIENCE);
        assert!(!comes(&crew));
        program.fail();
        std::thread::sleep(PATIENCE);
        assert!(comes(&crew));
    }

    #[test]
    fn one_that_is_there_stays_there() {
        let [program, crew] = two();
        crew.want(true);
        assert!(comes(&crew));
        program.want(true);
        program.fail();
        std::thread::sleep(PATIENCE);
        assert!(comes(&crew), "it only looks for another network");
    }

    #[test]
    fn one_that_is_gone_leaves_no_place() {
        let [program, crew] = two();
        program.want(true);
        assert!(!comes(&crew));
        drop(program);
        assert!(comes(&crew));
        assert_eq!(held(&crew.ports.places).len(), 1);
    }

    #[test]
    fn nobody_waits_for_ever_for_one_that_never_tries() {
        let [program, crew] = two();
        program.want(true);
        let start = Instant::now();
        while !comes(&crew) {
            assert!(start.elapsed() < 2 * PATIENCE, "it waits and waits");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(start.elapsed() >= PATIENCE);
    }
}
