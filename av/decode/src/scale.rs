//! A decoded picture at the size of the share.

use std::sync::Arc;

use card_compute::ash::vk;
use card_compute::{Card, Error, Image, Job, Kit, Pass};

/// `scale.wgsl`, compiled by `build.rs`.
const SHADER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/scale.spv"));
/// So many items are in a group of the shader, across and down.
const GROUP: u32 = 8;

/// From one size to another, in 4:2:0.
pub(crate) struct Scaler {
    /// The decoded picture comes here: the brightness, and the colour at half the size.
    pub decoded: [Image; 2],
    /// The new one is there afterwards.
    pub new: [Image; 2],
    pass: Pass,
    from: vk::Extent2D,
    to: vk::Extent2D,
    /// Everything above is its.
    _kit: Kit,
}

impl Scaler {
    /// The sides are even ones.
    pub fn new(card: &Arc<Card>, from: vk::Extent2D, to: vk::Extent2D) -> Result<Self, Error> {
        let mut kit = Kit::new(card);
        let decoded = planes(&mut kit, from, vk::ImageUsageFlags::TRANSFER_DST)?;
        let new = planes(&mut kit, to, vk::ImageUsageFlags::TRANSFER_SRC)?;
        let bindings = [decoded[0], decoded[1], new[0], new[1]];
        // SAFETY: naga made the shader and found it valid. It has these four bindings and two
        // numbers of four bytes as its settings, and `card-compute` turns on what it uses. The
        // images live as long as the pass.
        let pass = unsafe { Pass::new(&mut kit, SHADER, 8, &[bindings])? };
        Ok(Self {
            decoded,
            new,
            pass,
            from,
            to,
            _kit: kit,
        })
    }

    pub fn is_for(&self, from: vk::Extent2D) -> bool {
        self.from == from
    }

    /// Draws the new picture.
    ///
    /// # Safety
    /// The job is of this scaler's card, both pairs of images are in `GENERAL`, and the decoded
    /// picture was made visible for the shader. The scaler lives until the job is done.
    pub unsafe fn record(&self, job: &Job) {
        let ratio = [
            self.from.width as f32 / self.to.width as f32,
            self.from.height as f32 / self.to.height as f32,
        ];
        let settings = ratio.map(f32::to_ne_bytes);
        let groups = [self.to.width, self.to.height].map(|side| (side / 2).div_ceil(GROUP));
        // SAFETY: the caller answers for the job and the images; the settings have the eight bytes
        // they were declared with, and any card does groups enough for a share's largest side.
        unsafe { self.pass.record(job, 0, settings.as_flattened(), groups) };
    }
}

fn planes(
    kit: &mut Kit,
    size: vk::Extent2D,
    besides: vk::ImageUsageFlags,
) -> Result<[Image; 2], Error> {
    let half = vk::Extent2D {
        width: size.width / 2,
        height: size.height / 2,
    };
    Ok([
        kit.image(vk::Format::R8_UNORM, size, besides, &[])?,
        kit.image(vk::Format::R8G8_UNORM, half, besides, &[])?,
    ])
}

#[cfg(test)]
#[path = "scale_tests.rs"]
mod tests;
