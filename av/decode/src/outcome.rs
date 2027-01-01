//! What is said of a unit. Nothing here knows of the card.

/// What became of a unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing wrong was found. What cannot be found is in the crate's documentation.
    Whole,
    /// Something is wrong with its picture, or it has none. What there is was drawn, as a player
    /// would show it.
    Damaged(Damage),
    /// No key picture came yet, so nothing could be decoded and nothing was drawn.
    WaitsForKey,
    /// There is no picture in it: parameter sets alone, for example.
    NoPicture,
}

/// What is wrong with a picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Damage {
    /// One picture or more before this one did not come, and this one is made from what there is.
    /// A lost picture that no other one is made from does no damage and is not seen.
    Missing,
    /// The card says that it could not decode all of this one. Not every card does
    /// ([`CardDecoder::finds_spoiled`](crate::CardDecoder::finds_spoiled)).
    Broken,
    /// This one came whole, but a damaged one is before it. It is so until the next key picture, also
    /// for one that is not made from it.
    Inherited,
    /// Nothing came of the unit, for this reason. The picture drawn before it stays.
    Unreadable(String),
}

/// A picture that was decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Decoded {
    /// It needs no other one.
    pub key: bool,
    pub missing: bool,
    pub broken: bool,
}

/// What the library did with a unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Fed {
    Taken,
    /// It misses a key picture or parameter sets for what came.
    NeedsKey,
    Unreadable(String),
}

/// Remembers what the pictures to come are made from.
#[derive(Debug, Default)]
pub(crate) struct Watch {
    /// A key picture came.
    started: bool,
    /// The next picture will be a damaged one, unless it is a key picture.
    damaged: bool,
}

impl Watch {
    /// `pictures` are those of the unit, in the order of their decoding; there is one as a rule.
    pub fn judge(&mut self, fed: Fed, pictures: &[Decoded]) -> Outcome {
        let mut found = None;
        for picture in pictures {
            let damage = self.look_at(picture);
            found = found.or(damage);
        }
        let damage = match fed {
            Fed::Unreadable(why) => Some(Damage::Unreadable(why)),
            Fed::NeedsKey if pictures.is_empty() && !self.started => return Outcome::WaitsForKey,
            Fed::NeedsKey if pictures.is_empty() => {
                let why = "its parameter sets never came";
                Some(Damage::Unreadable(why.into()))
            }
            _ => found,
        };
        match damage {
            Some(damage) => {
                self.damaged = true;
                Outcome::Damaged(damage)
            }
            None if pictures.is_empty() => Outcome::NoPicture,
            None => Outcome::Whole,
        }
    }

    fn look_at(&mut self, picture: &Decoded) -> Option<Damage> {
        if picture.key {
            self.started = true;
            self.damaged = false;
        }
        let damage = if picture.missing {
            Some(Damage::Missing)
        } else if picture.broken {
            Some(Damage::Broken)
        } else {
            self.damaged.then_some(Damage::Inherited)
        };
        self.damaged = damage.is_some();
        damage
    }
}

#[cfg(test)]
#[path = "outcome_tests.rs"]
mod tests;
