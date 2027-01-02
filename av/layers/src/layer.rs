//! What a caller says about a layer.

use crate::{LayerError, Share};

/// How the points of a picture are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    /// The colours are already multiplied by how much the point covers.
    Multiplied,
    /// They are not.
    Straight,
    /// Every point covers all; the fourth number has no meaning.
    Opaque,
}

/// A picture on the card. A clone is the same one.
#[derive(Debug, Clone)]
pub struct Picture(pub(crate) What);

#[derive(Debug, Clone)]
pub(crate) enum What {
    Colour([f32; 3]),
    Texture {
        view: wgpu::TextureView,
        stored: [f32; 2],
        size: [f32; 2],
        form: Form,
        /// It has only one number for each point.
        grey: bool,
    },
}

impl Picture {
    /// The first `size` points of a texture, from its top left corner. What is stored beside them is
    /// never seen. The numbers have to come as they are stored, so a format with "srgb" is refused.
    pub fn new(texture: &wgpu::Texture, size: [u32; 2], form: Form) -> Result<Picture, LayerError> {
        let format = texture.format();
        let numbers = format.sample_type(None, None);
        let filtered = wgpu::TextureSampleType::Float { filterable: true };
        if format.has_srgb_suffix() || numbers != Some(filtered) {
            return Err(LayerError::Format(format));
        }
        let stored = [texture.width(), texture.height()];
        let fits = (0..2).all(|side| (1..=stored[side]).contains(&size[side]));
        let bound = wgpu::TextureUsages::TEXTURE_BINDING;
        let why = if !fits {
            "the picture is empty or larger than its texture"
        } else if !texture.usage().contains(bound) {
            "the texture was not made to be drawn from"
        } else if texture.sample_count() != 1 || texture.depth_or_array_layers() != 1 {
            "the texture is not one picture"
        } else {
            return Ok(Picture(What::Texture {
                view: texture.create_view(&wgpu::TextureViewDescriptor {
                    mip_level_count: Some(1),
                    ..Default::default()
                }),
                stored: stored.map(|side| side as f32),
                size: size.map(|side| side as f32),
                form,
                grey: format.components() == 1,
            }));
        };
        Err(LayerError::Texture(why))
    }

    /// Red, green and blue from 0 to 1, as large as the layer.
    pub fn colour(rgb: [f32; 3]) -> Picture {
        Picture(What::Colour(rgb))
    }
}

/// Where a layer is, in points of the canvas from its top left corner. They need not be whole: a point
/// that an edge goes through is covered by its part.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Place {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
    /// In degrees, with the clock, around the layer's own middle. The edges stay smooth.
    pub turn: f32,
}

/// The part of the picture that is shown, each from 0 to 1 of its size. When its right side lies left of
/// its left one, the picture is mirrored across, and when its bottom lies above its top, down.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cut {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

/// The whole picture.
impl Default for Cut {
    fn default() -> Cut {
        Cut {
            left: 0.0,
            top: 0.0,
            right: 1.0,
            bottom: 1.0,
        }
    }
}

/// A second picture over a layer: the layer is seen where this one is bright and covers something. One
/// with red alone is a picture in grey. It moves and turns with the layer. Its shadow has the shape that
/// is left, and a blur stays inside of it.
#[derive(Debug, Clone)]
pub struct Mask {
    pub picture: Picture,
    /// Where the sides of this picture are on the layer, in parts of the layer: all of it is from 0 to 1,
    /// and what lies further out is cut off. It is mirrored in the same way as a cut. Beside it there is
    /// nothing.
    pub at: Cut,
    /// The layer is seen where it would not be, and not seen where it would.
    pub inverted: bool,
}

/// What a layer does with what is under it. Those from `Multiply` on are the ones of the W3C
/// (Compositing and Blending Level 1). They read what is under them, so each costs a copy of what lies
/// there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Blend {
    /// Covers it.
    #[default]
    Over,
    /// Is added to it. So is what it covers: two halves of a fade are exactly the whole.
    Add,
    /// Is added to what is left up to white. The result covers as much as with `Over`.
    Screen,
    /// The larger number of both, of every colour. What each covers and its share are multiplied into it
    /// before: a white layer with half its share lights up only what is darker than the middle grey, and
    /// where both cover only a part, the result is darker than the lighter one of them.
    Lighten,
    /// Both are multiplied: white changes nothing, and black stays black.
    Multiply,
    /// Dark under it becomes darker with `Multiply`, and light lighter with `Screen`.
    Overlay,
    /// As `Overlay`, but gentle, and it is the layer that says where it becomes darker or lighter.
    SoftLight,
    /// What is under it becomes the lighter, the lighter the layer is.
    Dodge,
    /// What is under it becomes the darker, the darker the layer is.
    Burn,
    /// How far both are from each other.
    Difference,
}

impl Blend {
    /// Whether the card cannot do it alone: the shader has to know what is under the layer.
    pub(crate) fn reads(self) -> bool {
        match self {
            Blend::Over | Blend::Add | Blend::Screen | Blend::Lighten => false,
            Blend::Multiply
            | Blend::Overlay
            | Blend::SoftLight
            | Blend::Dodge
            | Blend::Burn
            | Blend::Difference => true,
        }
    }
}

/// How a layer looks. Nothing is changed by default, and what changes nothing costs nothing. New
/// fields can come, so it is written with `..Default::default()`.
///
/// What is done to a picture comes in this order: clear, blur, hue, tint, saturation, contrast, brightness,
/// invert, bloom, vignette.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Look {
    /// How far every colour goes round the circle, in degrees: 120 makes green of red, and blue of green.
    /// The largest and the smallest of its three numbers stay.
    pub hue: f32,
    /// How much of red, green and blue is turned into its opposite, each from 0 to 1.
    pub invert: [f32; 3],
    /// Every colour times this; 0 is black.
    pub brightness: f32,
    /// How far from the middle grey every colour is, times this; 0 is grey.
    pub contrast: f32,
    /// 0 is without colours.
    pub saturation: f32,
    /// How light a point is in this colour, instead of its own.
    pub tint: Option<[f32; 3]>,
    /// How far a point is spread to each side, in points of the canvas. The edges of the layer stay
    /// where they are.
    pub blur: f32,
    /// How wide the edges left, top, right and bottom go to nothing, in points of the canvas.
    pub soft: [f32; 4],
    /// What is dark is not seen.
    pub clear: Option<Clear>,
    /// What is bright shines.
    pub bloom: Option<Bloom>,
    pub vignette: Option<Vignette>,
    /// Under the layer. It has the shape of what the picture covers.
    pub shadow: Option<Shadow>,
}

impl Default for Look {
    fn default() -> Look {
        Look {
            hue: 0.0,
            invert: [0.0; 3],
            brightness: 1.0,
            contrast: 1.0,
            saturation: 1.0,
            tint: None,
            blur: 0.0,
            soft: [0.0; 4],
            clear: None,
            bloom: None,
            vignette: None,
            shadow: None,
        }
    }
}

/// A point as dark as `from` is clear, and one as light as `to` stays as it is, with all between them: for
/// a picture on black that is laid over another one. When `from` is the larger number, what is light is
/// clear. It is the brightness in the picture that counts, from 0 to 1, before its colours are changed. With
/// a number that is none or has no end nothing becomes clear.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Clear {
    pub from: f32,
    pub to: f32,
}

/// The light of what is brighter than `from`, by the largest of its three numbers. It is added to the
/// layer before that is mixed with what is under it, and like a blur it stays inside of the layer. Where
/// the picture covers nothing it covers as much as it is bright. With a number that is none or has no end
/// nothing shines.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bloom {
    /// From 0 to 1. Less than 0 is 0.
    pub from: f32,
    /// How softly that begins: at `from - knee` nothing shines, and from `from + knee` on everything that
    /// is above `from`. It counts up to `from`, or black would shine.
    pub knee: f32,
    /// How far the light goes, in points of the canvas. With 0 or less it stays where it is.
    pub blur: f32,
    /// How strong it is. It can be more than 1.
    pub share: f32,
}

/// Makes a layer darker from `from` to `to`: 0 is its middle, 1 the middle of its sides, and its
/// corners are at 1.41.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vignette {
    pub from: f32,
    pub to: f32,
    /// How much darker, 0 to 1.
    pub share: f32,
}

/// Lengths are in points of the canvas, also when the layer is turned.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shadow {
    pub right: f32,
    pub down: f32,
    pub blur: f32,
    pub colour: [f32; 3],
    pub share: Share,
}

/// A picture, where it is and how it looks. New fields can come, so it is written with
/// `..Default::default()`.
#[derive(Debug, Clone)]
pub struct Layer {
    pub picture: Picture,
    pub place: Place,
    pub cut: Cut,
    pub mask: Option<Mask>,
    pub blend: Blend,
    /// Of the layer together with its shadow.
    pub share: Share,
    pub look: Look,
}

/// Black and without a size: nothing is seen of it.
impl Default for Layer {
    fn default() -> Layer {
        Layer {
            picture: Picture::colour([0.0; 3]),
            place: Place::default(),
            cut: Cut::default(),
            mask: None,
            blend: Blend::default(),
            share: Share::default(),
            look: Look::default(),
        }
    }
}
