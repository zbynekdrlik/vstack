//! What can go wrong.

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SpoutError {
    #[error("Spout exists on Windows only")]
    NotWindows,
    #[error("this computer has no graphics card that could hand pictures over")]
    NoCard,
    #[error("Spout cannot carry the name {name:?}: {why}")]
    Name { name: String, why: &'static str },
    #[error("another program sends over Spout as {name:?}")]
    Taken { name: String },
    /// The sender is given up. `holder` is the program that keeps the lock it needs.
    #[error("Spout does not hand {name:?} over: {why}{}", kept_by(.holder))]
    Refused {
        name: String,
        why: &'static str,
        holder: Option<String>,
    },
    /// The driver was changed or the card hung. Everything on it is gone.
    #[error("the graphics card was lost in {call} ({code:#010x})")]
    CardLost { call: &'static str, code: u32 },
    #[error("{call} failed ({code:#010x})")]
    Windows { call: &'static str, code: u32 },
    #[error("{call} gave nothing")]
    Nothing { call: &'static str },
    #[error("the library of Spout failed in {call} ({code})")]
    Library { call: &'static str, code: i32 },
    #[error("the graphics card did not copy the picture within {0} ms")]
    NotCopied(u64),
    #[error("what Spout says about {name:?} cannot be read: {why}")]
    Entry { name: String, why: &'static str },
    #[error("this is no whole picture: {0}")]
    Picture(String),
}

fn kept_by(holder: &Option<String>) -> String {
    let named = |holder| format!(", it is {holder}");
    holder.as_ref().map(named).unwrap_or_default()
}

impl SpoutError {
    /// Only this picture did not go out, and the sender can send the next one. After any other
    /// error it is of no use any more.
    pub fn is_one_picture(&self) -> bool {
        matches!(
            self,
            SpoutError::Library { .. } | SpoutError::NotCopied(_) | SpoutError::Picture(_)
        )
    }

    /// An error of Windows or of Direct3D.
    #[cfg(any(windows, test))]
    pub(crate) fn of_windows(call: &'static str, code: u32) -> SpoutError {
        // DXGI_ERROR_DEVICE_REMOVED, _HUNG, _RESET and _DRIVER_INTERNAL_ERROR.
        match code {
            0x887A_0005..=0x887A_0007 | 0x887A_0020 => SpoutError::CardLost { call, code },
            _ => SpoutError::Windows { call, code },
        }
    }
}

#[cfg(any(windows, test))]
impl From<spout_names::NamesError> for SpoutError {
    fn from(why: spout_names::NamesError) -> SpoutError {
        match why {
            spout_names::NamesError::Windows { call, code } => SpoutError::of_windows(call, code),
            spout_names::NamesError::Entry { name, why } => SpoutError::Entry { name, why },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_cannot_be_read_is_told_in_the_same_words() {
        let name = "wall".to_string();
        for why in [
            spout_names::NamesError::Windows {
                call: "MapViewOfFile",
                code: 0x8007_0005,
            },
            spout_names::NamesError::Entry {
                name,
                why: "it is too short",
            },
        ] {
            assert_eq!(SpoutError::from(why.clone()).to_string(), why.to_string());
        }
    }

    #[test]
    fn a_lost_card_is_told_from_another_failure() {
        for code in [0x887A_0005, 0x887A_0006, 0x887A_0007, 0x887A_0020] {
            let lost = SpoutError::CardLost { call: "Map", code };
            assert_eq!(SpoutError::of_windows("Map", code), lost);
        }
        // DXGI_ERROR_INVALID_CALL, DXGI_ERROR_NOT_CURRENTLY_AVAILABLE and E_OUTOFMEMORY.
        for code in [0x887A_0001, 0x887A_0022, 0x8007_000E] {
            let other = SpoutError::Windows { call: "Map", code };
            assert_eq!(SpoutError::of_windows("Map", code), other);
        }
    }

    #[test]
    fn after_one_lost_picture_the_sender_is_still_good() {
        let (call, name) = ("send", "wall".to_string());
        for one in [
            SpoutError::Library { call, code: 4 },
            SpoutError::NotCopied(2000),
            SpoutError::Picture("empty".into()),
        ] {
            assert!(one.is_one_picture(), "{one}");
        }
        for end in [
            SpoutError::NoCard,
            SpoutError::Taken { name: name.clone() },
            SpoutError::CardLost { call, code: 1 },
            SpoutError::Windows { call, code: 1 },
            SpoutError::Nothing { call },
            SpoutError::Refused {
                name,
                why: "it is gone",
                holder: None,
            },
        ] {
            assert!(!end.is_one_picture(), "{end}");
        }
    }

    #[test]
    fn a_refusal_names_the_program_that_is_in_the_way() {
        let refused = |holder| {
            let (name, why) = ("wall".into(), "another program keeps its lock");
            SpoutError::Refused { name, why, holder }.to_string()
        };
        assert_eq!(
            refused(Some("Arena.exe (pid 7)".into())),
            "Spout does not hand \"wall\" over: another program keeps its lock, it is Arena.exe (pid 7)"
        );
        assert_eq!(
            refused(None),
            "Spout does not hand \"wall\" over: another program keeps its lock"
        );
    }
}
