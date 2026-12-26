use super::*;
use crate::preview_layout::Rect;
use std::sync::{Arc, Mutex};

/// A 2x2 monitor on a card whose rows are 12 bytes apart. It reads its page all the time, so that
/// page has to stay as it was when it was turned to.
#[derive(Default)]
struct Monitor {
    /// The page it reads, as it was when it was turned to.
    reads: Option<(usize, Vec<u8>)>,
    /// Every picture it showed.
    showed: Vec<Vec<u8>>,
}

struct FakeCard {
    monitor: Arc<Mutex<Monitor>>,
    memory: [Vec<u8>; 2],
}

const PITCH: usize = 12;

impl FakeCard {
    fn new(monitor: &Arc<Mutex<Monitor>>) -> Self {
        Self {
            monitor: Arc::clone(monitor),
            memory: [vec![9; PITCH * 2], vec![9; PITCH * 2]],
        }
    }
}

impl Pages for FakeCard {
    fn page(&mut self, i: usize) -> Result<(&mut [u8], usize)> {
        Ok((&mut self.memory[i], PITCH))
    }

    fn turn_to(&mut self, i: usize) -> Result<()> {
        let mut m = self.monitor.lock().unwrap();
        if let Some((read, was)) = &m.reads {
            assert_eq!(
                &self.memory[*read], was,
                "drawn into what the monitor reads"
            );
        }
        m.reads = Some((i, self.memory[i].clone()));
        m.showed.push(self.memory[i].clone());
        Ok(())
    }
}

/// A picture of one value.
fn all(rows: &[u8]) -> Part<'_> {
    let to = Rect {
        x: 0,
        y: 0,
        w: 2,
        h: 2,
    };
    Part::Pixels {
        rows,
        stride: 8,
        to,
    }
}

/// The owner, 26.12.2026: the camera's picture falls apart into lines. The monitor read the page the
/// picture was being drawn into, so its upper part was new and its lower part old.
#[test]
fn the_monitor_never_reads_a_page_that_is_being_drawn() {
    let monitor = Arc::default();
    let mut card = Card::new(FakeCard::new(&monitor));
    for picture in 1..=5 {
        card.show(&[all(&[picture; 16])]).unwrap();
        let m = monitor.lock().unwrap();
        let on = m.showed.last().unwrap();
        // the pixels, without the padding of each row
        assert_eq!(
            (&on[..8], &on[12..20]),
            (&[picture; 8][..], &[picture; 8][..])
        );
        assert_eq!(m.showed.len(), picture as usize);
    }
}
