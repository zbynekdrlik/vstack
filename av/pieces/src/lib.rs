//! Finished pieces of a broadcast on the disk, in place of a live stream between two programs on one computer:
//! one makes the broadcast and writes it in pieces of two seconds ([`Writer`]), the other takes them away and
//! sends them on ([`Reader`]). Each of them may start anew at any time, and nothing that was written is lost.
//!
//! From streamer and restreamer (vstack#253), which have agreed on the form.
//!
//! # On the disk
//!
//! ```text
//! <root>/
//!   2027-01-03_08-55-12/      a broadcast; who begins it gives the name
//!     broadcast.json          there when the first piece begins
//!     0899456288.flv          a piece
//!     0899456288.json         what is known of it; only with this it is a piece
//!     …
//!     last.json               what is known of the last piece, also when it is taken; for the writer alone
//!     lock                    for the writer alone, too: there may be only one
//!     end.json                there when somebody has ended the broadcast
//! ```
//!
//! - `broadcast.json`: `{"form": 1, "pieceMs": 2000, "first": 899456288, "program": "streamer", "version":
//!   "1.3.0", "headers": "…"}`. `headers` is the sha256 of what every `.flv` begins with.
//! - `<number>.json`: [`Piece`], as `{"number": 899456288, "beganMs": 1798912576000, "atMs": 0, "ms": 2000,
//!   "pictures": 60, "bytes": 4712345, "sha256": "…"}`. The number has ten digits in the name.
//! - `end.json`: `{"last": 899460041}`, or `null` when there was no piece.
//!
//! Each of the small files is written as `….part` and then gets its name.
//!
//! # A piece
//!
//! An FLV file of its own: the head of the file, what both decoders have to know as tags with the time 0, the
//! same bytes in all pieces of a broadcast, and then the tags in the order of their times, of two with the same
//! one the picture first. The first is a key picture. The times go from the first picture of the broadcast
//! through all pieces and holes. The sound in a piece is that of its time, whenever it came.

mod flv;
mod form;
mod old;
mod reader;
mod writer;

use std::io;
use std::path::{Path, PathBuf};

pub use form::{End, Piece, PIECE_MS};
pub use reader::{Broadcast, Reader};
pub use writer::{end_abandoned, Setup, Writer, KEEP};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{}: {why}", .path.display())]
    File {
        path: PathBuf,
        #[source]
        why: io::Error,
    },
    /// A small file does not say what it should.
    #[error("{} cannot be read: {why}", .path.display())]
    Unreadable { path: PathBuf, why: String },
    /// A newer writer than this knows has written it.
    #[error("{} has the unknown form {form}", .path.display())]
    Form { path: PathBuf, form: u32 },
    /// The file is not the one that was written.
    #[error("{} is not what was written", .path.display())]
    Spoiled { path: PathBuf },
    #[error("there are still pieces in {}", .path.display())]
    NotEmpty { path: PathBuf },

    /// Something is wrong with what is known of this piece, see [`Reader::pieces`].
    #[error("the piece {number} cannot be taken: {why}")]
    Piece {
        number: u64,
        #[source]
        why: Box<Error>,
    },
    /// Somebody writes this broadcast.
    #[error("{} is in use", .path.display())]
    InUse { path: PathBuf },

    /// Letters, digits, spaces, `-`, `_` and `.` are possible, and neither a space nor `.` at the ends.
    #[error("\"{name}\" cannot be the name of a broadcast")]
    Name { name: String },
    #[error("the broadcast {} has ended", .path.display())]
    Ended { path: PathBuf },
    #[error("the broadcast {} is one of {program}", .path.display())]
    OtherProgram { path: PathBuf, program: String },
    /// It began with others, see [`Error::NewHeader`].
    #[error("the broadcast {} has other headers", .path.display())]
    OtherHeaders { path: PathBuf },

    /// It could not be written, so there is a hole now.
    #[error("the piece {number} is lost: {why}")]
    Lost {
        number: u64,
        #[source]
        why: Box<Error>,
    },
    /// What a decoder has to know first has changed, and it may not within a broadcast. Another one has to
    /// begin.
    #[error("there is another header than the one that the broadcast began with")]
    NewHeader,
    #[error("the piece {number} does not begin with a key picture")]
    NoKeyPicture { number: u64 },
    #[error("the piece {number} comes after {before}")]
    Number { number: u64, before: u64 },
    #[error("a picture of {at_ms} ms comes after one of {before_ms} ms")]
    Backwards { at_ms: u32, before_ms: u32 },
    /// A tag has room for 16 MB.
    #[error("what belongs to {at_ms} ms is too long for a tag")]
    TooLong { at_ms: u32 },
}

impl Error {
    pub(crate) fn file(path: &Path, why: io::Error) -> Self {
        Self::File {
            path: path.into(),
            why,
        }
    }
}
