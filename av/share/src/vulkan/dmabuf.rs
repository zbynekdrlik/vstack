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
//!
//! **How Chromium gives them on NVIDIA** (vswitcher on an RTX 5050, driver 595.99.02, X11, CEF 158,
//! 22.12.2026): with the switches `use-angle=vulkan`,
//! `enable-features=VulkanFromANGLE,DefaultANGLEVulkan` and `disable-features=Vulkan`. With the feature
//! `Vulkan` on every picture is empty; with ANGLE over GL none comes.

use std::ffi::CStr;
use std::os::fd::{AsRawFd, BorrowedFd};

use ash::vk;
use rustix::fs::{seek, SeekFrom};

use super::image::{record, SharedImage, Step};
use super::layout::{check_lies, check_modifier, Memory};
use super::{CardDevice, CardError, Plane};

const HANDLE: vk::ExternalMemoryHandleTypeFlags = vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT;
const USAGE: vk::ImageUsageFlags = vk::ImageUsageFlags::from_raw(
    vk::ImageUsageFlags::TRANSFER_SRC.as_raw() | vk::ImageUsageFlags::SAMPLED.as_raw(),
);

/// The device extensions [`DmaBufImage::import`] needs beside [`super::REQUIRED_EXTENSIONS`].
pub const DMA_BUF_EXTENSIONS: [&CStr; 3] = [
    ash::ext::external_memory_dma_buf::NAME,
    ash::ext::image_drm_format_modifier::NAME,
    ash::ext::queue_family_foreign::NAME,
];

/// A picture in a DMA-BUF, as its maker describes it.
#[derive(Debug, Clone, Copy)]
pub struct DmaBuf<'a> {
    /// The whole buffer's size: CEF's `coded_size`. Only its `visible_rect` holds the picture, so
    /// that is the part to copy; the rest is undefined.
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
    pub unsafe fn import(card: &CardDevice, picture: &DmaBuf) -> Result<Self, CardError> {
        // the other two extensions bring no function to look for
        card.has(
            c"vkGetImageDrmFormatModifierPropertiesEXT",
            "VK_EXT_image_drm_format_modifier",
        )?;
        check_modifier(&known(card, picture.format), picture.modifier)?;
        check_size(card, picture)?;
        let len = seek(picture.fd, SeekFrom::End(0)).map_err(|e| CardError::Share(e.into()))?;
        let extent = vk::Extent2D {
            width: picture.width,
            height: picture.height,
        };
        check_lies(picture.format, extent, picture.offset, picture.stride, len)?;
        let mut image = SharedImage::without_memory(card, create(card, picture, extent)?);
        let fd = picture
            .fd
            .try_clone_to_owned()
            .map_err(|e| CardError::Share(e.into()))?;
        let mut can = vk::MemoryFdPropertiesKHR::default();
        // SAFETY: a live descriptor, which the call only looks at.
        unsafe {
            let raw = fd.as_raw_fd();
            card.0
                .memory_fd
                .get_memory_fd_properties(HANDLE, raw, &mut can)
        }
        .map_err(CardError::of("vkGetMemoryFdPropertiesKHR"))?;
        let needs = image.needs();
        let types = needs.memory_type_bits & can.memory_type_bits;
        if types == 0 {
            return Err(CardError::Unsupported("no memory for such a DMA-BUF"));
        }
        let memory = Memory {
            size: needs.size,
            type_index: types.trailing_zeros(),
        };
        image.import_memory(memory, HANDLE, fd)?;
        Ok(Self(image))
    }

    /// The image, for the program's own commands.
    pub fn plane(&self) -> Plane {
        self.0.plane
    }

    /// The first command of the program's work on the picture: takes it over for reads in `stage`
    /// with `access` and leaves it in `GENERAL`. Nothing has to be given back: the maker draws the
    /// next picture over it. Once per picture: to show it again, keep a copy.
    ///
    /// # Safety
    /// - `commands` is being recorded on this device, outside a render pass, for a queue of
    ///   `queue_family`.
    /// - The maker has finished drawing, and draws again only after this work.
    pub unsafe fn record_acquire(
        &self,
        commands: vk::CommandBuffer,
        queue_family: u32,
        stage: vk::PipelineStageFlags,
        access: vk::AccessFlags,
    ) {
        let step = Step {
            // the maker's work is over, by the contract: nothing on the card to wait for
            from: (
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::AccessFlags::empty(),
            ),
            to: (stage, access),
            old_layout: vk::ImageLayout::GENERAL,
            families: (vk::QUEUE_FAMILY_FOREIGN_EXT, queue_family),
        };
        let images = std::slice::from_ref(&self.0);
        // SAFETY: the caller's contract.
        unsafe { record(self.0.card(), commands, images, step) };
    }
}

/// What the card offers for DMA-BUFs of `format`.
fn known(card: &CardDevice, format: vk::Format) -> Vec<vk::DrmFormatModifierPropertiesEXT> {
    let ask = |list: &mut vk::DrmFormatModifierPropertiesListEXT| {
        let mut all = vk::FormatProperties2::default().push_next(list);
        // SAFETY: the card belongs to the instance; the list holds as many as it says, or none.
        unsafe {
            card.0.instance.get_physical_device_format_properties2(
                card.0.physical,
                format,
                &mut all,
            )
        };
    };
    let mut count = vk::DrmFormatModifierPropertiesListEXT::default();
    ask(&mut count);
    let mut found = vec![Default::default(); count.drm_format_modifier_count as usize];
    ask(&mut vk::DrmFormatModifierPropertiesListEXT::default()
        .drm_format_modifier_properties(&mut found));
    found
}

fn check_size(card: &CardDevice, picture: &DmaBuf) -> Result<(), CardError> {
    let mut modifier = vk::PhysicalDeviceImageDrmFormatModifierInfoEXT::default()
        .drm_format_modifier(picture.modifier)
        .sharing_mode(vk::SharingMode::EXCLUSIVE);
    let mut external = vk::PhysicalDeviceExternalImageFormatInfo::default().handle_type(HANDLE);
    let info = vk::PhysicalDeviceImageFormatInfo2::default()
        .format(picture.format)
        .ty(vk::ImageType::TYPE_2D)
        .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
        .usage(USAGE)
        .push_next(&mut modifier)
        .push_next(&mut external);
    let mut sharing = vk::ExternalImageFormatProperties::default();
    let mut limits = vk::ImageFormatProperties2::default().push_next(&mut sharing);
    // SAFETY: the card belongs to the instance, the structures live through the call.
    unsafe {
        card.0
            .instance
            .get_physical_device_image_format_properties2(card.0.physical, &info, &mut limits)
    }
    .map_err(CardError::of("vkGetPhysicalDeviceImageFormatProperties2"))?;
    let max = limits.image_format_properties.max_extent;
    if !(1..=max.width).contains(&picture.width) || !(1..=max.height).contains(&picture.height) {
        return Err(CardError::Unsupported("the card has no such picture size"));
    }
    let can = sharing.external_memory_properties.external_memory_features;
    if !can.contains(vk::ExternalMemoryFeatureFlags::IMPORTABLE) {
        return Err(CardError::Unsupported("the driver cannot open a DMA-BUF"));
    }
    Ok(())
}

/// The image, laid out as `picture` says.
fn create(card: &CardDevice, picture: &DmaBuf, extent: vk::Extent2D) -> Result<Plane, CardError> {
    let planes = [vk::SubresourceLayout::default()
        .offset(picture.offset)
        .row_pitch(picture.stride.into())];
    let mut modifier = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
        .drm_format_modifier(picture.modifier)
        .plane_layouts(&planes);
    let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(HANDLE);
    let info = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(picture.format)
        .extent(extent.into())
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
        .usage(USAGE)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
        .push_next(&mut external)
        .push_next(&mut modifier);
    // SAFETY: a supported combination, asked for before.
    let image = unsafe { card.0.device.create_image(&info, None) }
        .map_err(CardError::of("vkCreateImage"))?;
    Ok(Plane {
        image,
        format: picture.format,
        extent,
    })
}
