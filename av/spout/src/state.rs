//! Whether Spout really hands a sender's pictures over.
//!
//! Spout enters a sender into its list with the first picture. A name that somebody has gets a
//! number there (`name_1`), and nobody would find it. So such a sender is refused, at each of the
//! three moments when it can be seen: when it is made ([`claim`]), before its first picture, when
//! somebody took the name since then ([`before`]), and after it ([`after`]). The list may be full,
//! too: the library then says nothing and writes over the entry of the other one.
//!
//! What is refused stays so. A new sender has to be made.

use crate::SpoutError;

const TAKEN: &str = "another program took the name";
const NOT_LISTED: &str = "its list is full, or another program dropped the name from it";
const NOT_MADE: &str = "it could not make the picture that it shares, or not enter it";
pub(crate) const UNREADABLE: &str = "its list cannot be read";
pub(crate) const KEPT: &str = "another program keeps the lock of its pictures";

/// So many pictures in a row may find the list or the lock of the picture held by somebody else.
/// Each waits 67 ms for it, so this is two seconds. Nobody who gives it back at all needs that long.
pub(crate) const PATIENCE: u32 = 30;

/// After so many pictures the list is looked at, about twice a second.
pub(crate) const LOOK: u64 = 30;

/// What the shim says (`win/shim.cpp`): all is done, Spout gave another name, somebody has had the
/// lock of the picture for too long, the library has no texture that the receivers know of, it threw
/// an exception, the card did not finish the copy.
pub(crate) const DONE: i32 = 0;
const RENAMED: i32 = 1;
const LEFT_OUT: i32 = 2;
const FAILED: i32 = 3;
const EXCEPTION: i32 = 4;
pub(crate) const NOT_COPIED: i32 = 6;

/// Whether a picture was left out, and what the shim said about everything else. It is no failure:
/// the sender is as good as before.
pub(crate) fn left_out(code: i32) -> (bool, i32) {
    match code {
        LEFT_OUT => (true, DONE),
        code => (false, code),
    }
}

/// Whether a call of the library did what it should.
pub(crate) fn done(code: i32, call: &'static str) -> Result<(), SpoutError> {
    match code {
        DONE => Ok(()),
        _ => Err(SpoutError::Library { call, code }),
    }
}

/// Whether a name is in the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Listed {
    Yes,
    No,
    /// Somebody holds it.
    Unknown,
}

impl Listed {
    /// From what the shim says.
    pub fn from_code(code: i32) -> Listed {
        match code {
            1 => Listed::Yes,
            0 => Listed::No,
            _ => Listed::Unknown,
        }
    }
}

/// Where a sender is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Registration {
    /// Nothing was sent yet.
    New,
    /// Spout has it, but its list could not be read so many times.
    Unsure(u32),
    /// It is in the list under its name.
    Listed,
    /// It is given up, and why.
    Refused(&'static str),
}

/// What the library holds after a picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Facts {
    /// It has a sender at all.
    pub made: bool,
    /// It has the name that was asked for.
    pub same_name: bool,
    pub listed: Listed,
}

/// Whether another sender has the name. Where the list cannot be read, its entry says so: the library
/// takes such a name for free and writes into that entry. The entry alone is no sender, because a
/// receiver may still have that of a dead one.
pub(crate) fn is_taken(listed: Listed, has_entry: impl FnOnce() -> bool) -> bool {
    match listed {
        Listed::Yes => true,
        Listed::No => false,
        Listed::Unknown => has_entry(),
    }
}

/// Takes the name for a new sender, when nobody has it.
pub(crate) fn claim(
    is_taken: bool,
    name: &str,
    take: impl FnOnce() -> i32,
) -> Result<(), SpoutError> {
    let taken = || SpoutError::Taken { name: name.into() };
    if is_taken {
        return Err(taken());
    }
    match take() {
        RENAMED => Err(taken()),
        code => done(code, "SetSenderName"),
    }
}

/// Before a picture. The error is why it must not be sent.
pub(crate) fn before(
    state: Registration,
    is_taken: impl FnOnce() -> bool,
) -> Result<(), &'static str> {
    match state {
        Registration::Refused(why) => Err(why),
        Registration::New if is_taken() => Err(TAKEN),
        _ => Ok(()),
    }
}

/// After a picture for which the shim said `code`. The error is why the sender is given up. `facts`
/// are asked for only until it is in the list: they need the lock of the list.
///
/// After [`FAILED`] and [`EXCEPTION`] the library may have let go of the old texture and have no new
/// one. It would copy the next picture of the old size into nothing, and that ends the program.
pub(crate) fn after(
    state: Registration,
    code: i32,
    facts: impl FnOnce() -> Facts,
) -> Result<Registration, &'static str> {
    let is_lost = matches!(code, FAILED | EXCEPTION);
    let unsure = match state {
        Registration::Refused(why) => return Err(why),
        Registration::Listed if is_lost => return Err(NOT_MADE),
        Registration::Listed => return Ok(state),
        Registration::New => 0,
        Registration::Unsure(times) => times,
    };
    let facts = facts();
    if !facts.same_name {
        return Err(TAKEN);
    }
    if !facts.made || is_lost {
        // Its own half would be in the way of another try.
        return Err(NOT_MADE);
    }
    match facts.listed {
        _ if code != DONE => Ok(Registration::Unsure(unsure)),
        Listed::Yes => Ok(Registration::Listed),
        Listed::No => Err(NOT_LISTED),
        Listed::Unknown if unsure + 1 < PATIENCE => Ok(Registration::Unsure(unsure + 1)),
        Listed::Unknown => Err(UNREADABLE),
    }
}

/// How many pictures in a row have not got their lock now, `before` was the number until this one.
/// The error is why the sender is given up. `held` is asked only after one that was left out: does
/// another program still have the lock?
pub(crate) fn kept(
    before: u32,
    left_out: bool,
    held: impl FnOnce() -> bool,
) -> Result<u32, &'static str> {
    match before + 1 {
        _ if !left_out || !held() => Ok(0),
        now if now < PATIENCE => Ok(now),
        _ => Err(KEPT),
    }
}

/// Whether another program dropped the name from the list, looked up after every [`LOOK`]th
/// picture. A list that somebody holds is not waited for: that would hold up the picture, and it is
/// read the next time.
pub(crate) fn is_dropped(
    pictures: u64,
    held: impl FnOnce() -> bool,
    listed: impl FnOnce() -> Listed,
) -> bool {
    pictures.is_multiple_of(LOOK) && !held() && listed() == Listed::No
}

#[cfg(test)]
mod tests {
    use super::Registration::{New, Refused, Unsure};
    use super::*;

    fn facts(made: bool, same_name: bool, listed: Listed) -> Facts {
        Facts {
            made,
            same_name,
            listed,
        }
    }

    fn never<T>() -> T {
        panic!("nobody has to look here")
    }

    #[test]
    fn what_the_shim_says_about_the_list() {
        assert_eq!(Listed::from_code(1), Listed::Yes);
        assert_eq!(Listed::from_code(0), Listed::No);
        for code in [-1, 2, 4] {
            assert_eq!(Listed::from_code(code), Listed::Unknown, "{code}");
        }
    }

    #[test]
    fn a_name_that_somebody_has_is_not_taken() {
        let taken = Err(SpoutError::Taken { name: "TXT".into() });
        assert_eq!(claim(true, "TXT", never), taken);
        // Somebody took it in this very moment, and Spout would call this one `TXT_1`.
        assert_eq!(claim(false, "TXT", || RENAMED), taken);
    }

    #[test]
    fn a_free_name_is_for_the_new_sender() {
        assert_eq!(claim(false, "TXT", || DONE), Ok(()));
        let call = "SetSenderName";
        let failed = Err(SpoutError::Library { call, code: 4 });
        assert_eq!(claim(false, "TXT", || 4), failed);
    }

    /// vstack#220: the library writes into the entry of the other sender when it cannot read the list.
    /// The receivers of that one would then see our pictures.
    #[test]
    fn the_entry_says_whether_a_name_is_free_when_the_list_cannot_be_read() {
        assert!(is_taken(Listed::Yes, never));
        // The entry alone is no sender: a receiver may still have that of a dead one.
        assert!(!is_taken(Listed::No, never));
        assert!(is_taken(Listed::Unknown, || true));
        assert!(!is_taken(Listed::Unknown, || false));
    }

    #[test]
    fn a_name_that_somebody_took_before_the_first_picture_is_seen_in_time() {
        assert_eq!(before(New, || true), Err(TAKEN));
        assert_eq!(before(New, || false), Ok(()));
        // Later its own name is there, and nobody looks.
        for state in [Unsure(0), Unsure(PATIENCE - 1), Registration::Listed] {
            assert_eq!(before(state, never), Ok(()), "{state:?}");
        }
    }

    #[test]
    fn what_is_refused_stays_so() {
        assert_eq!(before(Refused(KEPT), never), Err(KEPT));
        assert_eq!(after(Refused(KEPT), DONE, never), Err(KEPT));
    }

    #[test]
    fn a_sender_in_the_list_is_not_checked_at_every_picture() {
        for code in [DONE, NOT_COPIED] {
            let state = after(Registration::Listed, code, never);
            assert_eq!(state, Ok(Registration::Listed), "{code}");
        }
    }

    #[test]
    fn the_first_picture_shows_whether_spout_has_the_sender() {
        for state in [New, Unsure(7)] {
            let after = |listed| after(state, DONE, || facts(true, true, listed));
            assert_eq!(after(Listed::Yes), Ok(Registration::Listed));
            assert_eq!(after(Listed::No), Err(NOT_LISTED));
        }
    }

    #[test]
    fn another_name_is_refused_whatever_else_is_true() {
        for state in [New, Unsure(0)] {
            for (code, made) in [(DONE, true), (DONE, false), (3, true), (3, false)] {
                for listed in [Listed::Yes, Listed::No, Listed::Unknown] {
                    let state = after(state, code, || facts(made, false, listed));
                    assert_eq!(state, Err(TAKEN), "{code} {made} {listed:?}");
                }
            }
        }
    }

    #[test]
    fn half_a_sender_is_refused() {
        let half = || facts(false, true, Listed::No);
        assert_eq!(after(New, 3, half), Err(NOT_MADE));
        assert_eq!(after(New, DONE, half), Err(NOT_MADE));
    }

    #[test]
    fn a_list_that_cannot_be_read_is_waited_for_two_seconds() {
        let unknown = || facts(true, true, Listed::Unknown);
        let mut state = New;
        for times in 1..PATIENCE {
            state = after(state, DONE, unknown).unwrap();
            assert_eq!(state, Unsure(times));
        }
        assert_eq!(after(state, DONE, unknown), Err(UNREADABLE));
        let listed = after(state, DONE, || facts(true, true, Listed::Yes));
        assert_eq!(listed, Ok(Registration::Listed), "in the last moment");
    }

    #[test]
    fn a_lost_picture_changes_nothing_about_the_sender() {
        let there = |listed| move || facts(true, true, listed);
        for listed in [Listed::Yes, Listed::No, Listed::Unknown] {
            let after = |state| after(state, NOT_COPIED, there(listed));
            assert_eq!(after(New), Ok(Unsure(0)), "{listed:?}");
            assert_eq!(after(Unsure(7)), Ok(Unsure(7)));
        }
    }

    /// vstack#220: the library has let go of the old texture and has no new one. With the next
    /// picture of the old size it would copy into nothing, and that ends the program.
    #[test]
    fn a_sender_that_lost_its_texture_is_given_up() {
        let there = || facts(true, true, Listed::Yes);
        for state in [New, Unsure(7), Registration::Listed] {
            // 4: an exception, and nobody knows how far the library came.
            for code in [3, 4] {
                assert_eq!(after(state, code, there), Err(NOT_MADE), "{state:?}");
            }
        }
    }

    #[test]
    fn a_lock_that_somebody_keeps_ends_the_sender_after_two_seconds() {
        let mut times = 0;
        for picture in 1..PATIENCE {
            times = kept(times, true, || true).unwrap();
            assert_eq!(times, picture);
        }
        assert_eq!(kept(times, true, || true), Err(KEPT));
        assert_eq!(kept(times, true, || false), Ok(0), "it was given back");
    }

    #[test]
    fn a_picture_that_was_left_out_is_no_failure() {
        assert_eq!(left_out(2), (true, DONE));
        for code in [DONE, RENAMED, 3, 4, NOT_COPIED] {
            assert_eq!(left_out(code), (false, code));
        }
    }

    #[test]
    fn a_receiver_that_has_the_lock_for_a_moment_is_no_trouble() {
        assert_eq!(kept(0, false, never), Ok(0));
        assert_eq!(kept(PATIENCE - 1, false, never), Ok(0));
    }

    #[test]
    fn a_name_that_somebody_dropped_is_noticed_at_the_next_look() {
        for pictures in [LOOK, 2 * LOOK] {
            assert!(is_dropped(pictures, || false, || Listed::No));
            assert!(!is_dropped(pictures, || false, || Listed::Yes));
            assert!(!is_dropped(pictures, || false, || Listed::Unknown));
            assert!(!is_dropped(pictures, || true, never), "it does not wait");
        }
        for pictures in [1, LOOK - 1, LOOK + 1] {
            assert!(!is_dropped(pictures, never, never), "{pictures}");
        }
    }

    #[test]
    fn a_failure_of_the_library_has_its_number() {
        let call = "ReleaseSender";
        assert_eq!(done(DONE, call), Ok(()));
        for code in [3, 4, 5, -1] {
            assert_eq!(done(code, call), Err(SpoutError::Library { call, code }));
        }
    }
}
