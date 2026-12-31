//! Systems without Spout.

use crate::{Picture, Sent, SpoutError};
use std::convert::Infallible;

/// There is none on this system: [`Sender::open`] always says so.
#[derive(Debug)]
pub struct Sender(Infallible);

impl Sender {
    pub fn open(_name: &str) -> Result<Sender, SpoutError> {
        Err(SpoutError::NotWindows)
    }

    pub fn send(&mut self, _picture: Picture<'_>) -> Result<Sent, SpoutError> {
        match self.0 {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_system_without_spout_says_so() {
        let error = Sender::open("wall").unwrap_err();
        assert_eq!(error, SpoutError::NotWindows);
        assert_eq!(error.to_string(), "Spout exists on Windows only");
        assert!(!error.is_one_picture());
    }
}
