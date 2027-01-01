/// How much of a layer is there, in 1/65536. vswitcher and streamer count their fades the same way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Share(u32);

impl Share {
    pub const NOTHING: Share = Share(0);
    pub const WHOLE: Share = Share(1 << 16);

    /// `part` out of `whole`, for example the time of a fade that has passed out of all of it. More than
    /// the whole is the whole, and so is anything out of nothing: a fade without time is over.
    pub fn of(part: u64, whole: u64) -> Share {
        if part >= whole {
            return Share::WHOLE;
        }
        let share = u128::from(part) * u128::from(Share::WHOLE.0) / u128::from(whole);
        Share(share as u32)
    }

    /// What is left of the whole.
    pub fn rest(self) -> Share {
        Share(Share::WHOLE.0 - self.0)
    }

    pub(crate) fn number(self) -> f32 {
        self.0 as f32 / Share::WHOLE.0 as f32
    }
}

/// All of it.
impl Default for Share {
    fn default() -> Share {
        Share::WHOLE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_share_is_a_part_of_the_whole() {
        for (part, whole, share) in [
            (0, 25, 0),
            (1, 4, 16_384),
            (24, 25, 62_914),
            (25, 25, 65_536),
            (26, 25, 65_536),
            (0, 0, 65_536),
            (u64::MAX / 2, u64::MAX, 32_767),
        ] {
            assert_eq!(Share::of(part, whole).0, share, "{part} of {whole}");
        }
        assert_eq!(Share::default(), Share::WHOLE);
    }

    #[test]
    fn both_shares_of_a_fade_are_the_whole() {
        assert_eq!(Share::of(1, 4).rest(), Share::of(3, 4));
        assert_eq!(Share::WHOLE.rest(), Share::NOTHING);
        assert_eq!(Share::of(1, 4).number(), 0.25);
    }
}
