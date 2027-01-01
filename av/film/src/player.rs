//! A loop that plays: a thread of its own reads its pictures ahead, so whoever draws never waits
//! for the disk.

use crate::film::{Facts, Film, Picture};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use tracing::{info, warn};

/// So many pictures wait before the start: a loop that is only prepared costs little memory.
const PREPARED: usize = 2;
/// So many go round while it plays. At 30 pictures a second the disk may stop for a tenth of one.
const PLAYING: usize = 5;

enum News {
    Open(Facts),
    /// The loop cannot be opened.
    Failed(String),
    Read(u64, Picture, Result<(), String>),
}

/// A loop from its start on. When a picture is late the one before it stays.
#[derive(Debug)]
pub struct Player {
    facts: Option<Facts>,
    trouble: Option<String>,
    /// The picture that has to be on by now.
    wanted: Arc<AtomicU64>,
    plays: bool,
    missed: u64,
    shown: Option<(u64, Picture)>,
    coming: Option<(u64, Picture)>,
    news: Receiver<News>,
    empty: Sender<Picture>,
}

impl Player {
    /// Opens the file for a canvas of so many points, as [`Film::open`] does, and reads its first
    /// pictures, both on the new thread.
    pub fn open(path: &Path, canvas: [u32; 2]) -> Result<Player, String> {
        let (tell, news) = channel();
        let (empty, empties) = channel();
        for _ in 0..PREPARED {
            let _ = empty.send(Picture::default());
        }
        let wanted = Arc::new(AtomicU64::new(0));
        let (path, by) = (path.to_path_buf(), wanted.clone());
        let thread = std::thread::Builder::new().name("loop".into());
        let running = thread.spawn(move || read(path, canvas, &by, &tell, &empties));
        running.map_err(|e| format!("a loop cannot be read: {e}"))?;
        Ok(Player::new(wanted, news, empty))
    }

    fn new(wanted: Arc<AtomicU64>, news: Receiver<News>, empty: Sender<Picture>) -> Player {
        Player {
            facts: None,
            trouble: None,
            wanted,
            plays: false,
            missed: 0,
            shown: None,
            coming: None,
            news,
            empty,
        }
    }

    /// Moves on to the picture that belongs to this time after the start. Says whether it is
    /// another one than before.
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
        let number = facts.number(seconds);
        let before = self.wanted.swap(number, Ordering::Relaxed);
        let mut is_new = false;
        while self.coming.as_ref().is_some_and(|(one, _)| *one <= number) {
            let old = std::mem::replace(&mut self.shown, self.coming.take());
            self.give_back(old);
            is_new = true;
            self.look();
        }
        let shown = self.shown.as_ref().map(|(one, _)| *one);
        if number > before && shown.is_none_or(|shown| shown < number) {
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
        self.shown.as_ref().map(|(_, picture)| picture)
    }

    /// How much of the time of the picture that is on has passed, from 0 to 1. It stays 1 while the
    /// next one is late.
    pub fn passed(&self, seconds: f64) -> f64 {
        let on = self.facts.zip(self.shown.as_ref());
        on.map_or(0.0, |(facts, (number, _))| facts.passed(*number, seconds))
    }

    /// Whether it can start without waiting.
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
        let here = [self.shown, self.coming].into_iter().flatten().count();
        let read = |news: &News| matches!(news, News::Read(..));
        here + self.news.iter().filter(read).count()
    }

    /// Why it cannot be seen, or why a picture of it is missing.
    pub fn trouble(&self) -> Option<&str> {
        self.trouble.as_deref()
    }

    /// How many pictures were not there in time.
    pub fn missed(&self) -> u64 {
        self.missed
    }

    fn give_back(&self, old: Option<(u64, Picture)>) {
        if let Some((_, picture)) = old {
            // The thread has ended when the loop cannot be opened.
            let _ = self.empty.send(picture);
        }
    }

    /// Takes what the thread has told, up to the next picture.
    fn look(&mut self) {
        while self.coming.is_none()
            && let Ok(news) = self.news.try_recv()
        {
            match news {
                News::Open(facts) => self.facts = Some(facts),
                News::Failed(why) => self.trouble = Some(why),
                News::Read(number, picture, Ok(())) => self.coming = Some((number, picture)),
                News::Read(number, picture, Err(why)) => {
                    self.trouble = Some(why);
                    self.give_back(Some((number, picture)));
                }
            }
        }
    }
}

/// Reads until nobody wants the pictures any more.
fn read(
    path: PathBuf,
    canvas: [u32; 2],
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
    let facts = film.facts();
    info!(path = %path.display(), ?facts, "a loop is open");
    if tell.send(News::Open(facts)).is_err() {
        return;
    }
    let mut next = 0;
    let mut is_broken = false;
    while let Ok(mut picture) = empties.recv() {
        // What is late already is left out.
        let number = wanted.load(Ordering::Relaxed).max(next);
        let read = film.read(number, &mut picture);
        let read = read.map_err(|why| format!("{}: {why}", path.display()));
        if let Err(why) = &read
            && !is_broken
        {
            warn!(why, "a picture of a loop cannot be read");
        }
        is_broken = read.is_err();
        next = number + 1;
        if tell.send(News::Read(number, picture, read)).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::film::Kind;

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
        read(path.clone(), [1, 1], &wanted, &tell, &empties);
        std::fs::remove_file(path).unwrap();
        let read = news
            .try_iter()
            .filter(|news| matches!(news, News::Read(_, _, Ok(()))));
        assert_eq!(read.count(), 1);
    }
}
