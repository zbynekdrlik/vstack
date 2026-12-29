use std::{fmt, io};

/// Why a file cannot go on.
#[derive(Debug)]
pub enum Error {
    /// What was handed in cannot be written, whatever the file.
    Wrong(&'static str),
    /// The file or its disk, by the kind of the error: full, broken, away.
    Disk(io::Error),
    /// Matroska has no place for it.
    Format(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Wrong(what) => f.write_str(what),
            Error::Disk(why) => write!(f, "the disk: {why}"),
            Error::Format(why) => write!(f, "Matroska: {why}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Disk(why) => Some(why),
            _ => None,
        }
    }
}

impl From<oxideav_core::Error> for Error {
    fn from(error: oxideav_core::Error) -> Self {
        match error {
            oxideav_core::Error::Io(why) => Error::Disk(why),
            other => Error::Format(other.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error as _;

    use super::*;

    #[test]
    fn an_error_of_the_disk_keeps_its_kind() {
        let full = io::Error::from(io::ErrorKind::StorageFull);
        let error = Error::from(oxideav_core::Error::from(full));
        assert!(matches!(&error, Error::Disk(why) if why.kind() == io::ErrorKind::StorageFull));
        assert_eq!(error.to_string(), "the disk: no storage space");
        assert!(error.source().is_some());
    }

    #[test]
    fn the_others_say_what_it_is() {
        let error = Error::from(oxideav_core::Error::invalid("no track"));
        assert_eq!(error.to_string(), "Matroska: invalid data: no track");
        assert!(error.source().is_none());
        assert_eq!(Error::Wrong("too short").to_string(), "too short");
    }
}
