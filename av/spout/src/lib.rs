//! Pictures for other programs on the same Windows computer, over Spout: Resolume shows a sender
//! `name` among its sources as `SPOUT_name`. The picture stays on the graphics card, so nothing is
//! packed for the network and unpacked again.
//!
//! ```no_run
//! # fn main() -> Result<(), spout_out::SpoutError> {
//! let mut sender = spout_out::Sender::open("my pictures")?;
//! let rgba = vec![255; 1920 * 1080 * 4];
//! let picture = spout_out::Picture { width: 1920, height: 1080, stride: 1920 * 4, rgba: &rgba };
//! sender.send(picture)?;
//! # Ok(())
//! # }
//! ```
//!
//! A [`Sender`] stays on the thread that made it. A program that has its pictures on the card
//! already gives its own Direct3D 11 device to `Sender::on` and the texture to
//! `Sender::send_texture`.
//!
//! The library of Spout does the work (`vendor/spout2`, version 2.007.017, unchanged). Around it
//! are the rules that SongPlayer learnt on an LED wall (zbynekdrlik/songplayer#223, #243, #251):
//!
//! - A name that somebody has is refused. The library would call the sender `name_1`, and Resolume
//!   would go on looking for `name`.
//! - A picture is announced only when the card has written all of it. The library announces it
//!   earlier, and the wall then shows old and new parts in turn. Only with the first picture and with
//!   one of another size a receiver may find the new texture for a moment before the picture is in it.
//! - A name that another program dropped from the list of senders is put back. The library checks
//!   the list for dead senders in every program that reads it, and now and then throws out a living
//!   one.
//! - A lock left behind by a program that died is given back. The library takes such a lock without
//!   knowing it and keeps it, and nobody else gets in until the program ends.
//! - A sender whose lock somebody else keeps like that is given up, and that program is named. A
//!   new one works once the other program has closed the lock.
//!
//! In a program with this crate `TaskDialogIndirect` of Windows shows no dialog, whoever calls it, and
//! says `E_NOTIMPL`. The library asks for that function, and a program that does so starts only with a
//! manifest for Common Controls 6. So the crate puts its own in that place.
//!
//! After an error the sender may still be good, [`SpoutError::is_one_picture`] says so. If not, it
//! is dropped and opened again a little later.

#![deny(unsafe_code)]

mod error;
mod name;
mod picture;

// Rules that only Windows needs. They call nothing of it, so every system tests them.
#[cfg(any(windows, test))]
mod card;
#[cfg(any(windows, test))]
mod lock;
#[cfg(any(windows, test))]
mod names;
#[cfg(any(windows, test))]
mod state;

#[cfg(not(windows))]
mod elsewhere;
#[cfg(windows)]
#[allow(unsafe_code)] // calls of Windows and of the library of Spout
mod win;

#[cfg(not(windows))]
pub use elsewhere::Sender;
pub use error::SpoutError;
pub use name::check_name;
pub use picture::Picture;

#[cfg(windows)]
pub use {
    // What `Sender::on` and `Sender::send_texture` take is of this version of it.
    ::windows,
    lock::Holder,
    names::Entry,
    state::Registration,
    win::{entry, holder_of_the_list, senders, End, Sender, Sentinel},
};

use std::time::Duration;

/// What sending one picture was like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sent {
    /// From the call until the receivers had it, with the wait for another sender of this program.
    pub took: Duration,
    /// Whether other programs find the sender. After the first pictures that is not sure yet when
    /// the list of Spout cannot be read.
    pub listed: bool,
    /// A receiver had the picture before it for longer than 67 ms, so this one was not handed over.
    pub left_out: bool,
    /// Another program had dropped the name from the list, and it was put back.
    pub listed_again: bool,
}
