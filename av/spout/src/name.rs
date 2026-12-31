//! The name of a sender.

use crate::SpoutError;
use std::ffi::CString;

/// The list of all senders, in memory that every program can open. A sender has its entry there under
/// its own name, so none may have this one.
pub(crate) const LIST: &str = "SpoutSenderNames";

/// Where the library writes which sender was chosen last.
pub(crate) const ACTIVE: &str = "ActiveSenderName";

/// The library makes `name_12` out of a name that somebody has, and
/// `name_12_Count_Semaphore` out of that, in 256 bytes. A longer text ends the program, so 27 are
/// left for it.
const LONGEST: usize = 228;

/// Whether Spout can carry `name`. Every system says it, so that a configuration can be checked
/// anywhere.
pub fn check_name(name: &str) -> Result<(), SpoutError> {
    spelled(name).map(drop)
}

/// `name` for Spout, when it can carry it. Other programs read it in their own code page, so it is
/// plain ASCII, and it is part of names of the system, which have no backslash.
pub(crate) fn spelled(name: &str) -> Result<CString, SpoutError> {
    let wrong = |why| SpoutError::Name {
        name: name.into(),
        why,
    };
    let is_plain = |byte: u8| (b' '..=b'~').contains(&byte) && byte != b'\\';
    if name.is_empty() {
        return Err(wrong("it is empty"));
    }
    if name.len() > LONGEST {
        return Err(wrong("it is longer than 228 letters"));
    }
    if !name.bytes().all(is_plain) {
        return Err(wrong(
            "it has other letters than plain ASCII, or a backslash",
        ));
    }
    if [LIST, ACTIVE].contains(&name) {
        return Err(wrong("Spout itself uses it"));
    }
    CString::new(name).map_err(|_| wrong("it has a zero in it"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn why(name: &str) -> String {
        match check_name(name).unwrap_err() {
            SpoutError::Name { name: said, why } if said == name => why.into(),
            other => panic!("{name:?}: {other}"),
        }
    }

    #[test]
    fn a_name_is_up_to_228_letters_of_plain_ascii() {
        let longest = "x".repeat(228);
        for name in ["wall-songs TXT", " ", "~", "a", &longest] {
            assert_eq!(check_name(name), Ok(()));
            assert_eq!(spelled(name).unwrap().as_bytes(), name.as_bytes());
        }
        assert_eq!(why(""), "it is empty");
        assert_eq!(why(&"x".repeat(229)), "it is longer than 228 letters");
        for name in [
            "tab\there",
            "\u{1f}",
            "\u{7f}",
            "é",
            "a\0b",
            "Local\\a",
            "\\",
        ] {
            let what = "it has other letters than plain ASCII, or a backslash";
            assert_eq!(why(name), what, "{name:?}");
        }
        for name in ["SpoutSenderNames", "ActiveSenderName"] {
            assert_eq!(why(name), "Spout itself uses it");
        }
    }
}
