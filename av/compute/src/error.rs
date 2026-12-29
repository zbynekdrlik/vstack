use std::fmt;

use ash::vk;

use crate::Choice;

/// What can go wrong with a card.
#[derive(Debug)]
pub enum Error {
    /// No Vulkan loader (`libvulkan.so.1`) on this machine.
    NoVulkan(ash::LoadingError),
    /// No card fits the choice and has what the application wants. `found` names those that are
    /// there.
    NoCard {
        choice: Choice,
        found: Vec<String>,
    },
    /// The card has no memory of the kind that is needed.
    NoMemoryType,
    /// The card cannot do what was asked.
    Unsupported(&'static str),
    /// No card could do what was asked.
    Wrong(&'static str),
    /// The card did not finish in time. It may still work.
    Late,
    /// Nothing works any more until the card is opened again.
    Lost,
    Vulkan(vk::Result),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NoVulkan(e) => write!(f, "Vulkan is not installed: {e}"),
            Error::NoCard { choice, found } => {
                write!(f, "no card fits {choice:?}, there is only {found:?}")
            }
            Error::NoMemoryType => f.write_str("the card has no memory of the kind that is needed"),
            Error::Unsupported(what) => write!(f, "the card cannot do it: {what}"),
            Error::Wrong(what) => write!(f, "no card can do it: {what}"),
            Error::Late => f.write_str("the card did not finish its work in time"),
            Error::Lost => f.write_str("the card is lost"),
            Error::Vulkan(result) => write!(f, "Vulkan: {result:?}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::NoVulkan(e) => Some(e),
            Error::Vulkan(result) => Some(result),
            _ => None,
        }
    }
}

impl From<vk::Result> for Error {
    fn from(result: vk::Result) -> Self {
        match result {
            vk::Result::ERROR_DEVICE_LOST => Error::Lost,
            other => Error::Vulkan(other),
        }
    }
}

impl From<ash::LoadingError> for Error {
    fn from(e: ash::LoadingError) -> Self {
        Error::NoVulkan(e)
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error as _;

    use super::*;

    #[test]
    fn a_lost_card_is_told_apart() {
        assert!(matches!(
            Error::from(vk::Result::ERROR_DEVICE_LOST),
            Error::Lost
        ));
        assert!(matches!(
            Error::from(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY),
            Error::Vulkan(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY)
        ));
    }

    #[test]
    fn an_error_says_what_it_is() {
        let says = |e: Error| e.to_string();
        let no_card = Error::NoCard {
            choice: Choice::Named("RTX".into()),
            found: vec!["llvmpipe".into()],
        };
        assert_eq!(
            says(no_card),
            r#"no card fits Named("RTX"), there is only ["llvmpipe"]"#
        );
        assert_eq!(says(Error::Unsupported("x")), "the card cannot do it: x");
        assert_eq!(says(Error::Wrong("x")), "no card can do it: x");
        assert_eq!(
            says(Error::Late),
            "the card did not finish its work in time"
        );
        assert_eq!(says(Error::Lost), "the card is lost");
        assert!(says(Error::NoMemoryType).contains("no memory"));
        let vulkan = Error::Vulkan(vk::Result::ERROR_FEATURE_NOT_PRESENT);
        assert!(says(vulkan).contains("ERROR_FEATURE_NOT_PRESENT"));
    }

    #[test]
    fn an_error_of_vulkan_names_its_source() {
        assert!(Error::Vulkan(vk::Result::ERROR_UNKNOWN).source().is_some());
        // SAFETY: there is no such library, so nothing of it runs.
        let missing = unsafe { ash::Entry::load_from("/there is no Vulkan here") };
        let e = missing.err().expect("no library of this name");
        assert!(Error::NoVulkan(e).source().is_some());
        assert!(Error::Late.source().is_none());
    }
}
