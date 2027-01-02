//! Puts several pictures on the graphics card together into one: films, letters, live pictures, each
//! in its place, with its own share and look.
//!
//! ```no_run
//! # fn main() -> Result<(), layers::LayerError> {
//! # let (device, film, text): (wgpu::Device, wgpu::Texture, wgpu::Texture) = todo!();
//! # let (mut encoder, target): (wgpu::CommandEncoder, wgpu::TextureView) = todo!();
//! use layers::{Composer, Form, Ground, Layer, Picture, Place, Share};
//! let mut composer = Composer::new(&device, [1920, 1080], wgpu::TextureFormat::Rgba8Unorm)?;
//! let all = Place { width: 1920.0, height: 1080.0, ..Default::default() };
//! let film = Layer {
//!     picture: Picture::new(&film, [3840, 2160], Form::Opaque)?,
//!     place: all,
//!     ..Default::default()
//! };
//! let text = Layer {
//!     picture: Picture::new(&text, [1920, 1080], Form::Multiplied)?,
//!     place: all,
//!     share: Share::of(3, 10),
//!     ..Default::default()
//! };
//! composer.draw(&mut encoder, &target, Ground::Black, &[film, text]);
//! # Ok(())
//! # }
//! ```
//!
//! - **The numbers of the colours are mixed as they are stored,** without making light of them first. So
//!   do Resolume, OBS and the mixers of video, and a fade looks as people know it. Formats with "srgb"
//!   are refused, because they would change the numbers on the way.
//! - **A fade between two opaque pictures** is the new one over the old one, with its share. When they
//!   have transparency, both are drawn with [`Ground::Nothing`], the old one with [`Share::rest`] and
//!   the new one with [`Blend::Add`]; the result is a [`Form::Drawn`] picture, and that is laid
//!   over the rest.
//! - **A picture that is shown smaller** is read at as many points as it needs, up to 16 in each
//!   direction. Beyond that fine lines begin to flicker.
//! - Everything but blurs, [`Coarse`], shadows, [`Bloom`] and the modes of [`Blend`] that read what is under them is
//!   one pass for all layers together.
//! - **A [`Mask`]** is a second picture that says where a layer is seen, by how bright it is or by what it
//!   covers ([`MaskBy`]). [`Clear`] does it by how light the picture itself is.
//! - **The edges of a layer** stay where they are, whatever is blurred in it: so it is right for a film that fills
//!   the canvas. A picture that goes softly into the one under it [spills](Look::spills).
//! - **A canvas that several screens show,** each a part of it: [`Composer::draw_windows`]. Every screen
//!   gets its [`Window`] of the canvas, as sharp as its own points.
//!
//! It knows nothing of a wall, a scene, a file or a clock.

mod composer;
mod layer;
mod numbers;
mod rooms;
mod share;

pub use composer::{Composer, Ground, Window};
pub use layer::{
    Apart, Blend, Bloom, Clear, Coarse, Curve, Cut, Form, Layer, Look, Mask, MaskBy, Palette,
    Picture, Place, Rim, Scatter, Shadow, Sweep, Vignette, Wave,
};
pub use share::Share;
/// The textures and the device are of this version of it.
pub use wgpu;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LayerError {
    /// Its numbers would not come as they are stored, or the card cannot mix them.
    #[error("the format {0:?} cannot be mixed")]
    Format(wgpu::TextureFormat),
    #[error("{0}")]
    Texture(&'static str),
    #[error("a palette has 2 to 9 colours, and their numbers are from 0 to 1")]
    Palette,
}
