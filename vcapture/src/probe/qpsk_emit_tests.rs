use super::*;
use std::cell::RefCell;
use std::collections::VecDeque;

/// Stands in for the sound card: what it answers to each write, `usize::MAX` = takes all of it.
#[derive(Default)]
struct Stand {
    answers: RefCell<VecDeque<Result<usize, i32>>>,
    taken: RefCell<Vec<i16>>,
    recovered: RefCell<Vec<i32>>,
}

impl Stand {
    fn answering(answers: &[Result<usize, i32>]) -> Self {
        Self {
            answers: RefCell::new(answers.iter().copied().collect()),
            ..Self::default()
        }
    }
}

impl Output for Stand {
    fn write(&self, stereo: &[i16]) -> alsa::Result<usize> {
        let answer = self.answers.borrow_mut().pop_front();
        let frames = answer
            .unwrap_or(Ok(usize::MAX))
            .map_err(|errno| alsa::Error::new("snd_pcm_writei", errno))?
            .min(stereo.len() / 2);
        self.taken.borrow_mut().extend(&stereo[..frames * 2]);
        Ok(frames)
    }

    fn recover(&self, e: alsa::Error) {
        self.recovered.borrow_mut().push(e.errno());
    }
}

fn block() -> Vec<i16> {
    (0..2048).collect()
}

#[test]
fn a_whole_write_is_one_write() {
    let card = Stand::default();
    write_all(&card, &block()).unwrap();
    assert_eq!(*card.taken.borrow(), block());
    assert!(card.recovered.borrow().is_empty());
}

/// ALSA takes fewer frames when an underrun cuts the write: the rest belongs to the next one.
#[test]
fn a_write_that_was_cut_goes_on_where_it_stopped() {
    let card = Stand::answering(&[Ok(300), Err(libc::EPIPE), Ok(1), Ok(usize::MAX)]);
    write_all(&card, &block()).unwrap();
    assert_eq!(*card.taken.borrow(), block());
    assert_eq!(*card.recovered.borrow(), [libc::EPIPE]);
}

#[test]
fn a_card_that_fails_twice_in_a_block_is_an_error() {
    let card = Stand::answering(&[Err(libc::EPIPE), Err(libc::ENODEV)]);
    let e = write_all(&card, &block()).unwrap_err();
    assert!(format!("{e:#}").contains("after recover"), "{e:#}");
    assert_eq!(*card.recovered.borrow(), [libc::EPIPE]);
}
