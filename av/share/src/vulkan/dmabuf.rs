//! A picture another library drew, handed over as a DMA-BUF: Chromium's web pages.
//!
//! **What Chromium gives** (read in its sources and CEF's, 22.12.2026). With shared textures on, CEF
//! calls `OnAcceleratedPaint` with one plane (descriptor, offset, stride), DRM's format modifier and
//! `BGRA` or `RGBA`, 8 bit; the colour is premultiplied with the alpha. The picture goes back to
//! Chromium's pool when the callback returns and may not be kept: open it, copy it into an image of
//! the program's own, wait for that copy, return. The next call brings another buffer.
//!
//! **Nothing here waits for Chromium's drawing.** The description carries no fence, and NVIDIA's
//! driver attaches none to the buffer. Chromium hands a picture over when its drawing is finished
//! since 158.0.8127.0 (its commit 3cd7aa2606). CEF 156 can hand over an unfinished one on an NVIDIA
//! card, and older ones ask for a linear buffer that Chromium cannot draw into there (CEF's issue
//! 4237). So: CEF 158 or later.

use std::ffi::CStr;
use std::os::fd::BorrowedFd;

use ash::vk;

use super::image::SharedImage;
use super::{CardDevice, CardError, Plane};

/// The device extensions [`DmaBufImage::import`] needs beside [`super::REQUIRED_EXTENSIONS`].
pub const DMA_BUF_EXTENSIONS: [&CStr; 3] = [
    ash::ext::external_memory_dma_buf::NAME,
    ash::ext::image_drm_format_modifier::NAME,
    ash::ext::queue_family_foreign::NAME,
];

/// A picture in a DMA-BUF, as its maker describes it.
#[derive(Debug, Clone, Copy)]
pub struct DmaBuf<'a> {
    /// The whole buffer's size, Chromium's `coded_size`.
    pub width: u32,
    pub height: u32,
    /// `B8G8R8A8_UNORM` for Chromium's BGRA, `R8G8B8A8_UNORM` for its RGBA.
    pub format: vk::Format,
    /// DRM's number for how the pixels lie in the memory.
    pub modifier: u64,
    /// The only plane. A modifier that needs more is refused.
    pub fd: BorrowedFd<'a>,
    pub offset: u64,
    pub stride: u32,
}

/// Such a picture as an image on the program's device, to copy from or to sample.
#[derive(Debug)]
pub struct DmaBufImage(SharedImage);

impl DmaBufImage {
    /// Open the picture. The caller keeps its descriptor.
    ///
    /// # Safety
    /// - The device was made with [`DMA_BUF_EXTENSIONS`] too.
    /// - `picture` describes its buffer as the buffer's maker did.
    /// - The image is dropped only when the card is done with the program's work on it.
    pub unsafe fn import(_card: &CardDevice, _picture: &DmaBuf) -> Result<Self, CardError> {
        Err(CardError::Unsupported(
            "DMA-BUF pictures are not written yet",
        ))
    }

    /// The image, for the program's own commands.
    pub fn plane(&self) -> Plane {
        self.0.plane
    }

    /// The first command of the program's work on the picture: takes it over for reads in `stage`
    /// with `access` and leaves it in `GENERAL`. Nothing has to be given back: the maker draws the
    /// next picture over it.
    ///
    /// # Safety
    /// - `commands` is being recorded on this device, outside a render pass, for a queue of
    ///   `queue_family`.
    /// - The maker has finished drawing, and draws again only after this work.
    pub unsafe fn record_acquire(
        &self,
        _commands: vk::CommandBuffer,
        _queue_family: u32,
        _stage: vk::PipelineStageFlags,
        _access: vk::AccessFlags,
    ) {
    }
}
