/// The size of a planar 8-bit 4:2:2 picture. The width is even.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

/// The planes of a picture without gaps between the lines. `u` and `v` have half the width.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Picture<'a> {
    pub y: &'a [u8],
    pub u: &'a [u8],
    pub v: &'a [u8],
}

/// A picture as a decoder gives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decoded<'a> {
    Whole(Picture<'a>),
    /// Only half of the width and of the height were decoded.
    Half(Picture<'a>),
}
