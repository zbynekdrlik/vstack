//! Letters for a program that draws them itself: on a graphics card, or point by point.
//!
//! ```text
//! let fonts = Fonts::new(file)?;                 the font that is always there, then add(..)
//! let face = fonts.find("Anton", 400.0)?;        a family at one weight, None: it is not there
//! let lines = shape(&face, &lines);              the glyphs of every word
//! let glyphs = lines.iter().flatten().flat_map(|word| &word.glyphs);
//! let keys = glyphs.map(|glyph| (0, glyph.glyph)).collect();
//! let faces = [face];
//! let atlas = Atlas::new(&faces, keys)?;         their distance fields in one texture
//! let laid = lay(&lines, &faces[0], 0, &atlas, &area, &Setting::default());
//! ```
//!
//! [`Laid`] says where every word, letter and glyph stands, and each glyph where its field is in
//! the atlas. A field serves every size, a soft edge, an outline and a glow.
//!
//! Up is positive everywhere but in the texture. The 0 above is the place of the face in the list
//! that the atlas was made of: one atlas can have the glyphs of several faces. A glyph that is not
//! in the atlas is left out of [`Laid`], as a space is.

#![forbid(unsafe_code)]

mod atlas;
mod breaks;
mod field;
mod fonts;
mod layout;

pub use atlas::{Atlas, AtlasFull, GlyphKey, Spot};
pub use field::{EM, Field, MARGIN, REACH, field};
pub use fonts::{Face, Fonts, Offer, Shaped};
pub use half::f16;
pub use layout::{
    Across, Area, Ends, Laid, LaidGlyph, Letter, Setting, ShapedWord, Upright, Word, lay, shape,
};
pub use skrifa::raw::model::glyph::outline::PathElement;
