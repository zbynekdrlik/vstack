//! The two libraries for NDI (vstack#154). A setting's word: `sdk` or `nstack`.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NdiLibrary {
    /// NDI's own.
    #[default]
    Sdk,
    /// Ours. The box needs its file, `libnstack.so`. It tells what happens to a stream and why, which
    /// goes to the log.
    Nstack,
}

impl NdiLibrary {
    pub fn name(self) -> &'static str {
        match self {
            Self::Sdk => "the NDI SDK",
            Self::Nstack => "nstack",
        }
    }
}
