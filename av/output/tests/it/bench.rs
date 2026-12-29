//! A program with outputs over the pretended network. It wants and asks all the time, as a real one does.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::thread::{sleep, JoinHandle};
use std::time::{Duration, Instant};

use ndi_output::{How, Outputs, Slot, Told, Wanted};

use crate::network::{hum, look, Pretend, Sent, Sky, LIMIT};

/// The outputs by their ids and names, and the ports on which receivers know them.
pub const KNOWN: [(&str, &str, u16); 5] = [
    ("program", "Program", 5961),
    ("crew", "Crew", 5962),
    ("multiview", "Multiview", 5963),
    ("grading", "Grading", 5964),
    ("preview", "Preview", 5965),
];

type Wishes = BTreeMap<String, Wanted>;

pub struct Bench {
    pub air: Pretend,
    wanted: Arc<Mutex<Wishes>>,
    told: Arc<Mutex<BTreeMap<String, Told>>>,
    /// It ends when nobody else has what is wanted.
    program: Option<JoinHandle<Outputs>>,
    ends: Arc<Mutex<bool>>,
}

pub fn well(receivers: u32) -> Told {
    let how = How::Well;
    Told { receivers, how }
}

pub fn lost(receivers: u32, why: &str) -> Told {
    let how = How::Lost(why.into());
    Told { receivers, how }
}

pub const STILL: Told = Told {
    receivers: 0,
    how: How::Still,
};

/// The outputs over the pretended network, on the ports of [`KNOWN`]. None is wanted yet.
pub fn outputs(air: &Pretend) -> Outputs {
    Outputs::new(
        Arc::new(air.clone()),
        Arc::new(air.clone()),
        30.try_into().unwrap(),
        &KNOWN.map(|(id, ..)| id),
    )
}

pub fn wanted(id: &str, name: &str, on: bool) -> Wanted {
    Wanted {
        name: name.into(),
        show: id.into(),
        on,
        may_be_dark: false,
    }
}

impl Bench {
    /// All outputs are off.
    pub fn open() -> Self {
        Self::open_with(Pretend::default(), false)
    }

    /// All outputs are on from the beginning.
    pub fn open_full(air: Pretend) -> Self {
        Self::open_with(air, true)
    }

    fn open_with(air: Pretend, on: bool) -> Self {
        let all = KNOWN.map(|(id, name, _)| (id.to_owned(), wanted(id, name, on)));
        let wanted = Arc::new(Mutex::new(Wishes::from(all)));
        let (told, ends) = (Arc::<Mutex<_>>::default(), Arc::<Mutex<bool>>::default());
        let mut outputs = outputs(&air);
        let program = std::thread::spawn({
            let (wanted, told, ends) = (wanted.clone(), told.clone(), ends.clone());
            move || {
                while !*ends.lock().unwrap() {
                    let now = wanted.lock().unwrap().clone();
                    outputs.follow(&now);
                    *told.lock().unwrap() = outputs.report();
                    sleep(Duration::from_millis(10));
                }
                outputs
            }
        });
        Self {
            air,
            wanted,
            told,
            program: Some(program),
            ends,
        }
    }

    /// Ends the program. Its outputs have so long for it.
    pub fn stop(mut self, within: Duration) {
        *self.ends.lock().unwrap() = true;
        let outputs = self.program.take().unwrap().join().unwrap();
        outputs.end(Instant::now() + within);
    }

    pub fn change(&self, change: impl FnOnce(&mut Wishes)) {
        change(&mut self.wanted.lock().unwrap());
    }

    pub fn change_one(&self, output: &str, change: impl FnOnce(&mut Wanted)) {
        self.change(|all| change(all.get_mut(output).unwrap()));
    }

    pub fn turn(&self, output: &str, on: bool) {
        self.change_one(output, |wanted| wanted.on = on);
    }

    /// Until what is told of it is newer than that.
    pub fn turn_off_and_on(&self, output: &str) {
        self.turn(output, false);
        self.says(output, None);
        self.turn(output, true);
        sleep(Duration::from_millis(500));
    }

    pub fn now(&self, output: &str) -> Option<Told> {
        self.told.lock().unwrap().get(output).cloned()
    }

    /// Waits until this is told of an output.
    pub fn told(&self, output: &str, told: Told) {
        self.says(output, Some(told));
    }

    /// Nothing is told of one that is off.
    pub fn says(&self, output: &str, told: Option<Told>) {
        let end = Instant::now() + LIMIT;
        loop {
            let now = self.now(output);
            if now == told {
                return;
            }
            assert!(Instant::now() < end, "{output} is {now:?} and not {told:?}");
            sleep(Duration::from_millis(5));
        }
    }

    /// Waits until all five are in the network and something is so there. Each has to be on its port.
    pub fn all_in_place(&self, what: &str, is_so: impl Fn(&Sky) -> bool) {
        let sky = (self.air).wait(what, |sky| sky.ports.len() == 5 && is_so(sky));
        assert_eq!(sky.ports, in_place(&KNOWN), "{what}");
    }

    /// Waits until so many more pictures of this went out under a name. Gives what was sent there.
    pub fn shows(&self, name: &str, show: Option<&str>, count: usize) -> Sent {
        let looks = show.map(look);
        let of = |sent: Option<&Sent>| {
            sent.map_or(0, |sent| {
                sent.pictures.iter().filter(|it| it.1 == looks).count()
            })
        };
        let before = of(self.air.sky().sent.get(name));
        let sky = self.air.wait(&format!("{show:?} in {name}"), |sky| {
            of(sky.sent.get(name)) >= before + count
        });
        sky.sent[name].clone()
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        // A test that failed holds none of them.
        *self.ends.lock().unwrap() = true;
    }
}

pub fn in_place(known: &[(&str, &str, u16)]) -> BTreeMap<String, u16> {
    let known = known.iter();
    known
        .map(|(_, name, port)| ((*name).into(), *port))
        .collect()
}

/// Whether the sound of every slot is there once and in its order, and is its own.
pub fn is_whole(sent: &Sent) -> bool {
    let is_next = |two: &[(Slot, Vec<f32>)]| two[1].0 == two[0].0.next();
    let is_right = |(slot, planes): &(Slot, Vec<f32>)| {
        let right = hum(*slot).map(|left| -left);
        planes.iter().copied().eq(hum(*slot).chain(right))
    };
    let sounds = &sent.sounds;
    sounds.len() > 30 && sounds.windows(2).all(is_next) && sounds.iter().all(is_right)
}
