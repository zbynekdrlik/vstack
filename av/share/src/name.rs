//! The fixed name a reader finds a writer by, and the socket it stands for.

use std::path::{Path, PathBuf};

use crate::ShareError;

/// Where the sockets lie. A unit of the writer makes its directory there
/// (`RuntimeDirectory=vstack/share/vswitcher`); the readers' users must be able to enter it.
pub const DEFAULT_BASE: &str = "/run/vstack/share";

/// The bytes a unix socket address holds, less the NUL at its end.
const MAX_PATH: usize = 107;

/// A checked name: `vswitcher/crew` is `/run/vstack/share/vswitcher/crew.sock`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareName {
    name: String,
    socket: PathBuf,
}

impl ShareName {
    /// `name` is one or more parts of `[a-z0-9_-]`, with `/` between them.
    pub fn new(name: &str) -> Result<Self, ShareError> {
        Self::under(DEFAULT_BASE, name)
    }

    /// [`ShareName::new`] with another directory than [`DEFAULT_BASE`].
    pub fn under(base: impl AsRef<Path>, name: &str) -> Result<Self, ShareError> {
        let bad = |why| {
            Err(ShareError::BadName {
                name: name.to_string(),
                why,
            })
        };
        if name.starts_with('/') {
            return bad("is absolute, a share's name is relative");
        }
        for part in name.split('/') {
            if part.is_empty() {
                return bad("has an empty part");
            }
            if part == ".." {
                return bad("has a part \"..\"");
            }
            let allowed = |c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-');
            if !part.bytes().all(allowed) {
                return bad("has a character outside a-z, 0-9, _ and -");
            }
        }
        let socket = base.as_ref().join(format!("{name}.sock"));
        if socket.as_os_str().len() > MAX_PATH {
            return bad("makes a path too long for a unix socket (107 bytes)");
        }
        Ok(Self {
            name: name.to_string(),
            socket,
        })
    }

    pub fn as_str(&self) -> &str {
        &self.name
    }

    /// Where the writer listens.
    pub fn socket(&self) -> &Path {
        &self.socket
    }
}

#[cfg(test)]
#[path = "name_tests.rs"]
mod tests;
