//! Who is there.

use ndi_stream::grafton_ndi::{Error, Finder, FinderOptions, Ndi};

#[derive(Debug, thiserror::Error)]
#[error("NDI does not say which sources there are: {0}")]
pub struct SourcesError(#[from] Error);

/// The sources in the network, as long as this lives.
pub struct Sources(Finder);

impl Sources {
    /// Begins to look. They answer one after the other, nearly all of them within a second.
    pub fn look(ndi: &Ndi) -> Result<Sources, SourcesError> {
        Ok(Sources(Finder::new(ndi, &FinderOptions::new())?))
    }

    /// Their whole names, `COMPUTER (source)`, in the order of the alphabet. One that has ended can stay
    /// among them for some seconds. This waits for nothing.
    pub fn names(&self) -> Result<Vec<String>, SourcesError> {
        let sources = self.0.current_sources()?;
        let mut names: Vec<String> = sources.iter().map(|one| one.name().into()).collect();
        names.sort();
        // One that is made again is there twice for a while, at two addresses.
        names.dedup();
        Ok(names)
    }
}
