//! A loop that plays: a thread of its own reads its pictures ahead, so whoever draws never waits
//! for the disk.

use crate::film::{Facts, Film, Part, Picture};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use tracing::{info, warn};

/// So many pictures wait before the start: a loop that is only prepared costs little memory.
const PREPARED: usize = 2;
/// So many go round while it plays. At 30 pictures a second the disk may stop for a tenth of one.
const PLAYING: usize = 5;

/// The highest number of a picture. What is above it says how often the time has jumped back: both
/// threads look at the two together.
const LAST: u64 = (1 << 48) - 1;

/// The number of a picture after so many jumps back.
fn place(jumps: u16, number: u64) -> u64 {
    u64::from(jumps) << 48 | number.min(LAST)
}

/// The same apart again.
fn apart(place: u64) -> (u16, u64) {
    ((place >> 48) as u16, place & LAST)
}

enum News {
    Open(Facts),
    /// The loop cannot be opened, or the part of it is not there.
    Failed(String),
    /// A picture by its [`place`], or why it cannot be read.
    Read(u64, Picture, Result<(), String>),
}

/// A picture that waits for its time, or the lack of one.
#[derive(Debug)]
struct Coming {
    number: u64,
    picture: Picture,
    read: Result<(), String>,
}

/// A film that plays by the time it is given. When a picture is late the one before it stays.
#[derive(Debug)]
pub struct Player {
    facts: Option<Facts>,
    trouble: Option<String>,
    /// The [`place`] of the picture that has to be on by now, for the thread.
    wanted: Arc<AtomicU64>,
    /// The same here: its number, and how often the time has jumped back.
    number: u64,
    jumps: u16,
    plays: bool,
    missed: u64,
    shown: Option<Picture>,
    /// Its number. After a jump back there is none until the next picture is on.
    on: Option<u64>,
    coming: Option<Coming>,
    news: Receiver<News>,
    empty: Sender<Picture>,
}

impl Player {
    /// Opens the file for a canvas of so many points, as [`Film::open`] does, and reads its first
    /// pictures, both on the new thread.
    pub fn open(path: &Path, canvas: [u32; 2]) -> Result<Player, String> {
        Player::open_part(path, canvas, Part::default())
    }

    /// The same with a part of the film, or in another order than that of the film. It goes round
    /// like a film of its own: the time of [`Player::go`] begins with the part, and [`Player::facts`] are
    /// those of the part.
    ///
    /// When nothing of the film lies in the part the nearest picture stands, and
    /// [`Player::trouble`] tells it.
    pub fn open_part(path: &Path, canvas: [u32; 2], part: Part) -> Result<Player, String> {
        let (tell, news) = channel();
        let (empty, empties) = channel();
        for _ in 0..PREPARED {
            let _ = empty.send(Picture::default());
        }
        let wanted = Arc::new(AtomicU64::new(0));
        let (path, by) = (path.to_path_buf(), wanted.clone());
        let thread = std::thread::Builder::new().name("loop".into());
        let running = thread.spawn(move || read(path, canvas, part, &by, &tell, &empties));
        running.map_err(|e| format!("a loop cannot be read: {e}"))?;
        Ok(Player::new(wanted, news, empty))
    }

    fn new(wanted: Arc<AtomicU64>, news: Receiver<News>, empty: Sender<Picture>) -> Player {
        Player {
            facts: None,
            trouble: None,
            wanted,
            number: 0,
            jumps: 0,
            plays: false,
            missed: 0,
            shown: None,
            on: None,
            coming: None,
            news,
            empty,
        }
    }

    /// Moves on to the picture that belongs to this time after the start. Says whether it is
    /// another one than before.
    ///
    /// The time may jump, forward and back: the film goes on from there, and until its picture is
    /// read the one before stays. Going back by one picture is taken for a clock that is not even,
    /// and the picture stays until its time has come again. A picture that could not be read is not
    /// read again while the time stands.
    pub fn go(&mut self, seconds: f64) -> bool {
        if !self.plays {
            self.plays = true;
            for _ in PREPARED..PLAYING {
                let _ = self.empty.send(Picture::default());
            }
        }
        self.look();
        let Some(facts) = self.facts else {
            return false;
        };
        let number = facts.number(seconds).min(LAST);
        let before = self.number;
        if number + 1 < before {
            self.jumps = self.jumps.wrapping_add(1);
            self.number = number;
            self.on = None;
        } else {
            self.number = number.max(before);
        }
        let wanted = place(self.jumps, self.number);
        self.wanted.store(wanted, Ordering::Relaxed);
        if number + 1 < before {
            // It was read for the time before the jump.
            let old = self.coming.take();
            self.give_back(old.map(|coming| coming.picture));
            self.look();
        }
        let mut is_new = false;
        // More of them do not go round, and the thread could go on giving.
        for _ in 0..PLAYING {
            let Some(coming) = self.coming.take_if(|one| one.number <= self.number) else {
                break;
            };
            let old = match coming.read {
                Ok(()) => {
                    is_new = true;
                    self.on = Some(coming.number);
                    self.shown.replace(coming.picture)
                }
                Err(why) => {
                    self.trouble = Some(why);
                    Some(coming.picture)
                }
            };
            self.give_back(old);
            self.look();
        }
        if self.number > before && self.on.is_none_or(|on| on < self.number) {
            self.missed += 1;
        }
        is_new
    }

    /// What is known of the loop once it is open.
    pub fn facts(&mut self) -> Option<Facts> {
        self.look();
        self.facts
    }

    /// The picture that is on. Before the first one is read there is none.
    pub fn picture(&self) -> Option<&Picture> {
        self.shown.as_ref()
    }

    /// How much of the time of the picture that is on has passed, from 0 to 1. It stays 1 while the
    /// next one is late.
    pub fn passed(&self, seconds: f64) -> f64 {
        match (self.facts, self.on) {
            (Some(facts), Some(on)) => facts.passed(on, seconds),
            _ if self.shown.is_some() => 1.0,
            _ => 0.0,
        }
    }

    /// Whether it can start without waiting. Its first picture may be a damaged one, then
    /// [`Player::trouble`] tells it at the start.
    pub fn is_ready(&mut self) -> bool {
        self.look();
        self.shown.is_some() || self.coming.is_some()
    }

    /// Whether the picture after this one is read already.
    #[cfg(test)]
    pub fn has_next(&mut self) -> bool {
        self.look();
        self.coming.is_some()
    }

    /// How many pictures go round. The thread ends when it has read into the last of them.
    #[cfg(test)]
    pub fn round(self) -> usize {
        drop(self.empty);
        let here = usize::from(self.shown.is_some()) + usize::from(self.coming.is_some());
        let read = |news: &News| matches!(news, News::Read(..));
        here + self.news.iter().filter(read).count()
    }

    /// Why it cannot be seen, why a picture of it was missing, or that nothing of the film lies in
    /// its part. It stays when the film goes on, until there is another one.
    pub fn trouble(&self) -> Option<&str> {
        self.trouble.as_deref()
    }

    /// How many pictures were not there in time.
    pub fn missed(&self) -> u64 {
        self.missed
    }

    fn give_back(&self, old: Option<Picture>) {
        if let Some(picture) = old {
            // The thread has ended when the loop cannot be opened.
            let _ = self.empty.send(picture);
        }
    }

    /// Takes what the thread has told, up to the next picture. One that cannot be read waits for
    /// its time as well: the thread would run ahead of the film as long as the file is away.
    fn look(&mut self) {
        while self.coming.is_none() {
            match self.news.try_recv() {
                Ok(News::Open(facts)) => self.facts = Some(facts),
                Ok(News::Failed(why)) => self.trouble = Some(why),
                Ok(News::Read(at, picture, read)) => match apart(at) {
                    (jumps, number) if jumps == self.jumps => {
                        self.coming = Some(Coming {
                            number,
                            picture,
                            read,
                        });
                    }
                    // It was read for the time before a jump.
                    _ => self.give_back(Some(picture)),
                },
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    // It also ends when the film cannot be opened, and has said why.
                    if self.facts.is_some() || self.trouble.is_none() {
                        self.trouble = Some("the thread that reads a film has ended".into());
                    }
                    return;
                }
            }
        }
    }
}

/// Reads until nobody wants the pictures any more.
fn read(
    path: PathBuf,
    canvas: [u32; 2],
    part: Part,
    wanted: &AtomicU64,
    tell: &Sender<News>,
    empties: &Receiver<Picture>,
) {
    let mut film = match Film::open(&path, canvas) {
        Ok(film) => film,
        Err(why) => {
            warn!(why, "a loop cannot be opened");
            let _ = tell.send(News::Failed(why));
            return;
        }
    };
    let part_is_there = film.only(part);
    let facts = film.facts();
    info!(path = %path.display(), ?facts, ?part, "a loop is open");
    if tell.send(News::Open(facts)).is_err() {
        return;
    }
    if let Err(why) = part_is_there {
        warn!(path = %path.display(), why, "a part of a loop has nothing in it");
        let _ = tell.send(News::Failed(format!("{}: {why}", path.display())));
    }
    if facts.seconds.is_infinite() {
        // A photo: there is no other picture to be read.
        let mut picture = Picture::default();
        let read = film.read(0, &mut picture);
        drop(film);
        let _ = tell.send(News::Read(0, picture, read));
        while empties.recv().is_ok() {}
        return;
    }
    let (mut jumps, mut next) = (0, 0);
    let mut is_broken = false;
    while let Ok(mut picture) = empties.recv() {
        let (now, wanted) = apart(wanted.load(Ordering::Relaxed));
        if now != jumps {
            (jumps, next) = (now, wanted);
        }
        // What is late already is left out.
        let number = wanted.max(next);
        let read = film.read(number, &mut picture);
        let read = read.map_err(|why| format!("{}: {why}", path.display()));
        if let Err(why) = &read
            && !is_broken
        {
            warn!(why, "a picture of a loop cannot be read");
        }
        is_broken = read.is_err();
        next = number + 1;
        let at = place(jumps, number);
        if tell.send(News::Read(at, picture, read)).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::film::Kind;

    #[test]
    fn a_place_is_the_number_and_the_jumps() {
        assert_eq!(place(0, 70), 70);
        for (jumps, number) in [(0, 0), (1, 0), (3, 70), (u16::MAX, LAST)] {
            assert_eq!(apart(place(jumps, number)), (jumps, number));
        }
        assert_eq!(apart(place(2, u64::MAX)), (2, LAST), "it stays apart");
    }

    #[test]
    fn what_is_late_is_left_out_and_the_picture_stays_meanwhile() {
        // The pictures come when the test says so, not when the thread is quick enough.
        let (tell, news) = channel();
        let (empty, empties) = channel();
        let wanted = Arc::new(AtomicU64::new(0));
        let mut player = Player::new(wanted.clone(), news, empty);
        let facts = Facts {
            size: [1, 1],
            kind: Kind::Plain,
            count: 100,
            seconds: 10.0,
        };
        tell.send(News::Open(facts)).unwrap();
        let comes = |number: u64| {
            let words = vec![number as u32];
            tell.send(News::Read(number, Picture { words }, Ok(())))
                .unwrap();
        };
        let on = |player: &Player| player.picture().map(|picture| picture.words[0]);
        (0..3).for_each(comes);
        assert_eq!(player.passed(0.05), 0.0, "nothing is on yet");
        assert!(player.go(0.0));
        assert_eq!((on(&player), player.missed()), (Some(0), 0));
        let passed = [-1.0, 0.0, 0.025, 0.1].map(|at| player.passed(at));
        assert_eq!(passed, [0.0, 0.0, 0.25, 1.0]);
        // A jump over far more than what is read ahead.
        assert!(player.go(5.01));
        assert_eq!((on(&player), player.missed()), (Some(2), 1));
        assert_eq!(wanted.load(Ordering::Relaxed), 50, "the next one to read");
        assert!(!player.go(5.02), "it stays");
        assert_eq!((on(&player), player.missed()), (Some(2), 1), "counted once");
        assert_eq!(player.passed(5.02), 1.0, "until the next one is there");
        comes(50);
        assert!(player.go(5.03));
        assert_eq!((on(&player), player.missed()), (Some(50), 1));
        assert!((player.passed(5.03) - 0.3).abs() < 1e-9);
        // The three that were on go back to be read into, beside those for the time it plays.
        assert_eq!(empties.try_iter().count(), PLAYING - PREPARED + 3);
    }

    #[test]
    fn a_picture_stays_after_a_jump_back_until_the_next_one_is_read() {
        let (tell, news) = channel();
        let (empty, empties) = channel();
        let wanted = Arc::new(AtomicU64::new(0));
        let mut player = Player::new(wanted.clone(), news, empty);
        let facts = Facts {
            size: [1, 1],
            kind: Kind::Plain,
            count: 100,
            seconds: 10.0,
        };
        tell.send(News::Open(facts)).unwrap();
        let comes = |jumps: u16, number: u64| {
            let words = vec![number as u32];
            tell.send(News::Read(place(jumps, number), Picture { words }, Ok(())))
                .unwrap();
        };
        let on = |player: &Player| player.picture().map(|picture| picture.words[0]);
        (60..64).for_each(|number| comes(0, number));
        assert!(player.go(6.01));
        let back = || empties.try_iter().count();
        back();
        // One back is a clock that is not even.
        assert!(!player.go(5.95));
        assert_eq!((on(&player), back()), (Some(60), 0));
        assert_eq!(apart(wanted.load(Ordering::Relaxed)), (0, 60));
        assert!(!player.go(0.01));
        assert_eq!(on(&player), Some(60), "until the next one is read");
        assert_eq!(player.passed(0.01), 1.0, "which is late");
        assert_eq!(apart(wanted.load(Ordering::Relaxed)), (1, 0));
        assert_eq!(back(), 3, "what was read for the time before");
        assert!(!player.go(0.11));
        assert_eq!(player.missed(), 1);
        // The thread was reading one more when the time jumped.
        comes(0, 64);
        comes(1, 1);
        comes(1, 2);
        assert!(player.go(0.12));
        assert_eq!((on(&player), player.missed(), back()), (Some(1), 1, 2));
        assert!((player.passed(0.12) - 0.2).abs() < 1e-9);
        assert!(player.go(0.21));
        assert_eq!((on(&player), player.missed()), (Some(2), 1));
    }

    /// A picture that cannot be read is one of its time, so the thread does not run ahead.
    #[test]
    fn a_picture_that_cannot_be_read_waits_for_its_time() {
        let (tell, news) = channel();
        let (empty, empties) = channel();
        let mut player = Player::new(Arc::new(AtomicU64::new(0)), news, empty);
        let facts = Facts {
            size: [1, 1],
            kind: Kind::Plain,
            count: 100,
            seconds: 10.0,
        };
        tell.send(News::Open(facts)).unwrap();
        let comes = |number: u64, read| {
            tell.send(News::Read(number, Picture::default(), read))
                .unwrap();
        };
        comes(0, Ok(()));
        for number in 1..4 {
            comes(number, Err(format!("picture {number}")));
        }
        assert!(player.go(0.0));
        let back = || empties.try_iter().count();
        assert_eq!(back(), PLAYING - PREPARED);
        assert!(!player.go(0.05));
        assert_eq!((player.trouble(), back()), (None, 0));
        assert!(!player.go(0.11));
        assert_eq!((player.trouble(), back()), (Some("picture 1"), 1));
        assert!(!player.go(0.31));
        assert_eq!((player.trouble(), back()), (Some("picture 3"), 2));
        assert_eq!(player.missed(), 2);
    }

    /// At a time that is over for every picture the thread would give them as fast as they are taken.
    #[test]
    fn so_many_pictures_as_go_round_are_taken_at_once() {
        let (tell, news) = channel();
        let (empty, _empties) = channel();
        let mut player = Player::new(Arc::new(AtomicU64::new(0)), news, empty);
        let facts = Facts {
            size: [1, 1],
            kind: Kind::Plain,
            count: 100,
            seconds: 10.0,
        };
        tell.send(News::Open(facts)).unwrap();
        for number in 0..2 * PLAYING as u64 {
            let words = vec![number as u32];
            tell.send(News::Read(number, Picture { words }, Ok(())))
                .unwrap();
        }
        for last in [PLAYING, 2 * PLAYING] {
            assert!(player.go(f64::INFINITY));
            assert_eq!(player.picture().unwrap().words, [last as u32 - 1]);
        }
    }

    /// A thread that is gone reads nothing any more, and nobody would know.
    #[test]
    fn a_thread_that_ended_is_told() {
        let (tell, news) = channel();
        let (empty, _empties) = channel();
        let mut player = Player::new(Arc::new(AtomicU64::new(0)), news, empty);
        player.go(0.0);
        assert_eq!(player.trouble(), None);
        drop(tell);
        player.go(0.1);
        assert!(player.trouble().unwrap().ends_with("has ended"));
    }

    #[test]
    fn why_a_thread_ended_is_told_and_no_older_trouble() {
        let facts = Facts {
            size: [1, 1],
            kind: Kind::Plain,
            count: 100,
            seconds: 10.0,
        };
        let damaged = || News::Read(0, Picture::default(), Err("damaged".into()));
        for (told, expected) in [
            (vec![News::Failed("no film".into())], "no film"),
            (
                vec![News::Open(facts), damaged()],
                "the thread that reads a film has ended",
            ),
        ] {
            let (tell, news) = channel();
            let (empty, _empties) = channel();
            let mut player = Player::new(Arc::new(AtomicU64::new(0)), news, empty);
            for news in told {
                tell.send(news).unwrap();
            }
            drop(tell);
            player.go(0.0);
            player.go(0.01);
            assert_eq!(player.trouble(), Some(expected));
        }
    }

    #[test]
    fn a_time_without_an_end_is_no_trouble() {
        let (tell, news) = channel();
        let (empty, empties) = channel();
        let wanted = Arc::new(AtomicU64::new(u64::MAX));
        empty.send(Picture::default()).unwrap();
        drop(empty);
        let name = format!("film-source-{}-endless.mov", std::process::id());
        let path = std::env::temp_dir().join(name);
        let film = crate::write::Loop {
            size: [16, 16],
            rate: 10,
            pictures: vec![crate::write::plain(Kind::Bc1, &[0; 32])],
        };
        film.save(&path).unwrap();
        read(
            path.clone(),
            [1, 1],
            Part::default(),
            &wanted,
            &tell,
            &empties,
        );
        std::fs::remove_file(path).unwrap();
        let read = news
            .try_iter()
            .filter(|news| matches!(news, News::Read(_, _, Ok(()))));
        assert_eq!(read.count(), 1);
    }
}
