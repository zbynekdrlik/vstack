//! What the two programs must see alike: the images of a slot, and the bytes that describe their
//! memory. Nothing here calls Vulkan.

use std::fmt;

use ash::vk;

use super::CardError;
use crate::{PixelFormat, ShareError, ShareSpec, MAX_BLOB};

/// Changes with the bytes below, with [`shapes`], or with how `image.rs` creates an image: both
/// programs must create the same one.
const LAYOUT: u32 = 1;

/// Which card and which driver. Memory opens only where both are the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CardIds {
    pub device: [u8; 16],
    pub driver: [u8; 16],
}

impl fmt::Display for CardIds {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("card ")?;
        self.device.iter().try_for_each(|b| write!(f, "{b:02x}"))?;
        f.write_str(" driver ")?;
        self.driver.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

/// One plane's image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shape {
    pub format: vk::Format,
    pub extent: vk::Extent2D,
}

/// The planes of a picture, see the table in [`crate::vulkan`]. For a program that makes or takes
/// such images itself.
pub fn shapes(spec: &ShareSpec) -> Result<Vec<Shape>, CardError> {
    let ShareSpec { width, height, .. } = *spec;
    let shape = |format, across, down| {
        if width % across != 0 || height % down != 0 {
            let why = "a side of the picture is odd, its colour has half of it";
            return Err(CardError::Share(ShareError::BadSpec(why)));
        }
        Ok(Shape {
            format,
            extent: vk::Extent2D {
                width: width / across,
                height: height / down,
            },
        })
    };
    let (y, cbcr) = (vk::Format::R8_UNORM, vk::Format::R8G8_UNORM);
    match spec.format {
        PixelFormat::Yuv422 => vec![shape(y, 1, 1), shape(cbcr, 2, 1)],
        PixelFormat::Yuv420 => vec![shape(y, 1, 1), shape(cbcr, 2, 2)],
        PixelFormat::Yuv444 => vec![shape(y, 1, 1), shape(cbcr, 1, 1)],
        PixelFormat::Rgba => vec![shape(vk::Format::R8G8B8A8_UNORM, 1, 1)],
    }
    .into_iter()
    .collect()
}

/// The memory behind one plane, the same for every slot. An import has to repeat both numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Memory {
    pub size: u64,
    pub type_index: u32,
}

/// The writer's [`crate::Handout::blob`]. Its descriptors are the timeline semaphore and then the
/// memory of slot 0 plane 0, slot 0 plane 1, slot 1 plane 0 and so on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Description {
    pub ids: CardIds,
    /// One for each plane.
    pub planes: Vec<Memory>,
}

/// The layout's number and the two UUIDs.
const HEAD: usize = 36;
const PLANE: usize = 12;
const _: () = assert!(HEAD + 2 * PLANE <= MAX_BLOB);

impl Description {
    pub fn encode(&self) -> Vec<u8> {
        let mut m = Vec::from(LAYOUT.to_ne_bytes());
        m.extend(self.ids.device);
        m.extend(self.ids.driver);
        for p in &self.planes {
            m.extend(p.size.to_ne_bytes());
            m.extend(p.type_index.to_ne_bytes());
        }
        m
    }

    pub fn decode(m: &[u8]) -> Result<Self, CardError> {
        let short = CardError::BadHandout("its description is cut");
        let Some((layout, rest)) = m.split_first_chunk() else {
            return Err(short);
        };
        // before anything else: another layout may have another length
        if u32::from_ne_bytes(*layout) != LAYOUT {
            return Err(CardError::BadHandout("another version made it"));
        }
        let Some((device, rest)) = rest.split_first_chunk() else {
            return Err(short);
        };
        let Some((driver, rest)) = rest.split_first_chunk() else {
            return Err(short);
        };
        let planes = rest.chunks(PLANE).map(|p| {
            let (size, type_index) = p.split_first_chunk()?;
            Some(Memory {
                size: u64::from_ne_bytes(*size),
                type_index: u32::from_ne_bytes(type_index.try_into().ok()?),
            })
        });
        Ok(Self {
            ids: CardIds {
                device: *device,
                driver: *driver,
            },
            planes: planes.collect::<Option<_>>().ok_or(short)?,
        })
    }

    /// Whether a program on `reader` can open this memory for pictures of `planes` planes in
    /// `slots` slots, handed over with `descriptors` descriptors.
    pub fn check(
        &self,
        reader: CardIds,
        planes: usize,
        slots: usize,
        descriptors: usize,
    ) -> Result<(), CardError> {
        if self.ids != reader {
            return Err(CardError::OtherCard {
                writer: self.ids,
                reader,
            });
        }
        if self.planes.len() != planes {
            return Err(CardError::BadHandout("not the planes of its format"));
        }
        match descriptors {
            0 => Err(CardError::AlreadyOpened),
            n if n == 1 + planes * slots => Ok(()),
            _ => Err(CardError::BadHandout("not a descriptor for each plane")),
        }
    }
}

/// Whether a card that offers `known` for a format can read a DMA-BUF of one plane with `modifier`,
/// to copy from and to sample.
pub(crate) fn check_modifier(
    known: &[vk::DrmFormatModifierPropertiesEXT],
    modifier: u64,
) -> Result<(), CardError> {
    use vk::FormatFeatureFlags as Feature;
    let reads = [Feature::TRANSFER_SRC, Feature::SAMPLED_IMAGE];
    let fits = |k: &vk::DrmFormatModifierPropertiesEXT| {
        k.drm_format_modifier == modifier
            && k.drm_format_modifier_plane_count == 1
            && reads
                .iter()
                .all(|r| k.drm_format_modifier_tiling_features.contains(*r))
    };
    if known.iter().any(fits) {
        Ok(())
    } else {
        Err(CardError::Modifier(modifier))
    }
}

/// Whether a buffer of `len` bytes holds a picture that lies in it like this. A driver may take the
/// numbers as they are and read behind the buffer. A tiled picture takes at least as much.
pub(crate) fn check_lies(
    format: vk::Format,
    extent: vk::Extent2D,
    offset: u64,
    stride: u32,
    len: u64,
) -> Result<(), CardError> {
    let pixel = match format {
        vk::Format::B8G8R8A8_UNORM | vk::Format::R8G8B8A8_UNORM => 4,
        _ => return Err(CardError::Unsupported("a DMA-BUF is BGRA or RGBA, 8 bit")),
    };
    if u64::from(stride) < u64::from(extent.width) * pixel {
        return Err(CardError::Unsupported("the DMA-BUF's rows overlap"));
    }
    let rows = u64::from(stride) * u64::from(extent.height);
    if offset.checked_add(rows).is_none_or(|end| end > len) {
        return Err(CardError::Unsupported(
            "the picture is longer than its DMA-BUF",
        ));
    }
    Ok(())
}

#[cfg(test)]
#[path = "layout_tests.rs"]
mod tests;
