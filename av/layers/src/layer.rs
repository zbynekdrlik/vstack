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
    /// What a [`Composer`](crate::Composer) has drawn on [`Ground::Nothing`](crate::Ground::Nothing): multiplied,
    /// but there can be more light than the point covers, and that is only added to what is under it.
    Drawn = 6,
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

/// A second picture over a layer, which says where the layer is seen. It moves and turns with the layer. The shadow
/// of the layer has the shape that is left, and a blur stays inside of it. When the layer [spills](Look::spills), a
/// mask that reaches to one of its sides goes on beyond that with what it has there.
#[derive(Debug, Clone)]
pub struct Mask {
    pub picture: Picture,
    /// Where the sides of this picture are on the layer, in parts of the layer: all of it is from 0 to 1,
    /// and what lies further out is cut off. It is mirrored in the same way as a cut. Beside it there is
    /// nothing.
    pub at: Cut,
    pub by: MaskBy,
    /// The layer is seen where it would not be, and not seen where it would.
    pub inverted: bool,
}

/// What of a mask lets the layer be seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MaskBy {
    /// How bright it is, times what it covers. One with red alone is a picture in grey.
    #[default]
    Light,
    /// What it covers, in whatever colour: a dark logo leaves as much as a bright one. A colour, a picture in grey
    /// and one that is [`Form::Opaque`] cover everything.
    Cover,
}

/// What a layer does with what is under it. Those from `Lighten` on read it, so each costs a copy of what
/// lies there. They are the ones of the W3C (Compositing and Blending Level 1), and Resolume Arena has the
/// same; only the soft light and the sum are Arena's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Blend {
    /// Covers it.
    #[default]
    Over,
    /// Is added to it. So is what it covers: two halves of a fade are exactly the whole. For "Add" of Resolume Arena
    /// it is [`Sum`](Blend::Sum).
    Add,
    /// Is added to what is left up to white. The result covers as much as with `Over`.
    Screen,
    /// The larger number of both, of every colour.
    Lighten,
    /// Both are multiplied: white changes nothing, and black stays black.
    Multiply,
    /// Dark under it becomes darker with `Multiply`, and light lighter with `Screen`.
    Overlay,
    /// Gentle: black takes away a half of what is under it, the middle grey nothing, and white a half of what
    /// is missing to white.
    SoftLight,
    /// What is under it becomes the lighter, the lighter the layer is.
    Dodge,
    /// What is under it becomes the darker, the darker the layer is.
    Burn,
    /// How far both are from each other.
    Difference,
    /// Both are added, up to white. This is "Add" of Resolume Arena: a layer with a share goes so far towards the sum
    /// that is cut at white already. So a faint one makes a bright picture only a little brighter, where
    /// [`Add`](Blend::Add) makes it white.
    Sum,
}

impl Blend {
    /// Whether the card cannot do it alone: the shader has to know what is under the layer.
    pub(crate) fn reads(self) -> bool {
        match self {
            Blend::Over | Blend::Add | Blend::Screen => false,
            Blend::Lighten
            | Blend::Multiply
            | Blend::Overlay
            | Blend::SoftLight
            | Blend::Dodge
            | Blend::Burn
            | Blend::Difference
            | Blend::Sum => true,
        }
    }
}

/// How a layer looks. Nothing is changed by default, and what changes nothing costs nothing. New
/// fields can come, so it is written with `..Default::default()`.
///
/// What is done to a picture comes in this order: clear, coarse, blur, hue with vivid, vibrance, tint, palette, saturation,
/// contrast, brightness, invert, bloom, wave, apart, vignette, sweep, scatter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Look {
    /// How far every colour goes round the circle, in degrees: 120 makes green of red, and blue of green.
    /// The largest and the smallest of its three numbers stay.
    pub hue: f32,
    /// How vivid every colour is, times this, as far as it can go: it becomes neither lighter nor darker by that.
    /// 0 is grey. Hue Rotate of Resolume Arena has twice its Sat. Scale here.
    pub vivid: f32,
    /// From -1 to 1. With more than 0 every colour becomes more vivid, a dull one by the most, and one that is full
    /// already not at all. With less than 0 it loses some of it, and a full one the most. This is Vibrance of Resolume
    /// Arena; that spares the colours of skin a little when they become more vivid, and this does not.
    pub vibrance: f32,
    /// How much of red, green and blue is turned into its opposite, each from 0 to 1.
    pub invert: [f32; 3],
    /// Every colour times this; 0 is black.
    pub brightness: f32,
    /// How far from the middle grey every colour is, times this; 0 is grey.
    pub contrast: f32,
    /// 0 is without colours.
    pub saturation: f32,
    /// How light a point is in this colour, instead of its own. It can be more than 1, then it becomes white
    /// sooner. Blue counts more here than elsewhere, as in Colorize of Resolume Arena.
    pub tint: Option<[f32; 3]>,
    /// How light a point is decides its colour. It comes after the tint: one of `[2.0; 3]` makes every point twice as
    /// light first.
    pub palette: Option<Palette>,
    /// Blurred in a grid that is seen.
    pub coarse: Option<Coarse>,
    /// How far a point is spread to each side, in points of the canvas. The edges of the layer stay
    /// where they are, unless it spills.
    pub blur: f32,
    /// What is spread by a blur, a coarse picture or a bloom goes on beyond the edges of the layer. There is nothing
    /// beside the picture then, so what is blurred has soft edges, also a plain colour. It is for a picture that lies
    /// somewhere in another one. One that fills the canvas would go to nothing at its edges. A side with a `soft` edge
    /// ends there all the same, and a vignette stays as large as it is. What is made on the way has at most 4096 points
    /// across and down: a layer as wide as a 4K canvas loses lines of one point when it is coarse over more than 60.
    pub spills: bool,
    /// How wide the edges left, top, right and bottom go to nothing, in points of the canvas.
    pub soft: [f32; 4],
    /// What is dark is not seen.
    pub clear: Option<Clear>,
    /// What is bright shines.
    pub bloom: Option<Bloom>,
    /// Its points are moved in a wave, with the bloom.
    pub wave: Option<Wave>,
    /// Its red, green and blue lie beside each other.
    pub apart: Option<Apart>,
    /// Its points lie where they do not belong.
    pub scatter: Option<Scatter>,
    pub vignette: Option<Vignette>,
    /// A light goes round on it. It comes after the vignette.
    pub sweep: Option<Sweep>,
    /// Under the layer. It has the shape of what the picture covers.
    pub shadow: Option<Shadow>,
    /// Under both of them. It has the shape of the layer together with its first shadow, as strong as that is. So a
    /// bright one around letters can lie under a dark one.
    pub second_shadow: Option<Shadow>,
}

impl Default for Look {
    fn default() -> Look {
        Look {
            hue: 0.0,
            vivid: 1.0,
            vibrance: 0.0,
            invert: [0.0; 3],
            brightness: 1.0,
            contrast: 1.0,
            saturation: 1.0,
            tint: None,
            palette: None,
            coarse: None,
            blur: 0.0,
            spills: false,
            soft: [0.0; 4],
            clear: None,
            bloom: None,
            wave: None,
            apart: None,
            scatter: None,
            vignette: None,
            sweep: None,
            shadow: None,
            second_shadow: None,
        }
    }
}

/// Colours for how light a point is: black has the first, white the last, and the others lie at equal distances. In
/// between it goes from one to the next. Its light is counted as for a tint. What the picture covers stays.
/// This is Colorize of Resolume Arena with a palette.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    pub(crate) colours: [[f32; 3]; Palette::MOST],
    pub(crate) count: usize,
}

impl Palette {
    /// So many colours fit into it, and into `layers.wgsl`.
    pub const MOST: usize = 9;

    /// Two colours at least. Red, green and blue are from 0 to 1.
    pub fn new(colours: &[[f32; 3]]) -> Result<Palette, LayerError> {
        let count = colours.len();
        let fits = (2..=Palette::MOST).contains(&count);
        if !fits || !(colours.iter().flatten()).all(|n| (0.0..=1.0).contains(n)) {
            return Err(LayerError::Palette);
        }
        let mut all = [[0.0; 3]; Palette::MOST];
        all[..count].copy_from_slice(colours);
        Ok(Palette {
            colours: all,
            count,
        })
    }
}

/// A point as dark as `from` is clear, and one as light as `to` stays as it is, with all between them: for
/// a picture on black that is laid over another one. When `from` is the larger number, what is light is
/// clear. It is the brightness in the picture that counts, from 0 to 1, before its colours are changed. What covers
/// less than that already stays as it is. With a number that is none or has no end nothing becomes clear.
///
/// This is AutoMask of Resolume Arena. With a contrast of `c`, more than 0, `from` is 0 and `to` is `1 / (2 * c)` up
/// to a half, and `1 / (1 + 10 * (c - 0.5))` above that.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Clear {
    pub from: f32,
    pub to: f32,
}

/// The light of what is brighter than `from`: green more easily than red, and blue the least. It is added to the
/// layer before that is mixed with what is under it, and like a blur it stays inside of the layer, unless that
/// [spills](Look::spills). Where the picture covers nothing it covers as much as it is bright. With a number that is
/// none or has no end nothing shines.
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

/// Every point becomes the mean of itself and of points around it, but only of every `step`-th one across and
/// down: a small thing becomes a grid of its own. Light is added as light here, so what is bright goes further
/// than in a blur, and further than it covers: there it is only added to what is under it, and in a target with
/// [`Ground::Nothing`](crate::Ground::Nothing) a colour can be larger than what covers. The edges of the layer stay
/// where they are, unless it [spills](Look::spills). This is PixelBlur of Resolume Arena, with its two distances, its
/// interval and its gaussian. With a number that is none or has no end nothing is done.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Coarse {
    /// How far away the last of them are, to each side and up and down, in points of the canvas. None are
    /// taken in a direction in which that is less than a step, and never more than 128.
    pub across: f32,
    pub down: f32,
    /// In points of the canvas; one at least.
    pub step: f32,
    /// How much those count that are far away: with 1 the last one more than half as much as the point itself,
    /// and with 0 none of them.
    pub width: f32,
}

/// How a [`Wave`] goes on, by its phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Curve {
    /// The sine of the phase, from -1 to 1. One round is 2π.
    Sine = 1,
    /// 0 in the first half of each whole number, and 1 in the second one.
    Steps,
    /// From 0 to 1 in each whole number, and there it begins again.
    Saw,
    /// From 1 to 0 and back in each whole number.
    Triangle,
    /// Another number between 0.4 and 0.6 for each whole number, by chance. After 4096 of them it begins again.
    Noise,
}

/// Moves the points of the picture to and fro. Each shows the picture from `high * (curve / 2 - 1/4)` further along
/// `angle`, in parts of the picture. With `x` to the right and `y` down, both from 0 to 1 over the picture, the phase
/// of a curve is `along + steep * ((1 - y) * cos(angle) - x * sin(angle) + high / 2 * sin(angle) * cos(angle))`.
///
/// The layer stays where it is, and so does what lies on it: its mask, its soft edges, its vignette. What is made of the
/// layer goes no further than it: in one that is blurred or coarse a point comes from no further than from the edge of
/// the layer, and a point from beside it brings no light of a [`Bloom`]. In one that [spills](Look::spills) there is
/// nothing beside it. With a number that is none or has no end, or in a picture without
/// a size, nothing is done.
///
/// This is Wave Warp of Resolume Arena: `angle` is its angle with the other sign, `high` is its height, `goes_on` its
/// Pin, and with its width `w`, from 0 to 1, `steep` is `45 + (0.5 - 45) * w` for a sine, `45 + (1 - 45) * w` for steps, a
/// saw and a triangle, and `220 + (20 - 220) * w` for a noise. In a second `along` grows by `25` times its speed, and for
/// a noise by `220 / 45` times that.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Wave {
    pub curve: Curve,
    /// In which direction the points are moved, in degrees with the clock: 0 is to the right.
    pub angle: f32,
    /// How far, in parts of the picture: of its width across, and of its height down.
    pub high: f32,
    /// How much of the phase lies on the picture. One that is steeper has more waves, and narrower ones.
    pub steep: f32,
    /// The phase grows by this. It may become as large as it likes.
    pub along: f64,
    /// Where the sides of the picture are on the layer, in parts of the layer: all of it is from 0 to 1. One that lies
    /// further out is that of a larger picture, of which the layer is a part, and what comes from there is seen. It is
    /// mirrored in the same way as a cut.
    pub at: Cut,
    /// Beside the picture its edge goes on. Otherwise there is nothing.
    pub goes_on: bool,
}

/// Moves each of the three colours to the right. What leaves the picture at one side comes in at the other, but not
/// in a layer that [spills](Look::spills): nothing is beside that. In one that is blurred or coarse a colour comes from
/// no further than from the edge of the layer, as in a [`Wave`]. A point covers as much as the most of its three
/// colours did. With a number that is none or has no end, or in a picture without a size, nothing is done.
///
/// This is Shift RGB of Resolume Arena across.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Apart {
    /// How far red, green and blue are moved, in parts of the width of the picture. Less than 0 is to the left.
    pub right: [f32; 3],
    /// Where the sides of the picture are on the layer, as for a [`Wave`]. With a wave too it is the same picture, so
    /// both say the same.
    pub at: Cut,
}

/// Every point shows the picture from another place around it, by chance, and loses a part of its colour. Near an
/// edge of the layer it goes less far towards that; only with a reach of more than half of the layer there is beside
/// the picture what lies at its edge. What covers a half covers a quarter after that, so soft edges become narrower.
/// This last one is done with zeros too: a layer that is not to be scattered has none of this.
///
/// This is Noise of Resolume Arena. With a noise `n`, an X of `x` and a colour of `c`: `across` is `n * x / 2` of the
/// width of the layer, `grey` is `n` to `2 * n`, and `light` is `1 + 2 * n * c` to `1 + 4 * n * c`. With a number
/// that is none or has no end nothing is done.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Scatter {
    /// How far away that place can be, to each side and up and down, in points of the canvas.
    pub across: f32,
    pub down: f32,
    /// A point loses so much of its colour, by chance between these two numbers: nothing with 0, and with 1 it is
    /// grey. It stays as light.
    pub grey: [f32; 2],
    /// And it is so many times as light. The chance is the same, so a point that loses more is lighter.
    pub light: [f32; 2],
    /// The same number is the same chance. One that changes with every picture makes the layer swarm.
    pub seed: u32,
}

/// How much a vignette leaves of a layer, between its middle and its sides.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Rim {
    /// An oval: all is left up to `from`, and nothing from `to` on. 0 is its middle, 1 the middle of its sides, and its
    /// corners are at 1.41.
    Oval { from: f32, to: f32 },
    /// An oval in the middle that becomes a box with round corners towards its sides. With `x` and `y` from -1 to 1
    /// from side to side, so much is left: `steep * (((1 - x²) * (1 - y²)) ^ power - less)`, but not less than nothing
    /// and not more than all. In the middle that is `steep * (1 - less)`: where this is below 1, something is taken in
    /// the middle too. A negative `power` is as 0: the same everywhere.
    ///
    /// This is Vignette of Resolume Arena: `power` is `2 * Roundness`, `less` is `Size`, and `steep` is
    /// `44 * (1 - Softness)`.
    Corners { power: f32, less: f32, steep: f32 },
}

/// Makes a layer darker or clearer towards its sides. With a number that is none or has no end nothing is done.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vignette {
    pub rim: Rim,
    /// Where its sides are on the layer, in parts of the layer: all of it is from 0 to 1. One that lies further out is
    /// that of a larger picture, of which the layer is a part. Outside of it there is what is at its sides, or less. All of
    /// the layer is outside of one that has no size.
    pub at: Cut,
    /// How much darker or clearer, 0 to 1.
    pub share: f32,
    /// It does not make the layer darker there but takes it away, so that what is under it is seen. The shadow has the
    /// shape that is left.
    pub clears: bool,
}

/// Lets a layer be seen behind an edge that goes round like the hand of a clock, and less and less further behind it. Of
/// its colours so much is left: `way ^ power + least`, from nothing to all. `way` is from 0 to 1, once around: 1 just
/// behind the edge and 0 just before it. What is not seen is black and not clear: the picture covers as much as before, and
/// only what its bloom covers goes with the light. The edge itself is hard.
///
/// This is Radar of Resolume Arena: `angle` is `360 * Angle`, `power` is `30 * max(0.01, 1 - Trail)`, and `least` is
/// `Fade`. With a number that is none or has no end nothing is done.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sweep {
    /// Where the edge is, in degrees with the clock: 0 is to the right of the middle, and 90 is below it. It is the true
    /// angle, also on a layer that is wider than high, and turns with the layer.
    pub angle: f32,
    /// How short the trail is. With 1 a half is left on the other side of the middle. With 0 or less the trail is 1
    /// everywhere, before `least` is added.
    pub power: f32,
    /// This much is added everywhere.
    pub least: f32,
    /// The point that it goes around, in parts of the layer: `[0.5, 0.5]` is the middle of the layer. Another one is that
    /// of a larger picture, of which the layer is a part.
    pub middle: [f32; 2],
}

/// Lengths are in points of the canvas, also when the layer is turned. It is that of the picture before this is
/// blurred, coarse or scattered. With a number that is none or has no end there is none.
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
