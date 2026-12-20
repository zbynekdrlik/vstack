use std::fmt;

/// What a reader can meet.
#[derive(Debug)]
pub enum TapError {
    /// A system call failed (no such socket, no permission, ...).
    Io(std::io::Error),
    /// Another reader is attached; the tap serves one.
    Busy,
    /// The publisher is gone or restarts. Connect again.
    Closed,
    /// The publisher did not answer the connection in time.
    NoAnswer,
    /// The publisher speaks another version of the layout: pin the vstack tag the box runs.
    Version { publisher: u32, reader: u32 },
    /// What came over the socket is not a frame tap.
    NotATap(&'static str),
    /// The frame's slot was reused while it was read: drop the copy, take the next frame.
    Overwritten,
    /// The rectangle does not lie in the frame, or the buffer is not `w * h` bytes.
    BadRect,
}

impl fmt::Display for TapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TapError::Io(e) => write!(f, "frame tap: {e}"),
            TapError::Busy => f.write_str("frame tap: another reader is attached"),
            TapError::Closed => f.write_str("frame tap: the publisher closed the connection"),
            TapError::NoAnswer => f.write_str("frame tap: the publisher does not answer"),
            TapError::Version { publisher, reader } => write!(
                f,
                "frame tap: the publisher has layout version {publisher}, this reader {reader}"
            ),
            TapError::NotATap(why) => write!(f, "frame tap: not a frame tap: {why}"),
            TapError::Overwritten => f.write_str("frame tap: the frame was overwritten"),
            TapError::BadRect => f.write_str("frame tap: the rectangle does not fit"),
        }
    }
}

impl std::error::Error for TapError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            TapError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for TapError {
    fn from(e: std::io::Error) -> Self {
        TapError::Io(e)
    }
}

impl From<rustix::io::Errno> for TapError {
    fn from(e: rustix::io::Errno) -> Self {
        TapError::Io(e.into())
    }
}
