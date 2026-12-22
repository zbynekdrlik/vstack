use std::fmt;

use crate::wire::{MAX_BLOB, MAX_DESCRIPTORS};

/// What a writer or a reader can meet.
#[derive(Debug)]
pub enum ShareError {
    /// A system call failed (no such socket, no permission, ...).
    Io(std::io::Error),
    /// The name cannot be a share's.
    BadName { name: String, why: &'static str },
    /// The size or the number of slots is out of range.
    BadSpec(&'static str),
    /// The writer's bytes for its readers are longer than [`MAX_BLOB`].
    BlobTooLong(usize),
    /// The writer has more descriptors for its readers than [`MAX_DESCRIPTORS`].
    TooManyDescriptors(usize),
    /// Another living writer has the name.
    NameTaken,
    /// This slot is not the one [`crate::ShareWriter::begin`] gave last.
    NotBegun(usize),
    /// A picture's timeline value is not above the one before, so readers would take it unfinished.
    TimelineNotAhead { value: u64, last: u64 },
    /// The writer has as many readers as it serves.
    Full,
    /// The writer is gone or restarts. Connect again.
    Closed,
    /// The writer did not answer the connection in time.
    NoAnswer,
    /// The writer speaks another version of the header: both programs need the same one.
    Version { writer: u32, reader: u32 },
    /// What came over the socket is not a share.
    NotAShare(&'static str),
}

impl fmt::Display for ShareError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("card share: ")?;
        match self {
            ShareError::Io(e) => write!(f, "{e}"),
            ShareError::BadName { name, why } => write!(f, "the name {name:?} {why}"),
            ShareError::BadSpec(why) => f.write_str(why),
            ShareError::BlobTooLong(n) => {
                write!(f, "{n} bytes for the readers, at most {MAX_BLOB} fit")
            }
            ShareError::TooManyDescriptors(n) => write!(
                f,
                "{n} descriptors for the readers, at most {MAX_DESCRIPTORS} fit"
            ),
            ShareError::NameTaken => f.write_str("another writer has this name"),
            ShareError::NotBegun(slot) => write!(f, "slot {slot} was not begun"),
            ShareError::TimelineNotAhead { value, last } => write!(
                f,
                "the timeline value {value} is not above the last picture's {last}"
            ),
            ShareError::Full => f.write_str("the writer has no place for another reader"),
            ShareError::Closed => f.write_str("the writer closed the connection"),
            ShareError::NoAnswer => f.write_str("the writer does not answer"),
            ShareError::Version { writer, reader } => write!(
                f,
                "the writer has header version {writer}, this reader {reader}"
            ),
            ShareError::NotAShare(why) => write!(f, "not a card share: {why}"),
        }
    }
}

impl std::error::Error for ShareError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ShareError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for ShareError {
    fn from(e: std::io::Error) -> Self {
        ShareError::Io(e)
    }
}

impl From<rustix::io::Errno> for ShareError {
    fn from(e: rustix::io::Errno) -> Self {
        ShareError::Io(e.into())
    }
}
