//! A picture for an [`NdiSender`](super::NdiSender) in a form that the library takes as it is
//! (vstack#200). Both libraries pack UYVY and NV12 by themselves, so nothing is converted on the way.
//! NV12 stays 4:2:0 in the network, and a receiver gets it as UYVY.

use super::{MAX_VIDEO_HEIGHT, NDILIBD_FOURCC_NV12, NDILIBD_FOURCC_UYVY};
use anyhow::Result;

/// How the pixels of a [`SentPicture`] lie. There are no gaps between the rows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum PictureForm {
    /// U, Y, V and Y again for two pixels side by side.
    #[default]
    Uyvy,
    /// All of the Y, and after them U and V for each square of four pixels.
    Nv12,
}

/// The widest picture that a receiver of this crate takes.
const MAX_WIDTH: u32 = 8192;

impl PictureForm {
    pub(super) fn fourcc(self) -> u32 {
        match self {
            Self::Uyvy => NDILIBD_FOURCC_UYVY,
            Self::Nv12 => NDILIBD_FOURCC_NV12,
        }
    }

    /// The bytes of a row, of the Y alone where these lie apart.
    pub(super) fn stride(self, width: u32) -> u32 {
        match self {
            Self::Uyvy => width * 2,
            Self::Nv12 => width,
        }
    }

    /// The bytes of a whole picture. `None` when it cannot be of this size.
    pub fn bytes(self, width: u32, height: u32) -> Option<usize> {
        let rows_in_pairs = self == Self::Nv12;
        let fits = (1..=MAX_WIDTH).contains(&width)
            && (1..=MAX_VIDEO_HEIGHT as u32).contains(&height)
            && width.is_multiple_of(2)
            && (!rows_in_pairs || height.is_multiple_of(2));
        fits.then(|| {
            let rows = if rows_in_pairs {
                height / 2 * 3
            } else {
                height
            };
            self.stride(width) as usize * rows as usize
        })
    }
}

/// A picture to send.
#[derive(Debug, Clone, Copy)]
pub struct SentPicture<'a> {
    pub form: PictureForm,
    /// Even.
    pub width: u32,
    /// Even in NV12.
    pub height: u32,
    pub pixels: &'a [u8],
    /// Its time, in 100 ns units since the Unix epoch.
    pub timecode_100ns: i64,
}

impl SentPicture<'_> {
    /// The library reads as much as the size says, whatever there is.
    pub(super) fn check(&self) -> Result<()> {
        let Self {
            form,
            width,
            height,
            pixels,
            ..
        } = self;
        if form.bytes(*width, *height) != Some(pixels.len()) {
            anyhow::bail!(
                "NDI picture not sendable: {} bytes for {width}x{height} in {form:?}",
                pixels.len()
            );
        }
        Ok(())
    }
}
