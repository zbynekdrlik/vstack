//! Locks of Spout that a program left behind when it died.
//!
//! Windows gives the lock of a dead program to the next one that waits for it, and says so. The
//! library takes this for a wait in vain: the thread then has the lock without knowing it, and
//! keeps it until it ends. Every other program waits 67 ms for it each time and gets nothing. In
//! October Resolume had the list of senders like this for eight hours (zbynekdrlik/songplayer#243).
//!
//! The library gives its own locks back within each call. So what the thread still has after a call
//! is such a lock, and it is given back ([`owed`]). One that another program keeps can only be told
//! ([`Holder`]).
//!
//! When the program that sends is the one that dies with the list, the next one is a receiver, for
//! example Resolume, which never gives it back. For that there is a `Sentinel`: a thread that waits
//! for the list, gets it when its holder ends, and gives it back at once.

use crate::names::{lock_of, LIST};
use std::fmt;

/// Where the library writes which sender was chosen last.
const ACTIVE: &str = "ActiveSenderName";

/// The lock of the pictures of a sender.
pub(crate) fn of_the_picture(sender: &str) -> String {
    format!("{sender}_SpoutAccessMutex")
}

/// All locks that a call for this sender can take.
pub(crate) fn all_of(sender: &str) -> [String; 4] {
    [
        lock_of(LIST),
        lock_of(ACTIVE),
        lock_of(sender),
        of_the_picture(sender),
    ]
}

/// How many times this thread has to give a lock back. Windows counts down from 1, which is free;
/// 0 is taken once.
pub(crate) fn owed(count: i32, is_ours: bool) -> u32 {
    match is_ours {
        true => (1 - i64::from(count)).clamp(0, 64) as u32,
        false => 0,
    }
}

/// The program that has a lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holder {
    pub process: u32,
    /// The name of its file, when it may be read.
    pub program: Option<String>,
}

impl Holder {
    /// `path` is that of the program.
    pub(crate) fn new(process: u32, path: Option<&str>) -> Holder {
        let file = path.and_then(|path| path.rsplit(['\\', '/']).next());
        Holder {
            process,
            program: file.filter(|file| !file.is_empty()).map(Into::into),
        }
    }
}

impl fmt::Display for Holder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let process = self.process;
        match &self.program {
            Some(program) => write!(f, "{program} (process {process})"),
            None => write!(f, "process {process}"),
        }
    }
}

/// What a `Sentinel` does after its wait for two things, the word to stop and the lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    GiveBack { died: bool },
    Stop,
    Fail,
}

/// `wait` is what Windows said. It has no limit: whoever comes later is behind it in the queue.
pub(crate) fn step(wait: u32) -> Step {
    match wait {
        0 => Step::Stop,
        1 => Step::GiveBack { died: false },
        0x81 => Step::GiveBack { died: true },
        _ => Step::Fail,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_can_take_four_locks() {
        let names = [
            "SpoutSenderNames_mutex",
            "ActiveSenderName_mutex",
            "TXT_mutex",
            "TXT_SpoutAccessMutex",
        ];
        assert_eq!(all_of("TXT"), names);
    }

    #[test]
    fn a_lock_is_given_back_as_often_as_it_was_taken() {
        for (count, times) in [
            (1, 0),
            (0, 1),
            (-1, 2),
            (-62, 63),
            (-63, 64),
            (i32::MIN, 64),
        ] {
            assert_eq!(owed(count, true), times, "{count}");
        }
        for count in [1, 0, -2] {
            assert_eq!(owed(count, false), 0, "the lock of somebody else");
        }
    }

    #[test]
    fn a_holder_has_the_name_of_its_program() {
        for (path, text) in [
            (
                r"C:\Program Files\Resolume Arena\Arena.exe",
                "Arena.exe (process 7)",
            ),
            ("C:/obs/obs64.exe", "obs64.exe (process 7)"),
            ("plain.exe", "plain.exe (process 7)"),
            (r"C:\odd\", "process 7"),
            ("", "process 7"),
        ] {
            assert_eq!(Holder::new(7, Some(path)).to_string(), text);
        }
        assert_eq!(Holder::new(7, None).to_string(), "process 7");
    }

    #[test]
    fn the_sentinel_gives_back_what_it_got() {
        assert_eq!(step(1), Step::GiveBack { died: false });
        assert_eq!(step(0x81), Step::GiveBack { died: true });
        assert_eq!(step(0), Step::Stop);
        // A failure, a limit, and things that it does not wait for.
        for wait in [0xFFFF_FFFF, 0x102, 0x80, 2, 0x82, 0xC0] {
            assert_eq!(step(wait), Step::Fail, "{wait:#x}");
        }
    }
}
