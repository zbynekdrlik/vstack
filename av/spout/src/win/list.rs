//! What Spout says about the senders, in the words of this crate.

use crate::name::spelled;
use crate::SpoutError;
use spout_names::Entry;

/// The names of all senders on this computer.
pub fn senders() -> Result<Vec<String>, SpoutError> {
    Ok(spout_names::senders()?)
}

/// What Spout says about the sender `name`; `None` when there is none.
pub fn entry(name: &str) -> Result<Option<Entry>, SpoutError> {
    Ok(spout_names::entry(&spelled(name)?)?)
}

/// Whether Spout has an entry for the sender `name`. It waits for no lock.
pub(super) fn has_entry(name: &str) -> bool {
    spelled(name).is_ok_and(|name| spout_names::has_entry(&name))
}
